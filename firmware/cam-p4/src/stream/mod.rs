//! The camera stream service: the protocol of `espion_proto::cam` on UDP [`CAM_PORT`]
//! (`docs/protocol.md`, "Camera stream"). `firmware/poc-p4-stream/README.md` has the
//! measurements behind this shape. Not in the `boost-test` image.
//!
//! The port opens once the self-test is over and the image is confirmed ([`start`]). The camera
//! and core 1 stay off until the first host asks, so a board nobody watches is in bring-up
//! mode's quiet state. The LEDs stay off until a host turns them on ([`lamps`], `crate::leds`).
//!
//! The network, the stream's tasks and every interrupt run on core 0's executor; core 1, bare,
//! reads the camera's strips: it detects blobs on them, copies them into frame buffers in PSRAM
//! and feeds the JPEG encoder. Tasks:
//!
//! - **control** ([`control_task`]): receives the requests, checks them ([`settings`]), applies
//!   them (a mode or controls through the capture task), and queues the answer.
//! - **capture** ([`capture::task`]): the sensor and its automatic exposure, the receiver, core 1's
//!   results and the watch over it.
//! - **encode** ([`jpeg::task`]): the hardware encoder and the automatic quality.
//! - **send** ([`send::task`]): the only sender: answers, `FrameBlobs`, then the frame in flight
//!   within the host's bandwidth limit.
//!
//! **Flash** ([`stop`], `crate::quiet`): before the first flash write (an update, or going back to the
//! previous image) the camera stops and core 1 goes idle, until the restart.
//!
//! **Frames in step** (`sync`): a window the sensor can be triggered in at 120 Hz, asked for at
//! exactly that rate, is triggered on the rig's schedule ([`settings`]), and its `FrameBlobs` say
//! which frame of it they are. Any other runs free, without `sync`.

mod camera;
mod capture;
mod detect;
mod frames;
mod jpeg;
mod send;

use core::cell::RefCell;
use core::future::poll_fn;
use core::sync::atomic::AtomicU32;

use cam_logic::camera::{self as settings, DEFAULT as DEFAULT_CAMERA};
use cam_logic::clock::Clock;
use cam_logic::lamp::Host;
use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Stack};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_hal::peripherals::{CPU_CTRL, FROM_CPU_INTR2, I2C1, VDMA_CH0, VDMA_CH1};
use esp32p4_pie::Pie;
use espion_proto::cam::{
    CAM_PORT, CamError, CameraSettings, Counters, DetectSettings, DetectState, EncodeSpan,
    EncoderState, Encoding, Exposure, Format, FrameTiming, LedSettings, LedState, MAX_DATAGRAM,
    Message, Op, Reply, Request, Response, STREAM_TIMEOUT_MS, State, StreamSettings,
};
use ov9281::Mode;
use static_cell::{ConstStaticCell, StaticCell};

use crate::board::CameraOff;
use crate::sync::trigger;
use crate::{chip, watchdog};
use camera::{BUFFER_LEN, Controls};

/// The stream settings at boot (the simulated boards'): on, JPEG at quality 90 with the automatic
/// quality, no limits.
const DEFAULT_STREAM: StreamSettings = StreamSettings {
    enabled: true,
    encoding: Encoding::Jpeg,
    max_fps: 0,
    jpeg_quality: 90,
    auto_quality: true,
    max_kbps: 0,
};

/// How long [`stop`] waits for the camera: a start in progress (a second at most), then the stop.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// Datagrams the TX ring holds: answers, and frames until the host's MAC is known. At least two:
/// smoltcp asks for [`MAX_DATAGRAM`] contiguous bytes, which a ring of less than twice that
/// cannot always offer.
const TX_PACKETS: usize = 3;
/// Bytes of the RX ring: requests are about 40 bytes.
const RX_BYTES: usize = 2048;
/// Metadata slots of a ring: one per 300 B, plus two. On the TX side they must outnumber the
/// datagrams the ring holds, with one to spare for the wrap padding (smoltcp 0.13.1,
/// `poc-p4-stream` README, "The Ethernet driver", item 7).
const fn meta_slots(payload: usize) -> usize {
    payload / 300 + 2
}
const TX_META: usize = meta_slots(TX_PACKETS * MAX_DATAGRAM);
const RX_META: usize = meta_slots(RX_BYTES);

static RX_META_BUF: ConstStaticCell<[PacketMetadata; RX_META]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; RX_META]);
static RX_BUF: ConstStaticCell<[u8; RX_BYTES]> = ConstStaticCell::new([0; RX_BYTES]);
static TX_META_BUF: ConstStaticCell<[PacketMetadata; TX_META]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; TX_META]);
static TX_BUF: ConstStaticCell<[u8; TX_PACKETS * MAX_DATAGRAM]> =
    ConstStaticCell::new([0; TX_PACKETS * MAX_DATAGRAM]);
static REQUEST_BUF: ConstStaticCell<[u8; MAX_DATAGRAM]> = ConstStaticCell::new([0; MAX_DATAGRAM]);
static SOCKET: StaticCell<RefCell<UdpSocket<'static>>> = StaticCell::new();
static PIE: StaticCell<Pie> = StaticCell::new();

/// What the service needs besides the stack.
pub struct Resources {
    /// The camera's lines, the module off.
    pub pins: CameraOff,
    /// PSRAM for the frame and file buffers, 128-byte aligned.
    pub psram: &'static mut [u8],
    pub cpu: CPU_CTRL<'static>,
    /// Core 1 raises it with each result.
    pub core1_irq: FROM_CPU_INTR2<'static>,
    /// The sensor's bus.
    pub i2c1: I2C1<'static>,
    /// The strips from the receiver.
    pub vdma0: VDMA_CH0<'static>,
    /// Core 1's copies.
    pub vdma1: VDMA_CH1<'static>,
}

/// What the capture task gets.
struct CaptureResources {
    pins: CameraOff,
    i2c1: I2C1<'static>,
    vdma0: Option<VDMA_CH0<'static>>,
    pool: frames::Pool,
    mode: Mode,
    controls: Controls,
    auto_exposure: bool,
    core1: Option<detect::Core1Resources>,
    /// The result side of detection.
    work: Option<detect::Work>,
}

/// The stream state the tasks share; every access is one short critical section.
struct Shared {
    /// Where answers and frames go: the source of the last valid request.
    peer: Option<IpEndpoint>,
    last_request: Instant,
    stream: StreamSettings,
    generation: u32,
    /// Bumped to abort the frame in flight (new mode, new encoding, stream off).
    epoch: u32,
    /// A raw frame is being sent.
    sending: bool,
    /// `max_fps`: the earliest capture time of the next frame to send.
    next_send: Instant,
    counters: Counters,
    /// The JPEG encoder's part of the state (the encode task keeps it).
    encoder: EncoderState,
    /// The last frame sent whole (the send task keeps it).
    timing: Option<FrameTiming>,
    /// The detector's state: settings, threshold of the next frame, background, counters.
    /// Its detect times are summed in `detect_us`.
    detect: DetectState,
    /// Detect times since the last [`State`]: sum, frames, longest (µs).
    detect_us: (u64, u32, u32),
    /// Bumped by every camera stop and settings change: core 1's results of frames detected
    /// with the settings before are not used.
    detect_serial: u32,
    /// The sensor format the detection settings are for ([`DetectSettings::for_format`] at a
    /// start in the other format).
    detect_format: Format,
    /// Exposure and gain in use (the capture task keeps it).
    exposure: Exposure,
    /// Core 1's cycle counter, which times the frames (the capture task keeps it).
    core1_time: Clock,
    /// A host turned the LEDs on.
    leds: bool,
    /// How often one turned them off, or fell silent, since boot.
    leds_off: u32,
    /// The run going on, for the encode task (`None`: no mode running).
    live: Option<jpeg::LiveRun>,
}

impl Shared {
    /// Abandons the frame in flight: the send task drops it at its next chunk, and the next
    /// captured frame may go out at once.
    const fn abort(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.sending = false;
    }

    /// Frames go out: the stream is on and a host asked within [`STREAM_TIMEOUT_MS`].
    fn active(&self, now: Instant) -> bool {
        self.stream.enabled && self.host_active(now)
    }

    /// Turns the LEDs on, or off.
    const fn set_leds(&mut self, on: bool) {
        self.leds = on;
        if !on {
            self.leds_off = self.leds_off.wrapping_add(1);
        }
    }

    /// A host asked within [`STREAM_TIMEOUT_MS`]: `FrameBlobs` go out, whether frames do or
    /// not.
    fn host_active(&self, now: Instant) -> bool {
        self.peer.is_some()
            && now - self.last_request < Duration::from_millis(u64::from(STREAM_TIMEOUT_MS))
    }

    /// `max_fps`: whether a frame taken at `now` may go out (then the next one is due one
    /// interval later), with half a frame period (`period_us`) of slack.
    fn admit(&mut self, now: Instant, period_us: u64) -> bool {
        if self.stream.max_fps == 0 {
            return true;
        }
        let at = now.as_micros();
        let slack = period_us / 2;
        let next = self.next_send.as_micros();
        if at + slack < next {
            return false;
        }
        let interval = 1_000_000 / u64::from(self.stream.max_fps);
        let next = (next + interval).max((at + interval).saturating_sub(slack));
        self.next_send = Instant::from_micros(next);
        true
    }
}

static SHARED: Mutex<RefCell<Shared>> = Mutex::new(RefCell::new(Shared {
    peer: None,
    last_request: Instant::from_ticks(0),
    stream: DEFAULT_STREAM,
    generation: 1,
    epoch: 0,
    sending: false,
    next_send: Instant::from_ticks(0),
    counters: Counters {
        frames_captured: 0,
        frames_sent: 0,
        frames_skipped: 0,
        capture_errors: 0,
        datagrams_sent: 0,
    },
    encoder: EncoderState {
        quality: DEFAULT_STREAM.jpeg_quality,
        frame_len: 0,
        encode_us: 0,
        errors: 0,
        frames_skipped: 0,
    },
    timing: None,
    detect: DetectState {
        settings: DetectSettings::DEFAULT,
        threshold: DetectSettings::DEFAULT.threshold,
        background_median: 0,
        background_sigma: 0,
        detect_us_mean: 0,
        detect_us_max: 0,
        frames_detected: 0,
        frames_skipped: 0,
        frames_cut: 0,
        blobs_dropped: 0,
        blobs_filtered: 0,
        fault: false,
        // Until the camera runs.
        available: false,
    },
    detect_us: (0, 0, 0),
    detect_serial: 0,
    detect_format: DEFAULT_CAMERA.format,
    exposure: Exposure {
        lines: DEFAULT_CAMERA.exposure_lines,
        gain_sixteenths: DEFAULT_CAMERA.gain_sixteenths,
    },
    // The capture task sets it with core 1.
    core1_time: Clock::new(0),
    leds: false,
    leds_off: 0,
    live: None,
}));

/// Microseconds the send task spent on frames, from a frame's first chunk to its end (wraps):
/// how busy the link is, for the automatic quality.
static SEND_BUSY_US: AtomicU32 = AtomicU32::new(0);

fn shared<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    critical_section::with(|cs| f(&mut SHARED.borrow_ref_mut(cs)))
}

/// What the hosts ask of the LEDs. One that stops asking no longer wants them on.
pub fn lamps(now: Instant) -> Host {
    shared(|s| Host {
        on: s.leds && s.host_active(now),
        offs: s.leds_off,
    })
}

/// Raised by every valid request: the capture task waits for the first.
static HOST: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// The camera is off for good.
static OFF: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// What the service does ([`stop`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Its tasks do not run yet.
    Waiting,
    Running,
    /// Off until the restart.
    Stopped,
}

static PHASE: Mutex<core::cell::Cell<Phase>> = Mutex::new(core::cell::Cell::new(Phase::Waiting));

fn set_phase(p: Phase) -> Phase {
    critical_section::with(|cs| PHASE.borrow(cs).replace(p))
}

/// What is asked of the capture task.
enum Cmd {
    /// Restart the camera in `mode`; bump the generation if the layout changes. Answered on
    /// [`DONE`].
    Apply {
        mode: Mode,
        controls: Controls,
        auto_exposure: bool,
        layout_changed: bool,
    },
    /// Exposure, gain, test pattern of the running mode, from which the automatic exposure goes on
    /// if it is on. Answered on [`DONE`].
    Controls {
        controls: Controls,
        auto_exposure: bool,
    },
    /// The camera off for good. Answered on [`OFF`].
    Off,
}

static CMDS: Channel<CriticalSectionRawMutex, Cmd, 2> = Channel::new();
static DONE: Signal<CriticalSectionRawMutex, Result<(), CamError>> = Signal::new();

/// An answer for the send task, which encodes it straight into the socket's ring.
struct Outgoing {
    to: IpEndpoint,
    response: Response,
}

static RESPONSES: Channel<CriticalSectionRawMutex, Outgoing, 2> = Channel::new();

/// What a [`Job`] sends, held until the send ends or is abandoned.
enum Payload {
    /// A captured frame.
    Raw(frames::FrameBuf),
    /// A file of the encode task.
    Jpeg(jpeg::Out),
}

impl core::ops::Deref for Payload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Raw(f) => f,
            Self::Jpeg(o) => o,
        }
    }
}

/// A frame handed to the send task, with what its chunks carry: the first `len` bytes of `data`.
struct Job {
    data: Payload,
    /// `data` is packed RAW10 and goes out as RAW8: each chunk takes the first 4 bytes of
    /// every 5.
    high_bits: bool,
    /// Frame number: captured frames since boot, from 0.
    number: u32,
    generation: u32,
    /// [`Shared::epoch`] when it was handed over; the send task drops it when that changes.
    epoch: u32,
    /// Encoding on the wire.
    encoding: Encoding,
    /// Bytes of the frame on the wire (`frame_len` of its chunks).
    len: u32,
    width: u16,
    height: u16,
    timestamp_us: u64,
    /// The JPEG encode the frame went through ([`FrameTiming::encode`]).
    encode: Option<EncodeSpan>,
}

/// The next frame for the send task. Raw: at most one in flight ([`Shared::sending`]). JPEG:
/// the newest file waits here while the send task sends the one before.
static JOB: Signal<CriticalSectionRawMutex, Job> = Signal::new();

/// Opens the service once the image is confirmed (one on trial may still have to write the
/// flash, and is judged without the camera's load).
#[embassy_executor::task]
pub async fn start(spawner: Spawner, stack: Stack<'static>, res: Resources) {
    while watchdog::trial_left().is_some() {
        Timer::after_millis(100).await;
    }
    open(spawner, stack, res);
}

#[allow(
    clippy::large_stack_frames,
    reason = "once, on the main stack, which has most of internal RAM"
)]
#[inline(never)]
fn open(spawner: Spawner, stack: Stack<'static>, res: Resources) {
    if set_phase(Phase::Running) == Phase::Stopped {
        // An update came first.
        set_phase(Phase::Stopped);
        return;
    }
    let pie = match Pie::enable() {
        Ok(p) => &*PIE.init(p),
        Err(e) => {
            log::error!("stream: PIE: {e}, no camera stream");
            set_phase(Phase::Waiting);
            return;
        }
    };
    let mode = settings::validate(
        &DEFAULT_CAMERA,
        DEFAULT_STREAM.encoding,
        trigger::available(),
    )
    .expect("the default settings are valid");
    let applied = settings::applied(&DEFAULT_CAMERA, &mode);
    let (pool, rest) = res.psram.split_at_mut(frames::BUFFERS * BUFFER_LEN);
    let (files, _) = rest.split_at_mut(jpeg::OUT_BUFFERS * jpeg::OUT_LEN);
    let mut sock = UdpSocket::new(
        stack,
        RX_META_BUF.take(),
        RX_BUF.take(),
        TX_META_BUF.take(),
        TX_BUF.take(),
    );
    sock.bind(CAM_PORT)
        .expect("a new socket, a port that is not 0");
    let sock = &*SOCKET.init(RefCell::new(sock));
    let (blobs_tx, blobs_rx) = detect::blobs_queue();
    spawner.spawn(send::task(sock, pie, blobs_rx).unwrap());
    spawner.spawn(control_task(sock, applied, mode).unwrap());
    spawner.spawn(jpeg::task(files).unwrap());
    spawner.spawn(
        capture::task(CaptureResources {
            pins: res.pins,
            i2c1: res.i2c1,
            vdma0: Some(res.vdma0),
            pool: frames::Pool::new(pool),
            mode,
            controls: Controls::from(&applied),
            auto_exposure: applied.auto_exposure,
            core1: Some(detect::Core1Resources {
                cpu: res.cpu,
                irq: res.core1_irq,
                vdma1: res.vdma1,
            }),
            work: Some(detect::Work::new(blobs_tx)),
        })
        .unwrap(),
    );
    log::info!("stream: camera stream on UDP {CAM_PORT}; the camera starts with the first host");
}

/// Stops the camera and core 1's work until the restart. Returns once
/// they are off (at most [`STOP_TIMEOUT`]); at once if they are already.
pub async fn stop() {
    if set_phase(Phase::Stopped) != Phase::Running {
        return;
    }
    shared(|s| s.set_leds(false));
    CMDS.send(Cmd::Off).await;
    if with_timeout(STOP_TIMEOUT, OFF.wait()).await.is_err() {
        log::error!("stream: the camera did not stop");
    }
}

/// The settings as applied, owned by the control task.
struct Control {
    camera: CameraSettings,
    mode: Mode,
    /// The last request executed, its source and its result. A repeat of it (the host repeats
    /// a request it has no answer to yet, with the same number) is answered with that result
    /// and not executed again.
    last: Option<(IpEndpoint, Request, Result<(), CamError>)>,
}

#[allow(
    clippy::large_stack_frames,
    reason = "a spawned task: its future lives in the task's static storage, and its poll frame \
    (1.6 KiB, mostly the inlined channel futures) is on the main stack, which has most of \
    internal RAM"
)]
#[embassy_executor::task]
async fn control_task(
    sock: &'static RefCell<UdpSocket<'static>>,
    camera: CameraSettings,
    mode: Mode,
) {
    let buf = REQUEST_BUF.take();
    let mut c = Control {
        camera,
        mode,
        last: None,
    };
    loop {
        let Ok((n, meta)) = poll_fn(|cx| sock.borrow().poll_recv_from(buf, cx)).await else {
            continue;
        };
        let Some(req) = accept(&buf[..n], meta.endpoint) else {
            continue;
        };
        let result = match c.prepare(&req, meta.endpoint) {
            Step::Done(r) => r,
            Step::Camera { cmd, applied, mode } => {
                CMDS.send(cmd).await;
                let r = DONE.wait().await;
                if r.is_ok() {
                    (c.camera, c.mode) = (applied, mode);
                }
                r
            }
        };
        c.last = Some((meta.endpoint, req, result));
        RESPONSES
            .send(c.answer(req.seq, meta.endpoint, result))
            .await;
    }
}

/// Decodes a datagram; a valid request makes its source the destination and refreshes the
/// timeout.
#[inline(never)]
fn accept(datagram: &[u8], from: IpEndpoint) -> Option<Request> {
    let Ok(Message::Request(req)) = Message::decode(datagram) else {
        return None;
    };
    let now = Instant::now();
    shared(|s| {
        if !s.host_active(now) {
            // The host before has left them on.
            s.set_leds(false);
        }
        s.peer = Some(from);
        s.last_request = now;
    });
    HOST.signal(());
    Some(req)
}

/// What a request needs after its checks.
enum Step {
    /// Answered without the camera.
    Done(Result<(), CamError>),
    /// The capture task applies `cmd`; then the settings are `applied` with `mode`.
    Camera {
        cmd: Cmd,
        applied: CameraSettings,
        mode: Mode,
    },
}

impl Control {
    /// Every check of the request, and what applying it takes; a repeat of the last request
    /// is not applied again.
    #[inline(never)]
    fn prepare(&mut self, req: &Request, from: IpEndpoint) -> Step {
        if let Some((ep, last, r)) = &self.last
            && *ep == from
            && last == req
        {
            return Step::Done(*r);
        }
        match &req.op {
            Op::GetState | Op::Poll => Step::Done(Ok(())),
            Op::SetStream(s) => Step::Done(self.set_stream(*s)),
            Op::SetDetect(d) => Step::Done(self.set_detect(*d)),
            Op::SetLeds(l) => Step::Done(if crate::leds::report().is_some() {
                shared(|s| s.set_leds(l.enabled));
                Ok(())
            } else {
                Err(CamError::NoLeds)
            }),
            Op::SetCamera(c) => {
                let mode = match settings::validate(
                    c,
                    shared(|s| s.stream.encoding),
                    trigger::available(),
                ) {
                    Ok(m) => m,
                    Err(e) => return Step::Done(Err(e)),
                };
                let applied = settings::applied(c, &mode);
                let controls = Controls::from(&applied);
                if mode != self.mode {
                    Step::Camera {
                        cmd: Cmd::Apply {
                            mode,
                            controls,
                            auto_exposure: applied.auto_exposure,
                            layout_changed: settings::layout(&applied)
                                != settings::layout(&self.camera),
                        },
                        applied,
                        mode,
                    }
                } else if controls != self.controls_in_use()
                    || applied.auto_exposure != self.camera.auto_exposure
                {
                    Step::Camera {
                        cmd: Cmd::Controls {
                            controls,
                            auto_exposure: applied.auto_exposure,
                        },
                        applied,
                        mode,
                    }
                } else {
                    self.camera = applied;
                    Step::Done(Ok(()))
                }
            }
        }
    }

    /// The controls the sensor runs with: exposure and gain in use (the automatic exposure's
    /// while it is on), the applied test pattern.
    fn controls_in_use(&self) -> Controls {
        let e = shared(|s| s.exposure);
        Controls {
            exposure_lines: e.lines,
            gain: ov9281::Gain::from_sixteenths(e.gain_sixteenths),
            ..Controls::from(&self.camera)
        }
    }

    /// The response: the state after the request, or the error.
    #[allow(
        clippy::large_stack_frames,
        reason = "once per request: the response carries the whole state"
    )]
    #[inline(never)]
    fn answer(&self, seq: u32, to: IpEndpoint, r: Result<(), CamError>) -> Outgoing {
        Outgoing {
            to,
            response: Response {
                seq,
                reply: match r {
                    Ok(()) => Reply::State(self.state()),
                    Err(e) => Reply::Error(e),
                },
            },
        }
    }

    /// The checks of [`StreamSettings::check`] against the running mode, then the settings. The
    /// quality in use starts over at the set quality, except when only the limits change: a
    /// host that shares its link again must not make every board jump to its largest files.
    fn set_stream(&mut self, st: StreamSettings) -> Result<(), CamError> {
        st.check(self.camera.format, self.camera.width, self.camera.height)?;
        let now = Instant::now();
        shared(|s| {
            if st.encoding != s.stream.encoding {
                s.generation = s.generation.wrapping_add(1);
                s.abort();
            } else if !st.enabled {
                s.abort();
            }
            let same = StreamSettings {
                max_fps: st.max_fps,
                max_kbps: st.max_kbps,
                ..s.stream
            } == st;
            if !same {
                s.encoder.quality = st.jpeg_quality;
            }
            s.stream = st;
            s.next_send = now;
        });
        Ok(())
    }

    /// The checks of [`DetectSettings::check`] against the running format, then the settings.
    /// The threshold in use becomes the set one with the automatic threshold off; with it on,
    /// the next frame's background and blobs choose it. Frames core 1 detected under the
    /// settings before are stale (a new detection serial): neither counted nor sent.
    fn set_detect(&mut self, d: DetectSettings) -> Result<(), CamError> {
        d.check(self.camera.format)?;
        shared(|s| {
            s.detect.settings = d;
            if !d.auto_threshold {
                s.detect.threshold = d.threshold;
            }
            s.detect_serial = s.detect_serial.wrapping_add(1) & !(1 << 31);
        });
        Ok(())
    }

    /// The state now; the detect time's mean and maximum cover the frames detected since the
    /// last state, and start again.
    #[allow(
        clippy::large_stack_frames,
        reason = "once per request, on the main stack: the state is built here by value"
    )]
    fn state(&self) -> State {
        let (stream, generation, counters, encoder, timing, detect, exposure) = shared(|s| {
            let (sum, n, max) = core::mem::take(&mut s.detect_us);
            s.detect.detect_us_mean = sum.checked_div(u64::from(n)).unwrap_or(0) as u32;
            s.detect.detect_us_max = max;
            (
                s.stream,
                s.generation,
                s.counters,
                s.encoder,
                s.timing,
                s.detect,
                s.exposure,
            )
        });
        let mut camera = self.camera;
        if camera.auto_exposure {
            camera.exposure_lines = exposure.lines;
            camera.gain_sixteenths = exposure.gain_sixteenths;
        }
        State {
            camera,
            stream,
            mode: settings::mode_info(&self.mode),
            generation,
            counters,
            encoder,
            uptime_us: Instant::now().as_micros(),
            timing,
            detect,
            ptp: crate::sync::state(),
            mac: chip::mac(),
            imu: crate::imu::state(),
            chip_temp_mc: crate::temp::milli_celsius(),
            leds: crate::leds::report().map(|r| LedState {
                settings: LedSettings {
                    enabled: lamps(Instant::now()).on,
                },
                status: r.status,
                pulse_ns: r.pulse_ns,
                supply_permille: (u32::from(r.duty) * 1000 / u32::from(crate::boost::PERIOD))
                    as u16,
                headroom_mv: u16::try_from(r.in_pulse_mv).unwrap_or(u16::MAX),
                pulses: r.pulses,
            }),
        }
    }
}
