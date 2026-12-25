//! The pipeline's thread: a live session with the boards, or a recording replayed at the
//! viewer's pace. What the window shows ([`View`]) is updated in place under a mutex after
//! each step; the window copies it once per paint.

use std::{
    collections::VecDeque,
    fs::File,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{Receiver, RecvTimeoutError, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use eframe::egui;
use espion_calib::{Camera, Mac, Rig, Wand};
use espion_proto::cam::PtpPort;
use espion_server::{
    pipeline::{BoardHealth, Health, Pipeline, TrackedFrame},
    record::{Reader, Recorder},
    session::{LinkStatus, Session},
    take,
};
use espion_sim::sim::{live::LiveSim, truth::Truth};
use nalgebra::Point3;

use crate::{
    calib::{CalibCommand, CalibView, Calibration},
    stepper::{Clock, Stepper, Target},
    takes::{Change, Takes, TakesView},
    truth::{self, SimCommand, TruthTrack, TruthView},
};

/// How long a marker's trail is, ns of frame time.
pub const TRAIL_NS: u64 = 1_000_000_000;
/// Frames whose closing latency is kept for the distribution.
const LATENCIES: usize = 2400;
/// Longest wait of the replay's thread between two looks at the clock and the commands.
const REPLAY_TICK: Duration = Duration::from_millis(10);
/// Longest time a live session's view goes without an update between two frame sets.
const PUBLISH: Duration = Duration::from_millis(8);
/// Wait of a paused or finished replay for a command.
const IDLE_TICK: Duration = Duration::from_millis(100);
/// Real time a seek runs between two looks at the commands.
const SEEK_SLICE: Duration = Duration::from_millis(20);
/// How long a board's clock state (locked or not, the reference clock) must hold before it is
/// told, ns of the session's time: a failover's back and forth gives one event per change.
const CLOCK_HOLD_NS: u64 = 500_000_000;
/// Frame sets a replay started paused looks through for its first complete one.
const FIRST_SET_SCAN: u64 = 1200;

/// What a live session records.
pub enum Record {
    /// All of it.
    Whole(Recorder),
    /// Takes, when asked, into this folder.
    Takes(PathBuf),
}

/// Where the frames come from.
pub enum Source {
    /// The boards at these addresses.
    Live {
        boards: Vec<SocketAddr>,
        record: Record,
    },
    /// The embedded simulation's boards, with its truth.
    Sim { sim: LiveSim, record: Record },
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
    /// The operator checked this camera after a knock: its bump counter is the new baseline
    /// (the board no longer bumped, the upkeep's verdict no longer "bumped").
    ClearBump(Mac),
    Sim(SimCommand),
    /// Live: the cameras send their pictures too, exposed for the room's light if so
    /// ([`Session::set_video`], [`Session::set_room_light`]).
    Video {
        on: bool,
        room_light: bool,
    },
    /// Live: the cameras light their frames with their IR LEDs ([`Session::set_leds`]).
    Leds(bool),
    /// Live: records a take.
    Record(take::Kind),
    StopRecording,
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
        /// `boards` counts every node that answered on the network, cameras or not.
        discovered: bool,
    },
    Replay {
        file: PathBuf,
        /// Where the replay is, ns since the recording's start: the clock while playing, else
        /// where it stopped (a seek's target, the arrival of the record that closed a stepped
        /// frame); `duration_ns` at the end.
        at_ns: u64,
        /// Frame sets tracked so far in this pass of the replay (its playhead in frame sets):
        /// 0 at the start, again after a restart, a loop or a seek backwards.
        frame_sets: u64,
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
    /// The takes, where the session records any.
    pub takes: Option<TakesView>,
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
            takes: None,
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
    /// The boards' clocks as last told.
    clocks: ClockWatch,
    /// The next event's number.
    next_seq: u64,
    /// Events of the calibration and the simulation not told yet.
    pending: Vec<(Tone, String)>,
}

impl Core {
    /// Tells the operator: into the view's events (the oldest dropped past [`EVENTS`]) and
    /// the log, at the level of its tone.
    fn event(&mut self, tone: Tone, text: impl Into<String>) {
        let text = text.into();
        match tone {
            Tone::Error => tracing::error!("{text}"),
            Tone::Warning => tracing::warn!("{text}"),
            Tone::Info | Tone::Success => tracing::info!("{text}"),
        }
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
                let fresh = c == CalibCommand::StartOver
                    || c == CalibCommand::Start && !self.calibration.has_session();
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
            Command::ClearBump(mac) => self.calibration.clear_bump(mac, p, &mut self.pending),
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
            | Command::Loop(_)
            // The live session's own.
            | Command::Video { .. }
            | Command::Leds(_)
            | Command::Record(_)
            | Command::StopRecording => {}
        }
        self.flush();
    }

    /// A take started or ended: a wand session is calibrated from as it is recorded.
    fn take_changed(&mut self, change: Option<Change>, p: &mut Pipeline) {
        let command = match change {
            Some(Change::Started(take::Kind::Wand)) => CalibCommand::StartOver,
            Some(Change::Ended(take::Kind::Wand)) => CalibCommand::Stop,
            _ => return,
        };
        self.command(Command::Calib(command), p);
    }

    /// The calibration a wand take gave, saved beside it.
    fn save_beside(&mut self, rig: &Rig, dir: &Path) {
        let path = dir.join(take::RIG);
        match rig.save(&path) {
            Ok(()) => self.event(
                Tone::Info,
                format!("Calibration saved beside its recording: {}", path.display()),
            ),
            Err(e) => self.event(Tone::Error, format!("{}: {e}", path.display())),
        }
    }

    /// The frames that closed through the calibration and the truth, then into the view with
    /// the pipeline's state after them; the boards' clocks watched at `t_ns` (the session's
    /// time, ns), `quiet`ly (taken without events) while a seek runs; `mode` updates the
    /// view's mode.
    fn publish(
        &mut self,
        p: &Pipeline,
        frames: &mut Vec<TrackedFrame>,
        links: Option<&mut dyn Iterator<Item = (SocketAddr, LinkStatus)>>,
        (t_ns, quiet): (u64, bool),
        mode: impl FnOnce(&mut Mode),
    ) {
        self.calibration.poll(&mut self.pending);
        self.clocks.watch(p, t_ns, quiet, &mut self.pending);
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
        self.calibration.view(p.rig(), &mut view.calib);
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

/// A state told once it held [`CLOCK_HOLD_NS`]; the first one seen is taken without telling.
#[derive(Debug, Clone, Copy)]
struct Held<T> {
    told: T,
    /// The state seen last and since when, ns.
    seen: (T, u64),
}

impl<T: Copy + PartialEq> Held<T> {
    fn new(now: T, t_ns: u64) -> Self {
        Self {
            told: now,
            seen: (now, t_ns),
        }
    }

    /// The state `now` at `t_ns`: the change to tell (from, to), once it held long enough;
    /// `quiet` takes it at once without telling.
    fn see(&mut self, now: T, t_ns: u64, quiet: bool) -> Option<(T, T)> {
        if self.seen.0 != now {
            self.seen = (now, t_ns);
        }
        if quiet {
            self.told = now;
            return None;
        }
        let (state, since) = self.seen;
        if state == self.told || t_ns.saturating_sub(since) < CLOCK_HOLD_NS {
            return None;
        }
        let from = std::mem::replace(&mut self.told, state);
        Some((from, state))
    }
}

/// The boards' clocks between two publishes: each board's lock and the reference clock, told
/// when they change and the change held. A board silent for [`CLOCK_HOLD_NS`] (no frame) is
/// left out: its last state is stale (a board whose link is down still says it was master).
#[derive(Debug, Default)]
struct ClockWatch {
    boards: Vec<BoardClock>,
    /// The reference clock's identity.
    reference: Option<Held<[u8; 8]>>,
}

#[derive(Debug)]
struct BoardClock {
    mac: Mac,
    /// Its frames received, and when that count last moved, ns.
    frames: u64,
    heard_ns: u64,
    /// Its clock locked (its PTP port slave or master).
    locked: Held<bool>,
}

impl ClockWatch {
    /// The pipeline's boards at `t_ns`; their changes into `events`.
    fn watch(&mut self, p: &Pipeline, t_ns: u64, quiet: bool, events: &mut Vec<(Tone, String)>) {
        let mut master = None;
        let mut votes: Vec<([u8; 8], usize)> = Vec::new();
        for b in p.boards() {
            let Some(ptp) = b.ptp() else {
                continue;
            };
            let locked = matches!(ptp.port, PtpPort::Slave | PtpPort::Master);
            let mac = b.mac;
            let Some(c) = self.boards.iter_mut().find(|c| c.mac == mac) else {
                self.boards.push(BoardClock {
                    mac,
                    frames: b.frames,
                    heard_ns: t_ns,
                    locked: Held::new(locked, t_ns),
                });
                continue;
            };
            if c.frames != b.frames {
                c.frames = b.frames;
                c.heard_ns = t_ns;
            }
            if t_ns.saturating_sub(c.heard_ns) > CLOCK_HOLD_NS {
                continue;
            }
            match c.locked.see(locked, t_ns, quiet) {
                Some((false, true)) => {
                    events.push((Tone::Success, format!("camera {mac}: clock locked again")));
                }
                Some((true, false)) => {
                    events.push((Tone::Warning, format!("camera {mac}: clock lost its lock")));
                }
                _ => {}
            }
            match ptp.port {
                PtpPort::Master => master = master.or(Some(ptp.grandmaster)),
                PtpPort::Slave => match votes.iter_mut().find(|(id, _)| *id == ptp.grandmaster) {
                    Some((_, n)) => *n += 1,
                    None => votes.push((ptp.grandmaster, 1)),
                },
                _ => {}
            }
        }
        // The board that is master is the reference; else the one most slaves follow.
        let reference = master.or_else(|| {
            let mut best: Option<([u8; 8], usize)> = None;
            for &(id, n) in &votes {
                if best.is_none_or(|(_, m)| n > m) {
                    best = Some((id, n));
                }
            }
            best.map(|(id, _)| id)
        });
        let Some(reference) = reference else {
            return;
        };
        match &mut self.reference {
            Some(held) => {
                if let Some((_, id)) = held.see(reference, t_ns, quiet) {
                    events.push((
                        Tone::Info,
                        format!("{} is now the reference clock", clock_name(id)),
                    ));
                }
            }
            None => self.reference = Some(Held::new(reference, t_ns)),
        }
    }
}

/// A PTP clock identity as the operator knows it: `camera {mac}` for a board's
/// ([`clock_mac`](crate::ident::clock_mac)), else the identity itself.
fn clock_name(id: [u8; 8]) -> String {
    if let Some(mac) = crate::ident::clock_mac(id) {
        format!("camera {mac}")
    } else {
        let hex: Vec<String> = id.iter().map(|b| format!("{b:02x}")).collect();
        format!("Clock {}", hex.join(":"))
    }
}

/// Starts the pipeline's thread on `source`; it stops when `commands` is dropped (a live
/// session's recording is then finished). `rig_file`: the file the pipeline's rig was loaded
/// from; `wand`: the one a wand session looks for.
pub fn spawn(
    source: Source,
    pipeline: Pipeline,
    rig_file: Option<PathBuf>,
    wand: Wand,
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
                calibration: Calibration::new(pipeline.rig(), rig_file, wand),
                truth: None,
                clocks: ClockWatch::default(),
                next_seq: 1,
                pending: Vec::new(),
            };
            let result = match source {
                Source::Live { boards, record } => {
                    live(&boards, record, wand, pipeline, &mut core, &commands)
                }
                Source::Sim { sim, record } => {
                    let boards = sim.addrs();
                    core.truth = Some(TruthTrack::new(truth::Source::Live(sim)));
                    live(&boards, record, wand, pipeline, &mut core, &commands)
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
                tracing::error!("{e}");
                lock(&shared).error = Some(e.to_string());
                ctx.request_repaint();
            }
        })
}

fn live(
    boards: &[SocketAddr],
    record: Record,
    wand: Wand,
    pipeline: Pipeline,
    core: &mut Core,
    commands: &Receiver<Command>,
) -> io::Result<()> {
    let (record, root) = match record {
        Record::Whole(r) => (Some(r), None),
        Record::Takes(root) => (None, Some(root)),
    };
    let mut session = Session::new(boards, pipeline, record)?;
    let recorded = root.is_some();
    let mut takes = Takes::new(root.unwrap_or_default(), wand);
    let start = Instant::now();
    let mut published = start;
    let mut out = Vec::new();
    loop {
        loop {
            match commands.try_recv() {
                Ok(Command::Video { on, room_light }) => {
                    takes.want(&mut session, |w| {
                        w.video = on;
                        w.room_light = room_light;
                    });
                }
                Ok(Command::Leds(on)) => takes.want(&mut session, |w| w.leds = on),
                Ok(Command::Record(kind)) if recorded => takes.start(&mut session, kind),
                Ok(Command::StopRecording) => {
                    let change = takes.stop(&mut session);
                    core.take_changed(change, session.pipeline_mut());
                }
                Ok(c) => {
                    let applied = c == Command::Calib(CalibCommand::Apply);
                    core.command(c, session.pipeline_mut());
                    if applied && let Some(dir) = takes.calibrated_from() {
                        core.save_beside(session.pipeline().rig(), dir);
                    }
                }
                Err(TryRecvError::Empty) => break,
                // The window went: finish the recording.
                Err(TryRecvError::Disconnected) => {
                    takes.stop(&mut session);
                    session.finish()?;
                    takes.finished(true, &mut core.pending);
                    core.flush();
                    return Ok(());
                }
            }
        }
        session.step(&mut out)?;
        // The pictures' datagrams come by the thousand a second, each ending a step: the view
        // follows the frames, not the datagrams.
        if out.is_empty() && published.elapsed() < PUBLISH {
            continue;
        }
        published = Instant::now();
        let change = takes.poll(&mut session, &mut core.pending);
        core.take_changed(change, session.pipeline_mut());
        if recorded {
            lock(&core.shared).takes = Some(takes.view(&session));
        }
        let mut links = session.links();
        let t_ns = start.elapsed().as_nanos() as u64;
        core.publish(
            session.pipeline(),
            &mut out,
            Some(&mut links),
            (t_ns, false),
            |_| {},
        );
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
    if paused {
        r.first_complete_set(core)?;
        r.run(core)?;
    }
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
    /// Stays paused when it finishes, so a seek after the end stays where it lands.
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

    /// Paused at the start: shows the first frame set with a frame of every board, or the
    /// first frame set when none has. The boards are those known once no new one came for
    /// [`CLOCK_HOLD_NS`] of the recording (they say who they are one after the other), looking
    /// through [`FIRST_SET_SCAN`] sets at most.
    fn first_complete_set(&mut self, core: &mut Core) -> io::Result<()> {
        // Each set's frame count, until the boards settled and a set had them all.
        let mut sizes = Vec::new();
        let (mut boards, mut grown_ns) = (0, 0);
        while let Some(f) = self.stepper.step_frame()? {
            sizes.push(f.set.frames.len());
            let known = self.stepper.pipeline().boards().len();
            if known > boards {
                (boards, grown_ns) = (known, self.stepper.at_ns());
            }
            let settled = self.stepper.at_ns().saturating_sub(grown_ns) >= CLOCK_HOLD_NS;
            if (settled && sizes.contains(&boards)) || self.stepper.frames() >= FIRST_SET_SCAN {
                break;
            }
        }
        let target = sizes
            .iter()
            .position(|&n| n > 0 && n >= boards)
            .map_or(1, |i| i as u64 + 1);
        self.rewind(core)?;
        self.stepper
            .seek(Target::Frame(target), None, &mut self.out)?;
        self.head = self.stepper.at_ns();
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
        // The boards' clocks are met afresh.
        core.clocks = ClockWatch::default();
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
        let seeking = self.seek.is_some();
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
        let (at, sets, duration, speed, looping) = (
            self.head,
            self.stepper.frames(),
            self.duration_ns,
            self.clock.speed(),
            self.looping,
        );
        let ends = finished && !self.told_end && self.seek.is_none();
        let loops = ends && self.looping && !self.paused && self.duration_ns > 0;
        if ends && !loops {
            // Finished: paused there, so a seek afterwards stays where it lands.
            self.paused = true;
        }
        let paused = self.paused;
        let clock = (self.stepper.at_ns(), seeking);
        core.publish(
            self.stepper.pipeline(),
            &mut self.out,
            None,
            clock,
            |mode| {
                if let Mode::Replay {
                    at_ns,
                    frame_sets,
                    duration_ns,
                    paused: p,
                    finished: f,
                    speed: s,
                    looping: l,
                    ..
                } = mode
                {
                    (*at_ns, *frame_sets, *duration_ns, *p, *f, *s, *l) =
                        (at, sets, duration, paused, finished, speed, looping);
                }
            },
        );
        if loops {
            self.restart(core)?;
            self.clock.set(0, Instant::now());
            core.event(Tone::Info, "Replay looped back to the start");
        } else if ends {
            self.told_end = true;
            core.event(Tone::Info, "Replay finished");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use espion_server::pipeline::Config;
    use espion_sim::sim::{self, Simulation, config::FailoverConfig, live::LiveOptions};

    use super::*;

    /// The window closed (or the program ended) in the middle of a take.
    #[test]
    fn a_take_under_way_is_finished_when_the_window_closes() {
        let sim = LiveSim::start(sim::Config::default(), LiveOptions::default()).unwrap();
        let root = std::env::temp_dir().join(format!("espion-viewer-{}", std::process::id()));
        let source = Source::Sim {
            sim,
            record: Record::Takes(root.clone()),
        };
        let mode = Mode::Live {
            simulated: true,
            recording: None,
            boards: 5,
            discovered: false,
        };
        let shared: Shared = Arc::new(Mutex::new(View::new(mode, Rig::default())));
        let (commands, received) = std::sync::mpsc::channel();
        let worker = spawn(
            source,
            Pipeline::new(Config::default(), Rig::default()),
            None,
            Wand::ESPION,
            shared.clone(),
            received,
            egui::Context::default(),
        )
        .unwrap();
        commands.send(Command::Record(take::Kind::Wand)).unwrap();
        let bytes = || {
            let view = lock(&shared);
            let running = view.takes.as_ref().and_then(|t| t.running.as_ref());
            running.map_or(0, |r| r.bytes)
        };
        let start = Instant::now();
        while bytes() < 1_000_000 {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "nothing recorded"
            );
            thread::sleep(Duration::from_millis(50));
        }
        // The calibration runs with it.
        assert!(lock(&shared).calib.session);
        drop(commands);
        worker.join().unwrap();
        let dir = std::fs::read_dir(&root).unwrap().next().unwrap().unwrap();
        let about = take::About::load(&dir.path()).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(about.camera.len(), 5);
        assert!(about.camera.iter().all(|c| c.paired > 0), "{about:?}");
    }

    #[test]
    fn a_clock_failover_is_told_once_per_board_and_change() {
        // The reference clock's link down at 2 s for 5 s: another board takes over at 5 s and
        // the others relock to it; the old one comes back as a slave and relocks too.
        let mut cfg = sim::Config {
            seed: 3,
            duration_s: 12.0,
            ..sim::Config::default()
        };
        cfg.ptp.failovers = vec![FailoverConfig {
            at_s: 2.0,
            outage_s: 5.0,
        }];
        let mut events = Simulation::new(cfg)
            .expect("a valid scenario")
            .into_events();
        let mut p = Pipeline::new(Config::default(), Rig::default());
        let (mut watch, mut told) = (ClockWatch::default(), Vec::new());
        let (mut out, mut next_ns) = (Vec::new(), 0);
        for e in events.by_ref() {
            p.receive(e.arrival_ns, e.source, &e.bytes, &mut out);
            out.clear();
            // Watched as often as the window's thread publishes.
            if e.arrival_ns >= next_ns {
                watch.watch(&p, e.arrival_ns, false, &mut told);
                next_ns = e.arrival_ns + 20_000_000;
            }
        }
        let count = |tone: Tone, end: &str| {
            told.iter()
                .filter(|(t, text)| *t == tone && text.ends_with(end))
                .count()
        };
        assert_eq!(
            count(Tone::Info, "is now the reference clock"),
            1,
            "{told:?}"
        );
        assert_eq!(count(Tone::Warning, "clock lost its lock"), 4, "{told:?}");
        assert_eq!(count(Tone::Success, "clock locked again"), 4, "{told:?}");
        assert_eq!(told.len(), 9, "{told:?}");
    }

    #[test]
    fn a_clock_identity_names_its_camera() {
        let id = [0x02, 0x45, 0x8d, 0xff, 0xfe, 0xd0, 0xdd, 0x01];
        assert_eq!(clock_name(id), "camera 02:45:8d:d0:dd:01");
        let board = [0xe8, 0xf6, 0x0a, 0xeb, 0x78, 0x65, 0, 0];
        assert_eq!(clock_name(board), "camera e8:f6:0a:eb:78:65");
        let host = [0x6c, 0x1f, 0xf7, 0x01, 0x02, 0x0a, 0x51, 0x3c];
        assert_eq!(clock_name(host), "Clock 6c:1f:f7:01:02:0a:51:3c");
    }
}
