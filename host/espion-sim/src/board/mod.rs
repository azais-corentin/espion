//! The board engine: a simulated camera board that speaks the whole camera stream of
//! `espion-proto` over UDP, as `poc-p4-stream` does (moved from poc-viewer's fake camera).
//!
//! It checks every `SetCamera` with the `ov9281` driver as the board does
//! ([`camera::validate`]), "captures" frames at the solver's frame rate (or on its sensor's
//! trigger schedule, [`Sensor::trigger`]), and sends them to the address and port of the last
//! valid request while requests keep coming
//! ([`STREAM_TIMEOUT_MS`](espion_proto::cam::STREAM_TIMEOUT_MS)). One frame is in flight at a
//! time: a frame captured while the previous one is still being sent is skipped and counted,
//! as on the board. Its link ([`LinkConfig`]) can imitate the board's: a line-rate limit in
//! Mbit/s (Ethernet bytes on the wire, [`WIRE_OVERHEAD`]), a fraction of datagrams lost, and a
//! share of datagrams held back for a while ([`Late`]), so they arrive late and out of order.
//!
//! JPEG goes as on the board: capture, then the encoder (its own thread, `jpeg-encoder`, a
//! baseline greyscale file at the quality in use), then the link; the encoder and the link
//! each have one waiting slot holding the newest frame for them, and a frame replaced there is
//! counted (`encoder.frames_skipped`, `frames_skipped`). The automatic quality takes one step of
//! [`auto_quality`](espion_proto::cam::auto_quality) every [`AUTO_QUALITY_PERIOD_MS`] with the
//! link's busy share of the period.
//!
//! Detection goes as on the board: every captured frame the detector can take (its own thread;
//! a frame captured while it is busy is not detected and counts in `detect.frames_skipped`),
//! whether a host polls and frames are sent or not. The detector is
//! [`FrameDetector`](crate::detect::FrameDetector) on the frame in the sensor's format (RAW8,
//! or RAW10 with the 10-bit threshold), its blobs split by their peaks above the last
//! background; a sensor may instead give a frame's blobs itself ([`Sensor::blobs`]). The engine
//! applies the area filter, gives the blobs their IDs (`espion_vision::track`, as the board),
//! takes the next automatic threshold, and sends one
//! [`FrameBlobs`](espion_proto::cam::FrameBlobs) per detected frame while a host polls,
//! whatever "Send frames" and `max_fps` say, after any answer and before the next chunk. A
//! frame the board's core 1 would not keep up with (a model of its time,
//! [`board_detect_ns`]) is cut as on the board: counted, no blobs, its background still moving
//! the automatic threshold. The automatic exposure takes one step of
//! [`auto_exposure`](espion_proto::cam::auto_exposure) every [`AUTO_EXPOSURE_PERIOD_MS`] with
//! the highest peak of the blobs sent in the period.
//!
//! What the camera sees is the board's [`Sensor`]; with a test pattern on, the board renders
//! the pattern itself ([`render_pattern`]: bars, squares or noise, a white bar moving 8 pixels
//! per frame and the frame number in white digits). The sensor also gives the board's
//! identity (MAC), its accelerometer and its PTP state (by default a made-up lock,
//! [`ptp_state`]).
//!
//! Each [`Board`] has its own socket and threads, so several run side by side in one process.

pub mod camera;
mod detector;
mod encoder;
mod engine;
mod link;
mod pattern;
mod ptp;
#[cfg(test)]
mod tests;

use std::{
    io,
    net::{SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub use detector::board_detect_ns;
pub use encoder::encode_jpeg;
use espion_proto::cam::{
    AUTO_EXPOSURE_PERIOD_MS, AUTO_QUALITY_PERIOD_MS, Blob, CamError, CameraSettings,
    DetectSettings, Encoding, Format, FrameSync, ImuState, PtpState, Readout, StreamSettings,
    TestPattern,
};
pub use pattern::{Canvas, encode_line, render_pattern};
pub use ptp::{FAKE_MAC, ptp_state};

/// Ethernet bytes per datagram besides its UDP payload: UDP (8) and IPv6 (40) headers,
/// Ethernet header (14) and FCS (4), preamble and start delimiter (8), inter-frame gap (12).
pub const WIRE_OVERHEAD: usize = 8 + 40 + 14 + 4 + 8 + 12;

/// The camera settings a board starts with by default: the full window, RAW8, 120 Hz,
/// automatic exposure.
pub const fn default_camera() -> CameraSettings {
    CameraSettings {
        format: Format::Raw8,
        width: 1280,
        height: 800,
        readout: Readout::Crop,
        origin: None,
        rate_mhz: 120_000,
        tolerance_mhz: 500,
        exposure_lines: 200,
        gain_sixteenths: 32,
        test_pattern: TestPattern::Off,
        auto_exposure: true,
    }
}

/// The stream settings a board starts with by default: on, JPEG at quality 90 with automatic
/// quality, no rate limit.
pub const fn default_stream() -> StreamSettings {
    StreamSettings {
        enabled: true,
        encoding: Encoding::Jpeg,
        max_fps: 0,
        jpeg_quality: 90,
        auto_quality: true,
    }
}

/// One frame the board captures, as its sensor is asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capture {
    /// The board's frame number (`FrameChunk::frame`, `FrameBlobs::frame`): captures since
    /// its start, wrapping.
    pub number: u32,
    /// When it was exposed.
    pub at: Instant,
    /// Its place on the rig's timeline, from the sensor's trigger schedule; `None` while the
    /// sensor free-runs.
    pub sync: Option<FrameSync>,
    /// The LEDs were off for it ([`FrameBlobs::DARK`](espion_proto::cam::FrameBlobs::DARK)).
    pub dark: bool,
}

/// One frame of a sensor's trigger schedule ([`Sensor::trigger`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trigger {
    /// When the frame is exposed.
    pub at: Instant,
    /// What its [`FrameBlobs::sync`](espion_proto::cam::FrameBlobs::sync) says.
    pub sync: FrameSync,
    /// The LEDs are off for it ([`FrameBlobs::DARK`](espion_proto::cam::FrameBlobs::DARK)).
    pub dark: bool,
}

/// What a board's camera sees with the test pattern off, and the rest of the board's own
/// figures: its identity, accelerometer and PTP state. Called from the board's threads (the
/// engine, the encoder and the detector), so it is shared.
pub trait Sensor: Send + Sync {
    /// The picture of `capture` in the settings' size, in raw `encoding` (RAW8 or packed CSI-2
    /// RAW10), with brightness following exposure and gain as the scene wants, into `out`
    /// (resized to the frame length). Every frame sent (chunks, JPEG) comes from it, and the
    /// detector's when [`blobs`](Self::blobs) gives none.
    fn render(&self, c: &CameraSettings, encoding: Encoding, capture: &Capture, out: &mut Vec<u8>);

    /// The blobs of `capture` in the settings' window, as the detector would measure them
    /// (centre, width, flux, area, peak; IDs are ignored), before the area filter, into `out`
    /// (cleared): `true` when the sensor gives them, so the frame is neither rendered nor
    /// detected nor cut. `false` (the default): the board detects the rendered frame.
    fn blobs(&self, c: &CameraSettings, capture: &Capture, out: &mut Vec<Blob>) -> bool {
        let _ = (c, capture, out);
        false
    }

    /// The first frame of the sensor's trigger schedule exposed strictly after `after`, or
    /// `None` (the default) to free-run at the mode's frame rate without a [`FrameSync`].
    fn trigger(&self, after: Instant) -> Option<Trigger> {
        let _ = after;
        None
    }

    /// The board's MAC (`State::mac`).
    fn mac(&self) -> [u8; 6] {
        FAKE_MAC
    }

    /// The board's accelerometer at `now` (`State::imu`); `None` (the default) without one,
    /// as the ESP32-P4-ETH.
    fn imu(&self, now: Instant) -> Option<ImuState> {
        let _ = now;
        None
    }

    /// The board's PTP state at `now`, `uptime` after the board's start (`State::ptp`).
    /// `pps_reported`: the PPS captures reported in the previous state, for the sensor to
    /// update. Default: the made-up lock of [`ptp_state`].
    fn ptp(&self, now: Instant, uptime: Duration, pps_reported: &mut u32) -> Option<PtpState> {
        let _ = now;
        Some(ptp_state(uptime, pps_reported))
    }
}

/// The frame of `capture` a board with `sensor` sends in these settings, in raw `encoding`,
/// into `out` (resized to the frame length): its test pattern ([`render_pattern`]), or with
/// the test pattern off its sensor's picture.
pub fn render(
    sensor: &dyn Sensor,
    c: &CameraSettings,
    encoding: Encoding,
    capture: &Capture,
    out: &mut Vec<u8>,
) {
    if c.test_pattern == TestPattern::Off {
        sensor.render(c, encoding, capture, out);
    } else {
        render_pattern(c, encoding, capture.number, out);
    }
}

/// Datagrams held back on the link ([`LinkConfig::late`]): each kept datagram is late with
/// probability `share`, then held `delay` plus a uniform draw in `0..=spread`. Held datagrams
/// go out in the order they fall due; the others are not held, so they overtake them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Late {
    /// Fraction of datagrams held, 0..=1.
    pub share: f64,
    /// Shortest hold.
    pub delay: Duration,
    /// Spread of the hold above `delay`.
    pub spread: Duration,
}

/// The board's link: rate limit, loss and late datagrams, all of every kind of datagram.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkConfig {
    /// Line-rate limit in Mbit/s, Ethernet bytes on the wire; `None`: as fast as it can.
    pub mbps: Option<f64>,
    /// Fraction of datagrams lost, 0..=1.
    pub loss: f64,
    /// Datagrams held back; `None`: none.
    pub late: Option<Late>,
    /// Seed of the loss and lateness draws.
    pub seed: u64,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            mbps: None,
            loss: 0.0,
            late: None,
            seed: 0x9281,
        }
    }
}

/// How a board runs.
#[derive(Debug, Clone, Copy)]
pub struct BoardConfig {
    /// Address to listen on (port 0: any free port).
    pub bind: SocketAddr,
    /// The link's faults.
    pub link: LinkConfig,
    /// Camera settings at start (must pass [`camera::validate`]).
    pub camera: CameraSettings,
    /// Stream settings at start.
    pub stream: StreamSettings,
    /// Detection settings at start (checked against the camera's format).
    pub detect: DetectSettings,
}

impl Default for BoardConfig {
    fn default() -> Self {
        Self {
            bind: (std::net::Ipv6Addr::LOCALHOST, 0).into(),
            link: LinkConfig::default(),
            camera: default_camera(),
            stream: default_stream(),
            detect: DetectSettings::DEFAULT,
        }
    }
}

/// A running board; stops when dropped.
#[derive(Debug)]
pub struct Board {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Board {
    /// Checks the settings, binds and starts the board on its own threads, seeing `sensor`.
    pub fn spawn(cfg: BoardConfig, sensor: Arc<dyn Sensor>) -> io::Result<Self> {
        let invalid = |e: CamError| io::Error::new(io::ErrorKind::InvalidInput, e.to_string());
        let mode = camera::validate(&cfg.camera, cfg.stream.encoding).map_err(invalid)?;
        cfg.stream
            .check(cfg.camera.format, cfg.camera.width, cfg.camera.height)
            .map_err(invalid)?;
        cfg.detect.check(cfg.camera.format).map_err(invalid)?;
        let sock = UdpSocket::bind(cfg.bind)?;
        let addr = sock.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let name = |what: &str| format!("board-{}-{what}", addr.port());

        let rsock = sock.try_clone()?;
        rsock.set_read_timeout(Some(Duration::from_millis(50)))?;
        let rstop = stop.clone();
        let rtx = tx.clone();
        let receiver = thread::Builder::new().name(name("rx")).spawn(move || {
            let mut buf = [0u8; 2048];
            while !rstop.load(Ordering::Relaxed) {
                if let Ok((n, src)) = rsock.recv_from(&mut buf)
                    && rtx
                        .send(engine::Event::Datagram(buf[..n].to_vec(), src))
                        .is_err()
                {
                    break;
                }
            }
        })?;

        let slot: Arc<encoder::Slot> = Arc::default();
        let (estop, eslot, etx, esensor) = (stop.clone(), slot.clone(), tx.clone(), sensor.clone());
        let encoder = thread::Builder::new()
            .name(name("jpeg"))
            .spawn(move || encoder::run(&eslot, &etx, &estop, &*esensor))?;

        let detect: Arc<detector::Slot> = Arc::default();
        let (dstop, dslot, dsensor) = (stop.clone(), detect.clone(), sensor.clone());
        let detector = thread::Builder::new()
            .name(name("detect"))
            .spawn(move || detector::run(&dslot, &tx, &dstop, &*dsensor))?;

        let estop = stop.clone();
        let engine = thread::Builder::new().name(name("engine")).spawn(move || {
            engine::Engine::new(sock, rx, slot, detect, sensor, &cfg, mode).run(&estop);
        })?;
        Ok(Self {
            addr,
            stop,
            threads: vec![receiver, encoder, detector, engine],
        })
    }

    /// The address the board listens on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Period of the automatic exposure ([`AUTO_EXPOSURE_PERIOD_MS`]).
const EXPOSURE_PERIOD: Duration = Duration::from_millis(AUTO_EXPOSURE_PERIOD_MS as u64);

/// Period of the automatic quality ([`AUTO_QUALITY_PERIOD_MS`]).
const QUALITY_PERIOD: Duration = Duration::from_millis(AUTO_QUALITY_PERIOD_MS as u64);

/// µs from `from` to `to` (0 when `to` is earlier).
fn us_between(from: Instant, to: Instant) -> u32 {
    to.saturating_duration_since(from)
        .as_micros()
        .min(u128::from(u32::MAX)) as u32
}

/// `us` as a `u16`, saturated.
fn sat16(us: u32) -> u16 {
    us.min(u32::from(u16::MAX)) as u16
}
