//! The pipeline's thread: a live session with the boards, or a recording replayed at the
//! viewer's pace. What the window shows ([`View`]) is updated in place under a mutex after
//! each step; the window copies it once per paint.

use std::{
    collections::VecDeque,
    fs::File,
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{Receiver, RecvTimeoutError, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use eframe::egui;
use espion_calib::{Camera, Rig};
use espion_server::{
    pipeline::{BoardHealth, Health, Pipeline, TrackedFrame},
    record::{Reader, Writer},
    session::{LinkStatus, Session},
};
use espion_sim::sim::{live::LiveSim, truth::Truth};
use nalgebra::Point3;

use crate::{
    calib::{CalibCommand, CalibView, Calibration},
    stepper::Stepper,
    truth::{self, SimCommand, TruthTrack, TruthView},
};

/// How long a marker's trail is, ns of frame time.
pub const TRAIL_NS: u64 = 1_000_000_000;
/// Frames whose closing latency is kept for the distribution.
const LATENCIES: usize = 2400;
/// Longest wait of the replay's thread between two looks at the clock and the commands.
const REPLAY_TICK: Duration = Duration::from_millis(10);
/// Wait of a paused or finished replay for a command.
const IDLE_TICK: Duration = Duration::from_millis(100);

/// Where the frames come from.
pub enum Source {
    /// The boards at these addresses, every datagram recorded into the writer if given.
    Live {
        boards: Vec<SocketAddr>,
        record: Option<Writer<File>>,
    },
    /// The embedded simulation's boards, with its truth.
    Sim {
        sim: LiveSim,
        record: Option<Writer<File>>,
    },
    /// A recording, played in real time from its start unless `paused`, with its truth if
    /// given.
    Replay {
        reader: Reader<File>,
        paused: bool,
        truth: Option<Box<Truth>>,
    },
}

/// What the window asks of the pipeline's thread.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// A replay: plays in real time from where it is.
    Play,
    Pause,
    /// Pauses and shows the next frame.
    Step,
    Calib(CalibCommand),
    Sim(SimCommand),
}

/// One point of a marker's trail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrailPoint {
    pub id: u32,
    pub t_ns: u64,
    pub pos: Point3<f64>,
}

/// Which source runs, and where it is.
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Live {
        boards: usize,
        recording: Option<PathBuf>,
        /// The boards are the embedded simulation's.
        simulated: bool,
    },
    Replay {
        file: PathBuf,
        /// Arrival time of the last record fed, ns since the recording's start.
        at_ns: u64,
        paused: bool,
        finished: bool,
    },
}

/// What the window shows: the pipeline's state after its last step.
#[derive(Debug, Clone)]
pub struct View {
    pub mode: Mode,
    /// The thread stopped on this error.
    pub error: Option<String>,
    pub rig: Rig,
    /// The boards, in the pipeline's numbering.
    pub boards: Vec<BoardHealth>,
    /// Each board's calibrated camera, in the same numbering.
    pub cameras: Vec<Option<Camera>>,
    pub health: Health,
    /// The newest frame tracked.
    pub frame: Option<TrackedFrame>,
    /// Frames tracked since the start.
    pub frames: u64,
    /// The confirmed markers' positions over the last [`TRAIL_NS`], oldest first.
    pub trails: VecDeque<TrailPoint>,
    /// Capture-to-close latency of the last frames (`TrackedFrame::latency_ns`), ns.
    pub latency_ns: VecDeque<i64>,
    /// The calibration: the wand session, its solution, the upkeep.
    pub calib: CalibView,
    /// The ground truth, in a simulated session.
    pub truth: Option<TruthView>,
    /// A live session's link to each board.
    pub links: Vec<(SocketAddr, LinkStatus)>,
    /// The last simulation command's outcome.
    pub sim_note: Option<String>,
}

impl View {
    pub fn new(mode: Mode, rig: Rig) -> Self {
        Self {
            mode,
            error: None,
            rig,
            boards: Vec::new(),
            cameras: Vec::new(),
            health: Health::default(),
            frame: None,
            frames: 0,
            trails: VecDeque::new(),
            latency_ns: VecDeque::new(),
            calib: CalibView::default(),
            truth: None,
            links: Vec::new(),
            sim_note: None,
        }
    }

    /// The frames that closed, and the pipeline's state after them.
    fn update(&mut self, pipeline: &Pipeline, frames: impl IntoIterator<Item = TrackedFrame>) {
        for f in frames {
            self.frames += 1;
            if let Some(l) = f.latency_ns {
                if self.latency_ns.len() == LATENCIES {
                    self.latency_ns.pop_front();
                }
                self.latency_ns.push_back(l);
            }
            self.trails.extend(f.markers.iter().map(|m| TrailPoint {
                id: m.id,
                t_ns: f.t_ns,
                pos: m.pos,
            }));
            let oldest = f.t_ns.saturating_sub(TRAIL_NS);
            while self.trails.front().is_some_and(|p| p.t_ns < oldest) {
                self.trails.pop_front();
            }
            self.frame = Some(f);
        }
        if *pipeline.rig() != self.rig {
            self.rig = pipeline.rig().clone();
        }
        self.boards.clear();
        self.boards.extend_from_slice(pipeline.boards());
        self.cameras.clear();
        self.cameras
            .extend((0..pipeline.boards().len()).map(|i| pipeline.camera(i).cloned()));
        self.health = pipeline.health();
    }
}

/// The view shared with the window.
pub type Shared = Arc<Mutex<View>>;

pub fn lock(shared: &Shared) -> MutexGuard<'_, View> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// What runs beside the pipeline: the calibration, the truth and the simulation's controls.
struct Core {
    shared: Shared,
    ctx: egui::Context,
    calibration: Calibration,
    truth: Option<TruthTrack>,
}

impl Core {
    /// A calibration or simulation command (a replay's own are the caller's).
    fn command(&mut self, c: Command, p: &mut Pipeline) {
        match c {
            Command::Calib(c) => {
                if self.calibration.command(c, p) {
                    // Another world frame: the scores and the trails start over.
                    if let Some(t) = &mut self.truth {
                        t.reset_score();
                    }
                    lock(&self.shared).trails.clear();
                }
            }
            Command::Sim(c) => {
                let note = self.truth.as_mut().and_then(|t| t.command(c));
                lock(&self.shared).sim_note = note;
            }
            Command::Play | Command::Pause | Command::Step => {}
        }
    }

    /// The frames that closed through the calibration and the truth, then into the view with
    /// the pipeline's state after them; `mode` updates the view's mode.
    fn publish(
        &mut self,
        p: &Pipeline,
        frames: &mut Vec<TrackedFrame>,
        links: Option<&mut dyn Iterator<Item = (SocketAddr, LinkStatus)>>,
        mode: impl FnOnce(&mut Mode),
    ) {
        self.calibration.poll();
        for f in frames.iter() {
            self.calibration.frame(p, f);
            if let Some(t) = &mut self.truth {
                t.frame(p, f);
            }
        }
        let mut view = lock(&self.shared);
        view.update(p, frames.drain(..));
        self.calibration.view(&mut view.calib);
        match (&self.truth, &mut view.truth) {
            (Some(t), Some(v)) => v.clone_from(t.view()),
            (Some(t), v) => *v = Some(t.view().clone()),
            (None, _) => {}
        }
        if let Some(links) = links {
            view.links.clear();
            view.links.extend(links);
        }
        mode(&mut view.mode);
        drop(view);
        self.ctx.request_repaint();
    }
}

/// Starts the pipeline's thread on `source`; it stops when `commands` is dropped (a live
/// session's recording is then finished).
pub fn spawn(
    source: Source,
    pipeline: Pipeline,
    shared: Shared,
    commands: Receiver<Command>,
    ctx: egui::Context,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("pipeline".into())
        .spawn(move || {
            let mut core = Core {
                shared: shared.clone(),
                ctx: ctx.clone(),
                calibration: Calibration::new(pipeline.rig()),
                truth: None,
            };
            let result = match source {
                Source::Live { boards, record } => {
                    live(&boards, record, pipeline, &mut core, &commands)
                }
                Source::Sim { sim, record } => {
                    let boards = sim.addrs();
                    core.truth = Some(TruthTrack::new(truth::Source::Live(sim)));
                    live(&boards, record, pipeline, &mut core, &commands)
                }
                Source::Replay {
                    reader,
                    paused,
                    truth,
                } => {
                    core.truth = truth.map(|t| TruthTrack::new(truth::Source::File(t)));
                    replay(reader, paused, pipeline, &mut core, &commands)
                }
            };
            if let Err(e) = result {
                lock(&shared).error = Some(e.to_string());
                ctx.request_repaint();
            }
        })
}

fn live(
    boards: &[SocketAddr],
    record: Option<Writer<File>>,
    pipeline: Pipeline,
    core: &mut Core,
    commands: &Receiver<Command>,
) -> io::Result<()> {
    let mut session = Session::new(boards, pipeline, record)?;
    let mut out = Vec::new();
    loop {
        loop {
            match commands.try_recv() {
                Ok(c) => core.command(c, session.pipeline_mut()),
                Err(TryRecvError::Empty) => break,
                // The window went: finish the recording.
                Err(TryRecvError::Disconnected) => return session.finish(),
            }
        }
        session.step(&mut out)?;
        let mut links = session.links();
        core.publish(session.pipeline(), &mut out, Some(&mut links), |_| {});
    }
}

fn replay(
    reader: Reader<File>,
    mut paused: bool,
    pipeline: Pipeline,
    core: &mut Core,
    commands: &Receiver<Command>,
) -> io::Result<()> {
    let mut stepper = Stepper::new(reader, pipeline)?;
    let mut out = Vec::new();
    // Real time: the recording's time `origin.1` at the instant `origin.0`.
    let mut origin = (Instant::now(), 0);
    loop {
        let playing = !paused && !stepper.finished();
        let wait = if playing {
            let now = origin.1 + origin.0.elapsed().as_nanos() as u64;
            stepper
                .next_ns()
                .map_or(REPLAY_TICK, |due| {
                    Duration::from_nanos(due.saturating_sub(now))
                })
                .min(REPLAY_TICK)
        } else {
            IDLE_TICK
        };
        match commands.recv_timeout(wait) {
            Ok(Command::Play) => {
                paused = false;
                origin = (Instant::now(), stepper.at_ns());
            }
            Ok(Command::Pause) => paused = true,
            Ok(Command::Step) => {
                paused = true;
                out.extend(stepper.step_frame()?);
            }
            Ok(c) => core.command(c, stepper.pipeline_mut()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        if !paused {
            let now = origin.1 + origin.0.elapsed().as_nanos() as u64;
            stepper.advance_to(now, &mut out)?;
        }
        let (at, finished) = (stepper.at_ns(), stepper.finished());
        core.publish(stepper.pipeline(), &mut out, None, |mode| {
            if let Mode::Replay {
                at_ns,
                paused: p,
                finished: f,
                ..
            } = mode
            {
                (*at_ns, *p, *f) = (at, paused, finished);
            }
        });
    }
}
