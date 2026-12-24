//! The simulated rig, as a deterministic library: a 3D scene seen by simulated cameras, the
//! blobs each board would detect in each frame, the datagrams it would send for them (and for
//! a host's polls), their way over the network, and the ground truth.
//!
//! - [`scene`]: free markers, the T wand's calibration session, occluders; functions of true
//!   time.
//! - [`rig`]: the cameras' true calibrations, their boards' MACs and accelerometers, bumps.
//! - [`optics`]: projection, visibility, spots and the analytic blob path; [`render`]: the
//!   rendered path through the board's detector.
//! - [`ptp`]: each board's clock error, lock and failover.
//! - [`truth`]: what really happened, never on the wire, and its sidecar file.
//! - [`live`]: the simulated boards on UDP in real time, each a [`crate::board::Board`]
//!   driven by the simulation.
//! - [`esrec`]: the event stream written as an espion-server recording.
//! - [`Simulation`]: frame after frame (`k`), everything above together, as [`Frame`]s or as
//!   an ordered stream of host-side [`Event`]s ([`Events`], [`run`]).
//!
//! Time: true time is the first grandmaster's network time. Frame `k` is triggered on each
//! board when its PTP clock reads `T(k) = ⌊k · 10⁹ / 120⌋` ns ([`frame_time_ns`]), so it is
//! exposed at true time `T(k) − e_b + L + exposure / 2` (mid-exposure; `e_b` its clock error,
//! `L` the sensor's trigger latency), while its `FrameSync::capture_ns` says the nominal
//! `T(k) + L + exposure / 2`. Every random draw is a hash of the seed and its indices, so a
//! run is a pure function of its [`Config`].

pub mod config;
pub mod esrec;
pub mod live;
mod noise;
pub mod optics;
pub mod ptp;
pub mod render;
pub mod rig;
pub mod scene;
pub mod truth;

use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
};

pub use config::{BlobPath, Config, ConfigError, Resolution};
use espion_proto::cam::{
    BLOB_BYTES, Blob, CAM_PORT, CameraSettings, Counters, DetectSettings, DetectState,
    DetectTiming, EncoderState, Encoding, FRAME_BLOBS_MAX, Format, FrameBlobs, FrameSync, ImuState,
    MAX_DATAGRAM, ModeInfo, PtpState, Readout, Reply, Response, State, StreamSettings, TestPattern,
    pack_blobs,
};
use espion_vision::{refine, track::DefaultTracker};
use nalgebra::{Isometry3, Point3};
use noise::{key, tag};
use optics::{Analytic, NONE, Optics, Source, Spot};
use ptp::PtpModel;
use render::Renderer;
use rig::SimRig;
use scene::{MarkerId, Occluder, Scene};
use truth::{
    BumpEvent, Delivery, HostClock, Seen, TrueBoardFrame, TrueCamera, TrueMarker, Truth, TruthFrame,
};

use crate::board::camera;

/// Frames per second of the rig's timeline.
pub const FRAME_HZ: u32 = 120;

/// The step over which the markers' motion is taken to place them at each board's own
/// exposure time, s.
const STEP_S: f64 = 1e-3;

/// `T(k)`: the network time frame `k` is triggered at, ns (frame epoch 0).
pub const fn frame_time_ns(k: u64) -> u64 {
    k * 25_000_000 / 3
}

/// The address simulated board `i` speaks from: `[::1]:5009 + i`, as the live simulation's.
pub fn board_addr(i: usize) -> SocketAddr {
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), CAM_PORT + i as u16)
}

/// What a datagram carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A `FrameBlobs`.
    Blobs,
    /// A `CamResponse` with the board's `State`, answering poll `seq`.
    State { seq: u32 },
}

/// A datagram a board sends.
#[derive(Debug, Clone, PartialEq)]
pub struct Datagram {
    pub board: usize,
    pub kind: Kind,
    /// True time it left the board, ns.
    pub send_ns: f64,
    pub delivery: Delivery,
    pub bytes: Vec<u8>,
}

/// Frame `k`: its truth, every datagram the boards sent from its trigger to the next one's
/// (its `FrameBlobs` and the states the host's polls asked for meanwhile), and the light each
/// board's camera saw (markers and ambient spots, in its window), for drawing its picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub truth: TruthFrame,
    pub datagrams: Vec<Datagram>,
    /// In board order.
    pub spots: Vec<Vec<Spot>>,
}

/// A datagram as the host receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Arrival on the host's clock, ns ([`HostClock`]).
    pub arrival_ns: u64,
    pub source: SocketAddr,
    pub bytes: Vec<u8>,
}

/// An ambient IR spot of a camera.
#[derive(Debug, Clone, Copy)]
struct Ambient {
    spot: Spot,
    flickers: bool,
}

/// One board's own state.
struct BoardSim {
    /// Its frame counter at `k = 0`.
    frame0: u32,
    generation: u32,
    /// Its uptime at true time 0, s.
    boot_s: f64,
    /// Its base one-way latency to the host, ns.
    latency_ns: f64,
    /// True time of its next poll answer, s, and that poll's number.
    next_poll_s: f64,
    polls: u64,
    tracker: DefaultTracker,
    renderer: Option<Renderer>,
    ambient: Vec<Ambient>,
    /// Its lens model's monotonic range ([`espion_calib::Distortion::max_r2`]).
    max_r2: f64,
    datagrams_sent: u32,
    frames_detected: u32,
    blobs_filtered: u32,
    blobs_dropped: u32,
    threshold: u8,
    /// Detect times since the last state: sum, count, max, µs.
    detect_us: (u64, u32, u32),
}

/// The simulation, frame after frame.
pub struct Simulation {
    cfg: Config,
    rig: SimRig,
    rig0: Vec<TrueCamera>,
    /// Each camera's pose at the start, where [`Simulation::reset_bumps`] puts it back.
    home: Vec<Isometry3<f64>>,
    scene: Scene,
    optics: Optics,
    ptp: PtpModel,
    camera: CameraSettings,
    mode: ModeInfo,
    /// The window's readout, ns.
    readout_ns: f64,
    boards: Vec<BoardSim>,
    host: HostClock,
    k: u64,
    frames: u64,
    /// Bumps to come: (at, board, rotation °, translation mm), in time order.
    bumps: Vec<(f64, usize, f64, f64)>,
    bump_log: Vec<BumpEvent>,
    /// The largest clock error of the last frame, ns.
    max_error_ns: f64,
    analytic: Analytic,
    markers: Vec<(MarkerId, Point3<f64>)>,
    /// The markers [`STEP_S`] later.
    ahead: Vec<(MarkerId, Point3<f64>)>,
    occluders: Vec<Occluder>,
    spots: Vec<Spot>,
    blobs: Vec<Blob>,
    group: Vec<u32>,
    track: Vec<refine::Spot>,
    ids: Vec<u32>,
    buf: Box<[u8; MAX_DATAGRAM]>,
}

/// The camera settings of the simulated boards: RAW8 at 120 Hz in the window of `r`, the
/// exposure fixed (no automatic exposure: the simulation's brightness is the scene's).
fn camera_settings(
    r: Resolution,
    exposure_us: u32,
) -> Result<(CameraSettings, ov9281::Mode), ConfigError> {
    let (width, height) = r.size();
    let c = CameraSettings {
        format: Format::Raw8,
        width,
        height,
        readout: match r {
            Resolution::Binned => Readout::Binned,
            Resolution::Full => Readout::Crop,
        },
        origin: None,
        rate_mhz: FRAME_HZ * 1000,
        tolerance_mhz: 500,
        exposure_lines: 1,
        gain_sixteenths: 16,
        test_pattern: TestPattern::Off,
        auto_exposure: false,
    };
    let mode =
        camera::build_mode(&c, true).map_err(|e| ConfigError(format!("sensor mode: {e}")))?;
    let lines = (f64::from(exposure_us) * 1000.0 / f64::from(mode.line_ns())).round() as u16;
    let c = CameraSettings {
        exposure_lines: lines.clamp(1, mode.max_exposure_lines()),
        ..camera::applied(&c, &mode)
    };
    Ok((c, mode))
}

impl Simulation {
    /// The simulation of `cfg` at its first frame.
    pub fn new(cfg: Config) -> Result<Self, ConfigError> {
        cfg.check()?;
        let seed = cfg.seed;
        let rig = SimRig::new(&cfg.rig, seed);
        // The wand is waved over the true images, as the live coverage shows them.
        let full: Vec<espion_calib::Camera> = rig
            .cameras
            .iter()
            .map(|c| espion_calib::Camera {
                intrinsics: c.full,
                ..c.camera
            })
            .collect();
        let scene = Scene::new(&cfg.scene, &full, seed);
        let res = cfg.rig.resolution;
        let optics = Optics::new(&cfg.optics, res);
        let identities: Vec<[u8; 8]> = rig.cameras.iter().map(|c| c.clock_identity).collect();
        let ptp = PtpModel::new(&cfg.ptp, &identities, seed);
        let (camera, m) = camera_settings(res, cfg.optics.exposure_us)?;
        let mode = camera::mode_info(&m);
        let readout_ns = f64::from(mode.line_ns) * f64::from(camera.height);
        let (w, h) = res.size();
        let f = cfg.faults;
        let boards = (0..rig.cameras.len())
            .map(|b| {
                let r = |j: u64| noise::unit(key(seed, &[tag::BOARD, b as u64, j]));
                let ambient = (0..f.ambient_static + f.ambient_flicker)
                    .map(|j| {
                        let a =
                            |i: u64| noise::unit(key(seed, &[tag::AMBIENT, b as u64, j as u64, i]));
                        let sigma = (0.8 + 1.2 * a(2)) * 0.5 / res.scale();
                        let amplitude = 40.0 + 140.0 * a(3);
                        Ambient {
                            spot: Spot {
                                source: Source::Ambient(j as u16),
                                x: 8.0 + (f64::from(w) - 16.0) * a(0),
                                y: 8.0 + (f64::from(h) - 16.0) * a(1),
                                sigma,
                                flux: amplitude * std::f64::consts::TAU * sigma * sigma,
                            },
                            flickers: j >= f.ambient_static,
                        }
                    })
                    .collect();
                let [lo, hi] = cfg.network.latency_us;
                BoardSim {
                    frame0: 1000 + (r(0) * 50_000.0) as u32,
                    generation: 1 + (r(1) * 4.0) as u32,
                    boot_s: 30.0 + 600.0 * r(2),
                    latency_ns: (lo + (hi - lo) * r(3)) * 1000.0,
                    next_poll_s: cfg.network.poll_ms / 1000.0 * r(4),
                    polls: 0,
                    tracker: DefaultTracker::default(),
                    renderer: (cfg.blobs == BlobPath::Rendered).then(|| {
                        Renderer::new(
                            camera,
                            cfg.optics.background,
                            cfg.optics.background_sigma,
                            optics.threshold,
                            key(seed, &[tag::PIXELS, b as u64]),
                        )
                    }),
                    ambient,
                    max_r2: rig.cameras[b].camera.intrinsics.distortion.max_r2(),
                    datagrams_sent: 0,
                    frames_detected: 0,
                    blobs_filtered: 0,
                    blobs_dropped: 0,
                    threshold: optics.threshold,
                    detect_us: (0, 0, 0),
                }
            })
            .collect();
        let mut bumps: Vec<(f64, usize, f64, f64)> = cfg
            .rig
            .bumps
            .iter()
            .map(|b| (b.at_s, b.camera, b.rotation_deg, b.translation_mm))
            .collect();
        bumps.sort_by(|a, b| a.0.total_cmp(&b.0));
        let hk = key(seed, &[tag::HOST]);
        let host = HostClock {
            // Somewhere in the host's first hour of uptime.
            epoch_ns: 1_000_000_000 + hk % 3_600_000_000_000,
            ppm: cfg.network.host_ppm,
        };
        Ok(Self {
            frames: cfg.frames(),
            rig0: rig.cameras.iter().map(TrueCamera::of).collect(),
            home: rig.cameras.iter().map(|c| c.camera.pose).collect(),
            cfg,
            rig,
            scene,
            optics,
            ptp,
            camera,
            mode,
            readout_ns,
            boards,
            host,
            k: 0,
            bumps,
            bump_log: Vec::new(),
            max_error_ns: 0.0,
            analytic: Analytic::default(),
            markers: Vec::new(),
            ahead: Vec::new(),
            occluders: Vec::new(),
            spots: Vec::new(),
            blobs: Vec::new(),
            group: Vec::new(),
            track: Vec::new(),
            ids: Vec::new(),
            buf: Box::new([0; MAX_DATAGRAM]),
        })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// The rig as it is now.
    pub fn rig(&self) -> &SimRig {
        &self.rig
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    pub fn ptp(&self) -> &PtpModel {
        &self.ptp
    }

    pub fn host_clock(&self) -> HostClock {
        self.host
    }

    /// The camera settings every board runs.
    pub fn camera(&self) -> CameraSettings {
        self.camera
    }

    /// The next frame's `k`.
    pub fn next_k(&self) -> u64 {
        self.k
    }

    /// Frames in the run.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Sets the frames in the run (the live simulation runs until it is stopped:
    /// `u64::MAX`).
    pub fn set_frames(&mut self, frames: u64) {
        self.frames = frames;
    }

    /// Board `b`'s `State::ptp` at true time `t_s`, `uptime_s` after its boot (the PTP
    /// domain as of the last frame stepped).
    pub fn ptp_state(&mut self, b: usize, t_s: f64, uptime_s: f64) -> PtpState {
        self.ptp.state(b, t_s, uptime_s)
    }

    /// Knocks camera `board` at the next frame, by the configuration's default amounts (1°,
    /// 5 mm).
    pub fn bump(&mut self, board: usize) {
        let at = frame_time_ns(self.k) as f64 * 1e-9;
        let i = self.bumps.partition_point(|b| b.0 <= at);
        self.bumps.insert(i, (at, board, 1.0, 5.0));
    }

    /// A grandmaster failover at the next frame, its link down for `outage_s`.
    pub fn failover(&mut self, outage_s: f64) {
        self.ptp
            .schedule_failover(frame_time_ns(self.k) as f64 * 1e-9, outage_s);
    }

    /// Puts every displaced camera back to its pose at the start, from the next frame: the
    /// bumps asked for that frame are dropped, the configuration's later ones stay. A knock
    /// back, as the truth's bump events record it; the bump counters stay as they are.
    pub fn reset_bumps(&mut self) {
        let at = frame_time_ns(self.k) as f64 * 1e-9;
        self.bumps.retain(|b| b.0 > at);
        for (b, home) in self.home.iter().enumerate() {
            let pose = &mut self.rig.cameras[b].camera.pose;
            if pose != home {
                *pose = *home;
                self.bump_log.push(BumpEvent {
                    at_s: at,
                    board: b,
                    pose: (*home).into(),
                });
            }
        }
    }

    /// The boards whose camera is off its pose at the start (bumped, not put back).
    pub fn displaced(&self) -> Vec<usize> {
        self.home
            .iter()
            .zip(&self.rig.cameras)
            .enumerate()
            .filter(|(_, (home, c))| c.camera.pose != **home)
            .map(|(b, _)| b)
            .collect()
    }

    /// The wand's session starts over at true time `at_s` (waved, laid down, left on the
    /// floor), as frames are stepped from now on; `false` without a wand.
    pub fn restart_wand(&mut self, at_s: f64) -> bool {
        self.scene.restart_wand(at_s)
    }

    /// A grandmaster outage running at true time `t_s` (as of the last frame stepped): the
    /// seconds until its link is up again.
    pub fn outage_left_s(&self, t_s: f64) -> Option<f64> {
        self.ptp.outage_left_s(t_s)
    }

    /// The truth of the run so far, with `frames`.
    pub fn truth(&self, frames: Vec<TruthFrame>) -> Truth {
        Truth {
            config: self.cfg.clone(),
            rig: self.rig0.clone(),
            bumps: self.bump_log.clone(),
            wand_floor: self.scene.wand_floor().map(Into::into),
            ptp: self.ptp.events.clone(),
            host: self.host,
            frames,
        }
    }

    /// Where datagram `n` of `kind_tag` from board `b`, sent at true `send_ns`, goes.
    fn deliver(&self, b: usize, kind_tag: u64, n: u64, send_ns: f64) -> Delivery {
        if !self.ptp.link_up(b) {
            return Delivery::LinkDown;
        }
        let (seed, f) = (self.cfg.seed, &self.cfg.faults);
        if noise::chance(key(seed, &[tag::LOSS, b as u64, kind_tag, n]), f.loss) {
            return Delivery::Lost;
        }
        let u = noise::unit(key(seed, &[tag::LATENCY, b as u64, kind_tag, n]));
        let mut delay =
            self.boards[b].latency_ns - self.cfg.network.jitter_us * 1000.0 * (1.0 - u).ln();
        let lh = key(seed, &[tag::LATE, b as u64, kind_tag, n]);
        let late = noise::chance(lh, f.late);
        if late {
            let [lo, hi] = f.late_ms;
            delay += noise::uniform(noise::mix(lh), lo, hi) * 1e6;
        }
        Delivery::Arrived {
            arrival_ns: self.host.host_ns(send_ns + delay),
            late,
        }
    }

    /// Board `b`'s µs clock (its uptime) at true time `t_ns`.
    fn board_us(&self, b: usize, t_ns: f64) -> u64 {
        let rate = 1.0 + self.ptp.crystal_ppb(b) * 1e-9;
        ((self.boards[b].boot_s * 1e9 + t_ns) * rate / 1000.0).max(0.0) as u64
    }

    /// The next frame, or `None` after the run's last.
    pub fn step(&mut self) -> Option<Frame> {
        if self.k >= self.frames {
            return None;
        }
        let k = self.k;
        self.k += 1;
        let t_ns = frame_time_ns(k) as f64;
        let t = t_ns * 1e-9;
        let next_t = frame_time_ns(k + 1) as f64 * 1e-9;
        self.ptp.advance(t);
        while let Some(&(at, b, rot, mm)) = self.bumps.first() {
            if at > t {
                break;
            }
            self.bumps.remove(0);
            let h = key(self.cfg.seed, &[tag::BUMP, self.bump_log.len() as u64]);
            self.rig.bump(b, rot, mm, h);
            self.bump_log.push(BumpEvent {
                at_s: at,
                board: b,
                pose: self.rig.cameras[b].camera.pose.into(),
            });
        }
        let o = &self.cfg.optics;
        let exposure_ns = f64::from(o.exposure_us) * 1000.0;
        let capture_ns = frame_time_ns(k)
            + u64::from(o.trigger_latency_us) * 1000
            + u64::from(o.exposure_us) * 500;
        let dark = self.cfg.faults.dark_every > 0
            && k % self.cfg.faults.dark_every == self.cfg.faults.dark_every - 1;
        let capture_s = capture_ns as f64 * 1e-9;
        self.scene.markers(capture_s, &mut self.markers);
        self.scene.markers(capture_s + STEP_S, &mut self.ahead);
        let truth_markers = self
            .markers
            .iter()
            .map(|(id, p)| TrueMarker {
                id: *id,
                position: [p.x, p.y, p.z],
            })
            .collect();
        let mut truth = TruthFrame {
            k,
            capture_ns,
            wand: self.scene.wand_pose(capture_s).map(|w| w.0),
            markers: truth_markers,
            boards: Vec::with_capacity(self.boards.len()),
        };
        let mut datagrams = Vec::with_capacity(self.boards.len() + 1);
        let mut spots = Vec::with_capacity(self.boards.len());
        self.max_error_ns = 0.0;
        for b in 0..self.boards.len() {
            let (board, dg) = self.board_frame(b, k, t, capture_ns, exposure_ns, dark);
            truth.boards.push(board);
            datagrams.push(dg);
            spots.push(self.spots.clone());
        }
        // The host's polls answered meanwhile.
        let poll_s = self.cfg.network.poll_ms / 1000.0;
        for b in 0..self.boards.len() {
            while self.boards[b].next_poll_s < next_t {
                let at = self.boards[b].next_poll_s;
                let n = self.boards[b].polls;
                self.boards[b].polls += 1;
                self.boards[b].next_poll_s += poll_s;
                datagrams.push(self.state_answer(b, k, n, at));
            }
        }
        Some(Frame {
            truth,
            datagrams,
            spots,
        })
    }

    /// Board `b`'s frame `k`: what it saw, its blobs and their datagram.
    fn board_frame(
        &mut self,
        b: usize,
        k: u64,
        t: f64,
        capture_ns: u64,
        exposure_ns: f64,
        dark: bool,
    ) -> (TrueBoardFrame, Datagram) {
        let seed = self.cfg.seed;
        let e = self.ptp.trigger_error(b, k, t);
        self.max_error_ns = self.max_error_ns.max(e.abs());
        let locked = self.ptp.locked(b);
        let mid_ns = capture_ns as f64 - e;
        let mid_s = mid_ns * 1e-9;
        // What the camera sees.
        self.spots.clear();
        if !dark {
            // Each board's exposure is within microseconds of the nominal one: the markers
            // there, from their motion over the next millisecond (sub-nanometre exact), cost
            // one scene evaluation per frame instead of one per board.
            let ahead = (mid_s - capture_ns as f64 * 1e-9) / STEP_S;
            self.scene.occluders(mid_s, &mut self.occluders);
            let cam = &self.rig.cameras[b].camera;
            let max_r2 = self.boards[b].max_r2;
            for ((id, p), (_, q)) in self.markers.iter().zip(&self.ahead) {
                let p = p + (q - p) * ahead;
                if let Some(s) = self.optics.marker(
                    cam,
                    max_r2,
                    Source::Marker(*id),
                    &p,
                    self.scene.radius(*id),
                    &self.occluders,
                ) {
                    self.spots.push(s);
                }
            }
        }
        let mut ambient = 0u16;
        let flicker_on = self.cfg.faults.flicker_on;
        for (j, a) in self.boards[b].ambient.iter().enumerate() {
            let lit = !a.flickers
                || noise::chance(
                    key(seed, &[tag::FLICKER, b as u64, j as u64, k]),
                    flicker_on,
                );
            if lit {
                self.spots.push(a.spot);
                ambient += 1;
            }
        }
        // Its blobs.
        let settings = DetectSettings::DEFAULT;
        let size = (self.camera.width, self.camera.height);
        let board = &mut self.boards[b];
        let threshold = board.threshold;
        let detected = if let Some(r) = board.renderer.as_mut() {
            r.render(b, k, &self.spots);
            let d = r.detect(&settings, &mut self.blobs);
            board.threshold = r.threshold();
            // Each spot's blob: the nearest whose light it is in, within two of the spot's
            // widths or two of the blob's (a blob of merged spots is wider than each).
            self.group.clear();
            for s in &self.spots {
                let near = self
                    .blobs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, bl)| {
                        let d2 = (f64::from(bl.x_px()) - s.x).powi(2)
                            + (f64::from(bl.y_px()) - s.y).powi(2);
                        let reach = (2.0 * s.sigma).max(2.0 * f64::from(bl.width_px())).max(1.5);
                        (d2 <= reach * reach).then_some((d2, i))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                self.group.push(near.map_or(NONE, |(_, i)| i as u32));
            }
            d
        } else {
            self.analytic.detect(
                &self.spots,
                &self.optics,
                size,
                &settings,
                self.cfg.faults.merge,
                self.cfg.optics.centre_noise_px,
                key(seed, &[tag::CENTRE_NOISE, b as u64, k]),
                &mut self.blobs,
                &mut self.group,
            )
        };
        // Their identities, as the board gives them.
        let end_ns = mid_ns + exposure_ns / 2.0 + self.readout_ns;
        let timestamp_us = self.board_us(b, end_ns);
        let board = &mut self.boards[b];
        self.track.clear();
        self.track.extend(
            self.blobs
                .iter()
                .take(FRAME_BLOBS_MAX)
                .map(|bl| refine::Spot {
                    x: bl.x,
                    y: bl.y,
                    width: bl.width,
                    flux: bl.flux,
                }),
        );
        self.ids.clear();
        self.ids.resize(self.track.len(), 0);
        board
            .tracker
            .update(timestamp_us, size.0, size.1, &self.track, &mut self.ids);
        let ids = self.ids.iter().copied().chain(std::iter::repeat(0));
        let tracked = self
            .blobs
            .iter()
            .zip(ids)
            .map(|(bl, id)| Blob { id, ..*bl });
        let mut bytes = [0u8; FRAME_BLOBS_MAX * BLOB_BYTES];
        let (n, all) = pack_blobs(tracked, &mut bytes);
        let sent = n / BLOB_BYTES;
        board.frames_detected = board.frames_detected.wrapping_add(1);
        board.blobs_filtered = board.blobs_filtered.wrapping_add(detected.filtered as u32);
        board.blobs_dropped = board
            .blobs_dropped
            .wrapping_add((self.blobs.len() - sent) as u32);
        // Plausible board timings for the window and the blobs.
        let pixels = f64::from(size.0) * f64::from(size.1);
        let jitter = noise::unit(key(seed, &[tag::DETECT_TIME, b as u64, k]));
        let detect_us = (1.4e-3 * pixels + 4.0 * detected.found as f64 + 40.0 * jitter) as u32;
        let measure_us = 25 + 3 * sent as u32;
        let strips_end_us = 30 + (20.0 * jitter) as u32;
        let published_us = strips_end_us + measure_us + 15;
        let queued_us = published_us + 4;
        board.detect_us.0 += u64::from(detect_us);
        board.detect_us.1 += 1;
        board.detect_us.2 = board.detect_us.2.max(detect_us);
        let strip_lines = 16u16;
        let strips = size.1.div_ceil(strip_lines);
        let strip_us = (self.readout_ns / 1000.0 / f64::from(strips)) as u16;
        let mut flags = FrameBlobs::AUTO_THRESHOLD;
        if dark {
            flags |= FrameBlobs::DARK;
        }
        if !all {
            flags |= FrameBlobs::OVERFLOW;
        }
        let blobs = FrameBlobs {
            frame: board.frame0.wrapping_add(k as u32),
            generation: board.generation,
            timestamp_us,
            format: self.camera.format,
            width: size.0,
            height: size.1,
            threshold: u16::from(threshold),
            detect_us,
            timing: DetectTiming {
                strips_lead_us: (self.readout_ns / 1000.0) as u32,
                strips_end_us,
                published_us,
                queued_us,
                measure_us: measure_us as u16,
                strips,
                strip_lines,
                late_strips: 0,
                start_max_us: 12,
                detect_max_us: strip_us / 2,
                copy_wait_max_us: 3,
                hold_max_us: strip_us + 20,
                hold_budget_us: strip_us.saturating_mul(4),
            },
            flags,
            sync: Some(FrameSync {
                k,
                capture_ns,
                locked,
            }),
            blobs: &bytes[..n],
        };
        let datagram = blobs
            .encode(&mut self.buf[..])
            .expect("a FrameBlobs of at most FRAME_BLOBS_MAX blobs fits a datagram")
            .to_vec();
        board.datagrams_sent = board.datagrams_sent.wrapping_add(1);
        let send_ns = end_ns + f64::from(queued_us) * 1000.0;
        let delivery = self.deliver(b, 0, k, send_ns);
        let seen = self
            .spots
            .iter()
            .zip(&self.group)
            .filter_map(|(s, &g)| match s.source {
                Source::Marker(m) => Some(Seen {
                    marker: m,
                    pixel: [s.x, s.y],
                    blob: (g != NONE && (g as usize) < sent).then_some(g as u16),
                    merged: g != NONE && self.group.iter().filter(|&&o| o == g).count() > 1,
                }),
                Source::Ambient(_) => None,
            })
            .collect();
        (
            TrueBoardFrame {
                exposure_ns: mid_ns,
                clock_error_ns: e,
                locked,
                dark,
                seen,
                ambient,
                blobs: sent as u16,
                delivery,
            },
            Datagram {
                board: b,
                kind: Kind::Blobs,
                send_ns,
                delivery,
                bytes: datagram,
            },
        )
    }

    /// Board `b`'s answer to poll `n`, at true time `at` (s), during frame `k`.
    fn state_answer(&mut self, b: usize, k: u64, n: u64, at: f64) -> Datagram {
        let at_ns = at * 1e9;
        let uptime_us = self.board_us(b, at_ns);
        let ptp = self.ptp.state(b, at, uptime_us as f64 * 1e-6);
        let c = &self.rig.cameras[b];
        let imu = ImuState {
            gravity_ug: self.rig.gravity_ug(b, n),
            bumps: c.bumps,
        };
        let mac = c.camera.mac.0;
        let board = &mut self.boards[b];
        let (sum, count, max) = std::mem::take(&mut board.detect_us);
        let state = State {
            camera: self.camera,
            stream: StreamSettings {
                enabled: false,
                encoding: Encoding::Raw8,
                max_fps: 0,
                jpeg_quality: 90,
                auto_quality: false,
                max_kbps: 0,
            },
            mode: self.mode,
            generation: board.generation,
            counters: Counters {
                frames_captured: board.frame0.wrapping_add(k as u32),
                frames_sent: 0,
                frames_skipped: 0,
                capture_errors: 0,
                datagrams_sent: board.datagrams_sent,
            },
            encoder: EncoderState {
                quality: 90,
                ..EncoderState::default()
            },
            uptime_us,
            timing: None,
            detect: DetectState {
                settings: DetectSettings::DEFAULT,
                threshold: u16::from(board.threshold),
                background_median: board
                    .renderer
                    .as_ref()
                    .map_or(self.cfg.optics.background, Renderer::median),
                background_sigma: self.cfg.optics.background_sigma.round() as u8,
                detect_us_mean: sum.checked_div(u64::from(count)).unwrap_or(0) as u32,
                detect_us_max: max,
                frames_detected: board.frames_detected,
                frames_skipped: 0,
                frames_cut: 0,
                blobs_dropped: board.blobs_dropped,
                blobs_filtered: board.blobs_filtered,
                fault: false,
                available: true,
            },
            ptp: Some(ptp),
            mac,
            imu: Some(imu),
            chip_temp_mc: Some(crate::board::CHIP_TEMP_MC),
            leds: None,
        };
        let seq = (n + 1) as u32;
        let bytes = Response {
            seq,
            reply: Reply::State(state),
        }
        .encode(&mut self.buf[..])
        .expect("a state fits a datagram")
        .to_vec();
        board.datagrams_sent = board.datagrams_sent.wrapping_add(1);
        Datagram {
            board: b,
            kind: Kind::State { seq },
            send_ns: at_ns,
            delivery: self.deliver(b, 1, n, at_ns),
            bytes,
        }
    }

    /// No datagram of a frame after the last one stepped can arrive before this host time.
    fn horizon_ns(&self) -> u64 {
        let t = frame_time_ns(self.k) as f64 - self.max_error_ns - 10_000.0;
        self.host.host_ns(t.max(0.0))
    }

    /// The run as the host receives it.
    pub fn into_events(self) -> Events {
        Events {
            sim: self,
            heap: BinaryHeap::new(),
            truth: Vec::new(),
            seq: 0,
        }
    }
}

/// A datagram on its way, ordered by arrival (then by when it was made, for ties).
struct Pending {
    arrival_ns: u64,
    seq: u64,
    source: SocketAddr,
    bytes: Vec<u8>,
}

impl PartialEq for Pending {
    fn eq(&self, o: &Self) -> bool {
        (self.arrival_ns, self.seq) == (o.arrival_ns, o.seq)
    }
}

impl Eq for Pending {}

impl PartialOrd for Pending {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Pending {
    fn cmp(&self, o: &Self) -> Ordering {
        // Earliest first out of the max-heap.
        (o.arrival_ns, o.seq).cmp(&(self.arrival_ns, self.seq))
    }
}

/// The run as an ordered stream of the datagrams the host receives, with each frame's truth
/// kept as the frames are made.
pub struct Events {
    sim: Simulation,
    heap: BinaryHeap<Pending>,
    truth: Vec<TruthFrame>,
    seq: u64,
}

impl Events {
    pub fn sim(&self) -> &Simulation {
        &self.sim
    }

    /// For the on-demand events ([`Simulation::bump`], [`Simulation::failover`]).
    pub fn sim_mut(&mut self) -> &mut Simulation {
        &mut self.sim
    }

    /// The truth of the frames made so far.
    pub fn truth_frames(&self) -> &[TruthFrame] {
        &self.truth
    }

    /// Takes the truth of the frames made so far.
    pub fn take_truth(&mut self) -> Vec<TruthFrame> {
        std::mem::take(&mut self.truth)
    }

    /// The whole truth, with the frames not taken.
    pub fn into_truth(self) -> Truth {
        self.sim.truth(self.truth)
    }
}

impl Iterator for Events {
    type Item = Event;

    fn next(&mut self) -> Option<Event> {
        loop {
            let done = self.sim.k >= self.sim.frames;
            if let Some(p) = self.heap.peek()
                && (done || p.arrival_ns < self.sim.horizon_ns())
            {
                let p = self.heap.pop()?;
                return Some(Event {
                    arrival_ns: p.arrival_ns,
                    source: p.source,
                    bytes: p.bytes,
                });
            }
            let frame = self.sim.step()?;
            for d in frame.datagrams {
                if let Delivery::Arrived { arrival_ns, .. } = d.delivery {
                    self.seq += 1;
                    self.heap.push(Pending {
                        arrival_ns,
                        seq: self.seq,
                        source: board_addr(d.board),
                        bytes: d.bytes,
                    });
                }
            }
            self.truth.push(frame.truth);
        }
    }
}

/// A whole run: what the host receives, and the truth.
pub struct Recording {
    pub events: Vec<Event>,
    pub truth: Truth,
}

/// Runs `cfg` to its end.
pub fn run(cfg: Config) -> Result<Recording, ConfigError> {
    let mut events = Simulation::new(cfg)?.into_events();
    let list = events.by_ref().collect();
    Ok(Recording {
        events: list,
        truth: events.into_truth(),
    })
}
