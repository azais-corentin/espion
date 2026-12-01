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
    time::{Duration, Instant, SystemTime},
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
    stepper::{Clock, Stepper, Target},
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
/// Real time a seek runs between two looks at the commands.
const SEEK_SLICE: Duration = Duration::from_millis(20);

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
    /// given; `file` is reopened to go back in it.
    Replay {
        file: PathBuf,
        reader: Reader<File>,
        /// How long it plays ([`crate::stepper::duration_ns`]).
        duration_ns: u64,
        paused: bool,
        truth: Option<Box<Truth>>,
    },
}

/// What the window asks of the pipeline's thread.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// A replay: plays from where it is (from its start when it finished), at its speed.
    Play,
    Pause,
    /// Pauses and shows the next frame.
    Step,
    /// Pauses and shows the previous frame (re-runs the recording from its start up to it).
    StepBack,
    /// Back to the recording's start, keeping play/pause.
    Restart,
    /// To this time since the recording's start, ns (backwards re-runs from the start); keeps
    /// play/pause.
    Seek(u64),
    /// Playback speed factor (0.25, 0.5, 1, 2, 4).
    Speed(f64),
    /// Start over at the end instead of finishing.
    Loop(bool),
    Calib(CalibCommand),
    Sim(SimCommand),
    /// The truth's score starts over.
    ResetScore,
}

/// How an event reads: its colour and weight in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Something happened as asked (a session started, a replay looped).
    Info,
    /// An action succeeded (solved, applied, saved, refined).
    Success,
    /// Refused but harmless, or a fault injected (not refined: too few places; a bump).
    Warning,
    /// An action failed (the solve, a save).
    Error,
}

/// An outcome the operator should hear of.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Its number: one more than the previous event's, the first 1.
    pub seq: u64,
    pub at: SystemTime,
    pub tone: Tone,
    pub text: String,
}

/// Events the view keeps, the oldest dropped first.
pub const EVENTS: usize = 50;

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
        /// Where the replay is, ns since the recording's start: the clock while playing, else
        /// where it stopped (a seek's target, the arrival of the record that closed a stepped
        /// frame); `duration_ns` at the end.
        at_ns: u64,
        /// How long the recording plays: its last record's arrival, ns since its start.
        duration_ns: u64,
        paused: bool,
        /// Every frame of the recording was shown (it stays there unless looping).
        finished: bool,
        /// Playback speed factor.
        speed: f64,
        /// Starts over at the end.
        looping: bool,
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
    /// The last [`EVENTS`] events, oldest first.
    pub events: VecDeque<Event>,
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
            events: VecDeque::new(),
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
    /// The next event's number.
    next_seq: u64,
    /// Events of the calibration and the simulation not told yet.
    pending: Vec<(Tone, String)>,
}

impl Core {
    /// Tells the operator: into the view's events (the oldest dropped past [`EVENTS`]) and
    /// the log.
    fn event(&mut self, tone: Tone, text: impl Into<String>) {
        let text = text.into();
        tracing::info!(?tone, "{text}");
        let seq = self.next_seq;
        self.next_seq += 1;
        let mut view = lock(&self.shared);
        if view.events.len() == EVENTS {
            view.events.pop_front();
        }
        view.events.push_back(Event {
            seq,
            at: SystemTime::now(),
            tone,
            text,
        });
        drop(view);
        self.ctx.request_repaint();
    }

    /// The calibration's and the simulation's events not told yet.
    fn flush(&mut self) {
        for (tone, text) in std::mem::take(&mut self.pending) {
            self.event(tone, text);
        }
    }

    /// A calibration, simulation or score command (a replay's own are the caller's).
    fn command(&mut self, c: Command, p: &mut Pipeline) {
        match c {
            Command::Calib(c) => {
                // A fresh wand session in the embedded simulation: its wand is waved anew.
                let fresh = c == CalibCommand::Start && !self.calibration.has_session();
                if self.calibration.command(c, p, &mut self.pending) {
                    // Another world frame: the scores and the trails start over.
                    if let Some(t) = &mut self.truth {
                        t.reset_score();
                    }
                    lock(&self.shared).trails.clear();
                }
                if fresh && let Some(t) = self.truth.as_mut().filter(|t| t.simulated()) {
                    t.command(SimCommand::RestartWand, &mut self.pending);
                }
            }
            Command::Sim(c) => match &mut self.truth {
                Some(t) => t.command(c, &mut self.pending),
                None => self.pending.push((
                    Tone::Warning,
                    "The simulation's controls need the embedded simulation (--sim)".to_owned(),
                )),
            },
            Command::ResetScore => match &mut self.truth {
                Some(t) => {
                    t.reset_score();
                    self.pending
                        .push((Tone::Info, "Score reset: scoring starts over".to_owned()));
                }
                None => self
                    .pending
                    .push((Tone::Warning, "No ground truth to score against".to_owned())),
            },
            Command::Play
            | Command::Pause
            | Command::Step
            | Command::StepBack
            | Command::Restart
            | Command::Seek(_)
            | Command::Speed(_)
            | Command::Loop(_) => {}
        }
        self.flush();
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
        self.calibration.poll(&mut self.pending);
        self.flush();
        for f in frames.iter() {
            self.calibration.frame(p, f);
            if let Some(t) = &mut self.truth {
                t.frame(p, f);
            }
        }
        if let Some(t) = &mut self.truth {
            t.refresh();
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
                next_seq: 1,
                pending: Vec::new(),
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
                    file,
                    reader,
                    duration_ns,
                    paused,
                    truth,
                } => {
                    core.truth = truth.map(|t| TruthTrack::new(truth::Source::File(t)));
                    replay(
                        file,
                        reader,
                        duration_ns,
                        paused,
                        pipeline,
                        &mut core,
                        &commands,
                    )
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
    file: PathBuf,
    reader: Reader<File>,
    duration_ns: u64,
    paused: bool,
    pipeline: Pipeline,
    core: &mut Core,
    commands: &Receiver<Command>,
) -> io::Result<()> {
    let mut r = Replay {
        file,
        stepper: Stepper::new(reader, pipeline)?,
        duration_ns,
        clock: Clock::new(0, 1.0, Instant::now()),
        paused,
        looping: false,
        head: 0,
        seek: None,
        told_end: false,
        out: Vec::new(),
    };
    loop {
        let wait = if r.seek.is_some() {
            Duration::ZERO
        } else if r.playing() {
            let now = Instant::now();
            r.stepper
                .next_ns()
                .map_or(REPLAY_TICK, |due| r.clock.until(due, now))
                .min(REPLAY_TICK)
        } else {
            IDLE_TICK
        };
        match commands.recv_timeout(wait) {
            Ok(c) => r.command(c, core)?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        r.run(core)?;
    }
}

/// A recording replayed at the window's pace, and its transport.
struct Replay {
    file: PathBuf,
    stepper: Stepper<File>,
    duration_ns: u64,
    clock: Clock,
    paused: bool,
    looping: bool,
    /// Where the replay is, as [`Mode::Replay`] shows it.
    head: u64,
    /// A seek running, done in slices of [`SEEK_SLICE`].
    seek: Option<Target>,
    /// The end was reached and told.
    told_end: bool,
    /// Frames closed and not published yet.
    out: Vec<TrackedFrame>,
}

impl Replay {
    fn playing(&self) -> bool {
        !self.paused && !self.stepper.finished()
    }

    fn command(&mut self, c: Command, core: &mut Core) -> io::Result<()> {
        let now = Instant::now();
        match c {
            Command::Play => {
                if self.stepper.finished() {
                    self.seek = None;
                    self.restart(core)?;
                    core.event(Tone::Info, "Replay restarted from the start");
                }
                self.paused = false;
                self.clock.set(self.head, now);
            }
            Command::Pause => self.paused = true,
            Command::Step => {
                // A step goes on from where a running seek got.
                self.seek = None;
                self.paused = true;
                self.out.extend(self.stepper.step_frame()?);
                self.head = self.head.max(self.stepper.at_ns());
            }
            Command::StepBack => {
                self.paused = true;
                let n = self.stepper.frames();
                if n > 1 {
                    self.start_seek(Target::Frame(n - 1), core)?;
                }
            }
            Command::Restart => {
                self.seek = None;
                self.restart(core)?;
                self.clock.set(0, now);
                core.event(Tone::Info, "Replay restarted from the start");
            }
            Command::Seek(t) => {
                self.start_seek(Target::Time(t), core)?;
                self.head = t.min(self.duration_ns);
            }
            Command::Speed(s) => self.clock.set_speed(s, now),
            Command::Loop(l) => self.looping = l,
            c => core.command(c, self.stepper.pipeline_mut()),
        }
        Ok(())
    }

    /// Starts a seek to `target`, from the recording's start if it lies behind (the view shows
    /// where the replay was meanwhile). The frames passed over go to the view (its trails and
    /// figures as playing would leave them) but not to the calibration (which saw them or
    /// skips them) nor the score (which starts over).
    fn start_seek(&mut self, target: Target, core: &mut Core) -> io::Result<()> {
        if self.stepper.behind(target) {
            let head = self.head;
            self.rewind(core)?;
            self.head = head;
        }
        if let Some(t) = &mut core.truth {
            t.reset_score();
        }
        self.seek = Some(target);
        Ok(())
    }

    /// Back to the recording's start with the score starting over.
    fn restart(&mut self, core: &mut Core) -> io::Result<()> {
        self.rewind(core)?;
        if let Some(t) = &mut core.truth {
            t.reset_score();
        }
        Ok(())
    }

    /// The recording from its start again, on the pipeline's current rig, and the view
    /// without the frames so far (the calibration keeps its session).
    fn rewind(&mut self, core: &mut Core) -> io::Result<()> {
        let reader = File::open(&self.file).and_then(Reader::new).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot reopen {} ({e})", self.file.display()),
            )
        })?;
        self.stepper.rewind(reader)?;
        self.out.clear();
        self.head = 0;
        self.told_end = false;
        let mut view = lock(&core.shared);
        view.frame = None;
        view.frames = 0;
        view.trails.clear();
        view.latency_ns.clear();
        Ok(())
    }

    /// One slice of a running seek, or playing up to the clock; then the view, the end told
    /// and, looping, the start again.
    fn run(&mut self, core: &mut Core) -> io::Result<()> {
        if let Some(target) = self.seek {
            let done =
                self.stepper
                    .seek(target, Some(Instant::now() + SEEK_SLICE), &mut self.out)?;
            let mut view = lock(&core.shared);
            view.update(self.stepper.pipeline(), self.out.drain(..));
            if done {
                self.seek = None;
                if let Target::Frame(_) = target {
                    self.head = self.stepper.at_ns();
                }
                self.clock.set(self.head, Instant::now());
                // The truth of the frame reached, scored from it on.
                if let (Some(t), Some(f)) = (&mut core.truth, &view.frame) {
                    t.frame(self.stepper.pipeline(), f);
                }
            }
        } else if self.playing() {
            let now = self.clock.at(Instant::now());
            self.stepper.advance_to(now, &mut self.out)?;
            self.head = now;
        }
        // A recording still growing plays on past the length it had.
        self.duration_ns = self.duration_ns.max(self.stepper.at_ns());
        let finished = self.stepper.finished();
        if finished {
            self.head = self.duration_ns;
        }
        self.head = self.head.min(self.duration_ns);
        let (at, duration, paused, speed, looping) = (
            self.head,
            self.duration_ns,
            self.paused,
            self.clock.speed(),
            self.looping,
        );
        core.publish(self.stepper.pipeline(), &mut self.out, None, |mode| {
            if let Mode::Replay {
                at_ns,
                duration_ns,
                paused: p,
                finished: f,
                speed: s,
                looping: l,
                ..
            } = mode
            {
                (*at_ns, *duration_ns, *p, *f, *s, *l) =
                    (at, duration, paused, finished, speed, looping);
            }
        });
        if finished && !self.told_end && self.seek.is_none() {
            if self.looping && !self.paused && self.duration_ns > 0 {
                self.restart(core)?;
                self.clock.set(0, Instant::now());
                core.event(Tone::Info, "Replay looped back to the start");
            } else {
                self.told_end = true;
                core.event(Tone::Info, "Replay finished");
            }
        }
        Ok(())
    }
}
