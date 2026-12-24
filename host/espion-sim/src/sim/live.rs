//! The live simulation: each simulated camera runs as a [`Board`] on UDP, so a real host talks
//! the whole camera stream to it (requests and their checks, polls, state, `FrameBlobs`,
//! frames). One [`Simulation`] drives them all in real time, and is the one source of truth:
//!
//! - **Time**: true (network) time is the time since [`LiveSim::start`]. Frame `k` of board
//!   `b` is exposed at its true exposure time, `T(k) + L + exposure / 2 − e_b`; the boards'
//!   trigger schedules ([`Sensor::trigger`]) are those instants, with the frame's `FrameSync`
//!   and dark flag from the simulation. The simulation is stepped as the boards ask for frames
//!   (a frame or two ahead of the clock) and keeps the last two seconds of them.
//! - **Blobs**: the simulation's (analytic or rendered path, as configured), given to the
//!   board's engine as its sensor's blobs ([`Sensor::blobs`]); the engine applies its area
//!   filter, gives the IDs with its own tracker and sends them as the board does. A host
//!   that sets another window (size or format) gets frames detected by the board's detector
//!   from the picture instead.
//! - **Picture** ([`Sensor::render`]): the frame's spots (markers and ambient light) drawn
//!   over the background noise as the rendered path draws them, scaled to the window asked
//!   for; its brightness is the simulation's, whatever the exposure and gain.
//! - **State**: the MAC, the PTP state (failover included) and the accelerometer (gravity
//!   and bumps) are the simulation's.
//! - **Link**: the engine's [`LinkConfig`] with the configuration's loss and late datagrams;
//!   the simulation's own network latencies are not applied (loopback's are).
//!
//! The truth of every frame stepped goes to a sidecar file as it runs ([`TruthWriter`]), its
//! events (bumps, failovers) when the simulation stops.

use std::{
    collections::VecDeque,
    io::{self, Write},
    net::{Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use espion_calib::Rig;
use espion_proto::cam::{
    Blob, CAM_PORT, CameraSettings, DetectSettings, Encoding, FrameSync, ImuState, Message,
    PtpState, StreamSettings,
};

use super::{
    Config, Frame, Simulation, frame_time_ns,
    noise::{key, tag},
    render::Picture,
    scene::WandPhase,
    truth::{Truth, TruthFrame, TruthWriter},
};
use crate::board::{Board, BoardConfig, Capture, Late, LinkConfig, Sensor, Trigger, encode_line};

/// Frames the live simulation keeps for the boards (2 s).
const KEEP: usize = 240;

/// Where the truth sidecar goes.
pub type TruthOut = Box<dyn Write + Send>;

/// How the live simulation runs.
pub struct LiveOptions {
    /// Board `i` listens on this address's port + `i`; port 0: any free port for each.
    pub bind: SocketAddr,
    /// Length of the run, s; `None`: until it is stopped. After it the boards free-run
    /// without a frame schedule.
    pub seconds: Option<f64>,
    /// The truth sidecar ([`TruthWriter`]).
    pub truth: Option<TruthOut>,
}

impl Default for LiveOptions {
    /// `[::1]:5009` and up, until stopped, no truth file.
    fn default() -> Self {
        Self {
            bind: (Ipv6Addr::LOCALHOST, CAM_PORT).into(),
            seconds: None,
            truth: None,
        }
    }
}

/// What the boards share.
struct Shared {
    start: Instant,
    /// The simulation's window, which its blobs and spots are in.
    camera: CameraSettings,
    macs: Vec<[u8; 6]>,
    pictures: Vec<Picture>,
    state: Mutex<LiveState>,
}

struct LiveState {
    sim: Simulation,
    /// The last frames stepped, in `k` order.
    frames: VecDeque<Frame>,
    truth: Option<TruthWriter<TruthOut>>,
    /// The first error writing the truth (it stops being written).
    truth_error: Option<io::Error>,
}

impl LiveState {
    /// Steps the simulation up to frame `k`; `false` past the run's end.
    fn ensure(&mut self, k: u64) -> bool {
        while self.sim.next_k() <= k {
            let Some(f) = self.sim.step() else {
                return false;
            };
            if let Some(w) = self.truth.as_mut()
                && let Err(e) = w.frame(&f.truth)
            {
                self.truth = None;
                self.truth_error = Some(e);
            }
            if self.frames.len() == KEEP {
                self.frames.pop_front();
            }
            self.frames.push_back(f);
        }
        true
    }

    /// Frame `k`, if it is kept.
    fn frame(&self, k: u64) -> Option<&Frame> {
        let first = self.frames.front()?.truth.k;
        self.frames
            .get(usize::try_from(k.checked_sub(first)?).ok()?)
    }

    /// The oldest frame kept.
    fn first_k(&self) -> u64 {
        self.frames.front().map_or(0, |f| f.truth.k)
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, LiveState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn since(&self, t: Instant) -> Duration {
        t.saturating_duration_since(self.start)
    }

    /// The simulation's window: its blobs hold for these settings.
    fn native(&self, c: &CameraSettings) -> bool {
        (c.width, c.height, c.format) == (self.camera.width, self.camera.height, self.camera.format)
    }
}

/// Board `board`'s sensor: the shared simulation seen from its camera.
struct SimSensor {
    shared: Arc<Shared>,
    board: usize,
}

impl Sensor for SimSensor {
    fn render(&self, c: &CameraSettings, encoding: Encoding, capture: &Capture, out: &mut Vec<u8>) {
        let sh = &*self.shared;
        let k = capture.sync.map_or(u64::from(capture.number), |s| s.k);
        let spots = capture
            .sync
            .and_then(|s| sh.lock().frame(s.k).map(|f| f.spots[self.board].clone()))
            .unwrap_or_default();
        let (w, h) = (usize::from(c.width), usize::from(c.height));
        let scale = f64::from(c.width) / f64::from(sh.camera.width);
        let (mut wx, mut wy) = (Vec::new(), Vec::new());
        let picture = &sh.pictures[self.board];
        match encoding {
            // JPEG is encoded from the 8-bit picture.
            Encoding::Raw8 | Encoding::Jpeg => {
                out.clear();
                out.resize(w * h, 0);
                picture.draw(self.board, k, &spots, scale, w, out, &mut wx, &mut wy);
            }
            Encoding::Raw10 => {
                let mut frame = vec![0u8; w * h];
                picture.draw(
                    self.board, k, &spots, scale, w, &mut frame, &mut wx, &mut wy,
                );
                let lb = Encoding::Raw10.line_bytes(c.width).unwrap_or(0) as usize;
                out.clear();
                out.resize(lb * h, 0);
                let mut line = vec![0u16; w];
                for (src, dst) in frame
                    .chunks_exact(w.max(1))
                    .zip(out.chunks_exact_mut(lb.max(1)))
                {
                    for (l, &v) in line.iter_mut().zip(src) {
                        *l = u16::from(v) << 2;
                    }
                    encode_line(Encoding::Raw10, &line, dst);
                }
            }
        }
    }

    fn blobs(&self, c: &CameraSettings, capture: &Capture, out: &mut Vec<Blob>) -> bool {
        let sh = &*self.shared;
        let Some(sync) = capture.sync else {
            return false;
        };
        if !sh.native(c) {
            return false;
        }
        let st = sh.lock();
        let Some(f) = st.frame(sync.k) else {
            return false;
        };
        match Message::decode(&f.datagrams[self.board].bytes) {
            Ok(Message::Blobs(b)) => {
                out.clear();
                out.extend(b.blobs());
                true
            }
            _ => false,
        }
    }

    fn triggers(&self) -> bool {
        true
    }

    fn trigger(&self, after: Instant) -> Option<Trigger> {
        let sh = &*self.shared;
        let after_ns = sh.since(after).as_nanos() as u64;
        let mut st = sh.lock();
        // The frame of the present instant, then the first exposed after it.
        let mut k = (after_ns * 3 / 25_000_000)
            .saturating_sub(1)
            .max(st.first_k());
        loop {
            if !st.ensure(k) {
                return None;
            }
            let f = st.frame(k)?;
            let tb = &f.truth.boards[self.board];
            // Whole ns, so the instant given is the one compared with the next `after`.
            let at_ns = tb.exposure_ns.max(0.0).round() as u64;
            if at_ns > after_ns {
                return Some(Trigger {
                    at: sh.start + Duration::from_nanos(at_ns),
                    sync: FrameSync {
                        k,
                        capture_ns: f.truth.capture_ns,
                        locked: tb.locked,
                    },
                    dark: tb.dark,
                });
            }
            k += 1;
        }
    }

    fn mac(&self) -> [u8; 6] {
        self.shared.macs[self.board]
    }

    fn imu(&self, now: Instant) -> Option<ImuState> {
        let sh = &*self.shared;
        let n = (sh.since(now).as_secs_f64() * 4.0) as u64;
        let st = sh.lock();
        let rig = st.sim.rig();
        Some(ImuState {
            gravity_ug: rig.gravity_ug(self.board, n),
            bumps: rig.cameras[self.board].bumps,
        })
    }

    fn ptp(&self, now: Instant, uptime: Duration, _: &mut u32) -> Option<PtpState> {
        let sh = &*self.shared;
        let t = sh.since(now).as_secs_f64();
        Some(sh.lock().sim.ptp_state(self.board, t, uptime.as_secs_f64()))
    }
}

/// The running simulation: its boards stop when it is stopped or dropped.
pub struct LiveSim {
    shared: Arc<Shared>,
    boards: Vec<Board>,
}

fn invalid(e: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e.to_string())
}

impl LiveSim {
    /// Starts the simulation of `cfg` (its `duration_s` aside: `opts.seconds` sets the run)
    /// and its boards.
    pub fn start(cfg: Config, opts: LiveOptions) -> io::Result<Self> {
        let seed = cfg.seed;
        let faults = cfg.faults;
        let optics = cfg.optics;
        let mut sim = Simulation::new(cfg).map_err(invalid)?;
        sim.set_frames(opts.seconds.map_or(u64::MAX, |s| {
            (s.max(0.0) * f64::from(super::FRAME_HZ)).floor() as u64
        }));
        let truth = opts
            .truth
            .map(|w| TruthWriter::new(w, &sim.truth(Vec::new())))
            .transpose()?;
        let n = sim.rig().cameras.len();
        let camera = sim.camera();
        let shared = Arc::new(Shared {
            start: Instant::now(),
            camera,
            macs: sim.rig().cameras.iter().map(|c| c.camera.mac.0).collect(),
            pictures: (0..n)
                .map(|b| {
                    Picture::new(
                        optics.background,
                        optics.background_sigma,
                        key(seed, &[tag::PIXELS, b as u64]),
                    )
                })
                .collect(),
            state: Mutex::new(LiveState {
                sim,
                frames: VecDeque::with_capacity(KEEP),
                truth,
                truth_error: None,
            }),
        });
        let late = (faults.late > 0.0).then(|| Late {
            share: faults.late,
            delay: Duration::from_secs_f64(faults.late_ms[0] / 1000.0),
            spread: Duration::from_secs_f64((faults.late_ms[1] - faults.late_ms[0]) / 1000.0),
        });
        let boards = (0..n)
            .map(|b| {
                let mut bind = opts.bind;
                if bind.port() != 0 {
                    bind.set_port(bind.port() + b as u16);
                }
                let cfg = BoardConfig {
                    bind,
                    link: LinkConfig {
                        mbps: None,
                        loss: faults.loss,
                        late,
                        seed: key(seed, &[tag::LOSS, b as u64, u64::MAX]),
                    },
                    camera,
                    stream: StreamSettings {
                        enabled: false,
                        encoding: Encoding::Jpeg,
                        max_fps: 0,
                        jpeg_quality: 90,
                        auto_quality: true,
                        max_kbps: 0,
                    },
                    detect: DetectSettings::DEFAULT,
                };
                let sensor = Arc::new(SimSensor {
                    shared: shared.clone(),
                    board: b,
                });
                Board::spawn(cfg, sensor)
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Self { shared, boards })
    }

    /// Each board's address, in board order.
    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.boards.iter().map(Board::addr).collect()
    }

    /// Each board's MAC, in board order.
    pub fn macs(&self) -> &[[u8; 6]] {
        &self.shared.macs
    }

    /// The window the simulation's blobs are in (the boards' camera settings at start).
    pub fn camera(&self) -> CameraSettings {
        self.shared.camera
    }

    /// True (network) time since the start.
    pub fn elapsed(&self) -> Duration {
        self.shared.since(Instant::now())
    }

    /// The frame being exposed now.
    pub fn now_k(&self) -> u64 {
        (self.elapsed().as_nanos() as f64 * 120.0 / 1e9) as u64
    }

    /// The run's end has passed (never without `seconds`).
    pub fn finished(&self) -> bool {
        let st = self.shared.lock();
        let end = st.sim.frames();
        end != u64::MAX && frame_time_ns(end) <= self.elapsed().as_nanos() as u64
    }

    /// Knocks camera `board` at the next frame stepped (1°, 5 mm): its true pose jumps and
    /// its bump counter moves.
    pub fn bump(&self, board: usize) -> io::Result<()> {
        if board >= self.boards.len() {
            return Err(invalid(format!("no board {board}")));
        }
        self.shared.lock().sim.bump(board);
        Ok(())
    }

    /// The grandmaster drops out at the next frame stepped, for `outage_s`.
    pub fn failover(&self, outage_s: f64) {
        self.shared.lock().sim.failover(outage_s);
    }

    /// Every bumped camera back to its pose at the start, from the next frame stepped (the
    /// bump counters stay).
    pub fn reset_bumps(&self) {
        self.shared.lock().sim.reset_bumps();
    }

    /// The boards whose camera is off its pose at the start (bumped, not put back).
    pub fn displaced(&self) -> Vec<usize> {
        self.shared.lock().sim.displaced()
    }

    /// The wand's session starts over now: waved over every camera, laid down on the floor,
    /// left there; `false` without a wand.
    pub fn restart_wand(&self) -> bool {
        let t = self.elapsed().as_secs_f64();
        self.shared.lock().sim.restart_wand(t)
    }

    /// The wand's phase now and the seconds left in it (infinite once it lies on the floor);
    /// `None` without a wand or before its session.
    pub fn wand_phase(&self) -> Option<(WandPhase, f64)> {
        let t = self.elapsed().as_secs_f64();
        self.shared.lock().sim.scene().wand_phase(t)
    }

    /// A grandmaster outage running now: the seconds until its link is up again.
    pub fn outage_left_s(&self) -> Option<f64> {
        let t = self.elapsed().as_secs_f64();
        self.shared.lock().sim.outage_left_s(t)
    }

    /// The truth of frame `k`, while it is kept (the last two seconds).
    pub fn truth_frame(&self, k: u64) -> Option<TruthFrame> {
        self.shared.lock().frame(k).map(|f| f.truth.clone())
    }

    /// The true calibration as it is now (bumps applied).
    pub fn rig(&self) -> Rig {
        self.shared.lock().sim.rig().rig()
    }

    /// The truth so far without its frames (rig, events, host clock).
    pub fn truth(&self) -> Truth {
        self.shared.lock().sim.truth(Vec::new())
    }

    /// Stops the boards and finishes the truth file (its events); the first error writing it.
    pub fn stop(mut self) -> io::Result<()> {
        self.finish()
    }

    fn finish(&mut self) -> io::Result<()> {
        self.boards.clear();
        let mut st = self.shared.lock();
        if let Some(e) = st.truth_error.take() {
            return Err(e);
        }
        match st.truth.take() {
            Some(w) => {
                let truth = st.sim.truth(Vec::new());
                w.finish(&truth).map(drop)
            }
            None => Ok(()),
        }
    }
}

impl Drop for LiveSim {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
