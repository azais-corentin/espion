//! The calibration on the pipeline's thread: the wand session (a [`Calibrator`] fed with
//! every frame set while it runs, solved from a snapshot on a thread of its own so the
//! pipeline keeps up and the session keeps capturing), the solution's report, its application
//! to the pipeline, and with a calibrated pipeline the upkeep (each camera's drift and bump,
//! the extrinsics' refinement). Every outcome the operator should hear of is an event.

use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Instant, SystemTime},
};

use espion_calib::{
    Mac, Rig, Wand, file as calib_file,
    session::{Solution, SolveError, SolveWarning},
    world::UpSource,
};
use espion_server::{
    calibrate::{BoardDrift, CalibrateOptions, Calibrator, Progress, Upkeep, UpkeepOptions},
    pipeline::{Pipeline, TrackedFrame},
};

use crate::{fmt, worker::Tone};

/// What the window asks of the calibration.
#[derive(Debug, Clone, PartialEq)]
pub enum CalibCommand {
    /// Starts a wand session, or resumes the stopped one.
    Start,
    /// Starts a wand session from nothing, in place of the one there is.
    StartOver,
    /// Stops feeding the wand session (its frames are kept).
    Stop,
    /// Solves the rig from a snapshot of the session's frames, ready or not; the session goes
    /// on capturing meanwhile.
    Solve,
    /// Abandons a running solve (the session keeps its frames).
    CancelSolve,
    /// Gives the solution's rig to the pipeline, starts the upkeep on it and ends the wand
    /// session.
    Apply,
    /// Saves the pipeline's rig to this file.
    Save(PathBuf),
    /// Refines the extrinsics from the points the upkeep kept.
    Refine,
}

/// One camera's wand coverage: markers seen per cell, row-major `cols × rows`.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageView {
    pub mac: Mac,
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<u32>,
}

/// A solve's figures as the window shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct SolutionView {
    /// Frames with the wand in two cameras or more, and those the solve used.
    pub frames: usize,
    pub selected: usize,
    pub rms_px: f64,
    /// Each camera's RMS, px.
    pub cameras: Vec<(Mac, f64)>,
    pub outliers: usize,
    /// The solve's warnings, each a sentence (the missing floor is told by `world` only).
    pub warnings: Vec<String>,
    /// The world frame: how it was set, or why there is none.
    pub world: String,
    /// The pipeline runs on it.
    pub applied: bool,
}

/// The upkeep's data for a refinement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefineProgress {
    /// Distinct places of the markers the upkeep holds (clusters of 3 cm) ...
    pub places: usize,
    /// ... and how many a refinement needs.
    pub needed: usize,
}

/// The file the pipeline's rig was last saved to (or loaded from).
#[derive(Debug, Clone, PartialEq)]
pub struct SavedRig {
    pub path: PathBuf,
    /// When it was saved; `None`: the rig given with `--rig` at the start.
    pub at: Option<SystemTime>,
    /// The pipeline's rig is still exactly the one in that file.
    pub current: bool,
}

/// The calibration as the window shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CalibView {
    /// A wand session exists (running or stopped).
    pub session: bool,
    pub running: bool,
    /// A solve runs (on a snapshot of the session).
    pub solving: bool,
    /// When the running solve started: `Some` while solving.
    pub solve_started: Option<Instant>,
    pub progress: Option<Progress>,
    pub coverage: Vec<CoverageView>,
    pub solution: Option<SolutionView>,
    /// The upkeep's figures per calibrated camera (empty without a calibration).
    pub drift: Vec<BoardDrift>,
    /// The upkeep's data for a refinement: `Some` with a calibration.
    pub refine: Option<RefineProgress>,
    /// The upkeep's absolute drift limit, px: a camera is flagged as drifting when its
    /// [`BoardDrift::rms_px`] (the smoothed RMS of its reprojection errors against the
    /// markers triangulated by the other cameras) exceeds it, whatever its baseline (it is
    /// also flagged at twice its [`BoardDrift::baseline_px`]).
    pub drift_limit_px: f64,
    /// Where the pipeline's rig was last saved to or loaded from.
    pub saved: Option<SavedRig>,
    /// The last save's failure in plain words; cleared by a successful save.
    pub save_error: Option<String>,
}

impl CalibView {
    /// The upkeep's figures of the camera with this MAC.
    pub fn drift(&self, mac: Mac) -> Option<&BoardDrift> {
        self.drift.iter().find(|d| d.mac == mac)
    }

    /// The coverage of the camera with this MAC.
    pub fn coverage(&self, mac: Mac) -> Option<&CoverageView> {
        self.coverage.iter().find(|c| c.mac == mac)
    }
}

/// What a solve sends back: the snapshot it solved, and the outcome.
type Solved = (Box<Calibrator>, Result<Solution, SolveError>);

enum Session {
    None,
    Running(Box<Calibrator>),
    Stopped(Box<Calibrator>),
}

/// A solve running on its own thread.
struct Solving {
    rx: Receiver<Solved>,
    started: Instant,
    /// The session it was taken from ([`Calibration::generation`]).
    generation: u64,
}

/// A file holding a rig: where, since when, and the rig it holds.
struct Saved {
    path: PathBuf,
    at: Option<SystemTime>,
    rig: Rig,
}

pub struct Calibration {
    /// The wand a session looks for.
    wand: Wand,
    session: Session,
    /// Counts the wand sessions started: a solve's result feeds the live RMS of its own
    /// session only.
    generation: u64,
    solving: Option<Solving>,
    solution: Option<(Solution, bool)>,
    upkeep: Option<Upkeep>,
    opts: UpkeepOptions,
    saved: Option<Saved>,
    save_error: Option<String>,
}

impl Calibration {
    /// The calibration of a pipeline on `rig`, loaded from `file` if given: the upkeep runs
    /// from the start if it has cameras. A wand session looks for `wand`.
    pub fn new(rig: &Rig, file: Option<PathBuf>, wand: Wand) -> Self {
        let opts = UpkeepOptions::default();
        Self {
            wand,
            session: Session::None,
            generation: 0,
            solving: None,
            solution: None,
            upkeep: upkeep(rig, &opts),
            opts,
            saved: file.map(|path| Saved {
                path,
                at: None,
                rig: rig.clone(),
            }),
            save_error: None,
        }
    }

    /// A wand session exists (running or stopped).
    pub fn has_session(&self) -> bool {
        !matches!(self.session, Session::None)
    }

    /// One frame set the pipeline closed.
    pub fn frame(&mut self, p: &Pipeline, f: &TrackedFrame) {
        if let Session::Running(cal) = &mut self.session {
            cal.frame(p, f);
        }
        if let Some(u) = &mut self.upkeep {
            u.frame(p, f);
        }
    }

    /// Takes a finished solve: its solution, and the live RMS of the session it came from
    /// following it.
    pub fn poll(&mut self, events: &mut Vec<(Tone, String)>) {
        let Some(s) = &self.solving else {
            return;
        };
        let (snapshot, result) = match s.rx.try_recv() {
            Ok(solved) => solved,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.solving = None;
                events.push((
                    Tone::Error,
                    "The solve stopped: its thread failed".to_owned(),
                ));
                return;
            }
        };
        let s = self.solving.take().expect("a solve");
        let secs = s.started.elapsed().as_secs_f64();
        match result {
            Ok(solution) => {
                if s.generation == self.generation
                    && let Session::Running(cal) | Session::Stopped(cal) = &mut self.session
                {
                    cal.adopt(&snapshot);
                }
                let r = &solution.report;
                events.push((
                    Tone::Success,
                    format!(
                        "Solved in {secs:.1} s: reprojection error {}, {} of {} wand frames used",
                        fmt::px(r.ba.rms_px),
                        fmt::count(r.selected as u64),
                        fmt::count(r.frames as u64)
                    ),
                ));
                if solution.world.is_err() {
                    events.push((Tone::Warning, world(&solution)));
                }
                events.extend(warnings(&solution).map(|w| (Tone::Warning, w)));
                self.solution = Some((solution, false));
            }
            Err(e) => events.push((Tone::Error, format!("The solve failed: {e}"))),
        }
    }

    /// Carries out `c`; `true` when the pipeline's rig changed.
    pub fn command(
        &mut self,
        c: CalibCommand,
        p: &mut Pipeline,
        events: &mut Vec<(Tone, String)>,
    ) -> bool {
        match c {
            CalibCommand::StartOver => {
                self.session = Session::None;
                self.command(CalibCommand::Start, p, events)
            }
            CalibCommand::Start => {
                match std::mem::replace(&mut self.session, Session::None) {
                    Session::None => {
                        self.generation += 1;
                        // The previous session's solution goes (its rig stays applied).
                        self.solution = None;
                        self.session =
                            Session::Running(Box::new(Calibrator::new(CalibrateOptions {
                                wand: self.wand,
                                ..CalibrateOptions::default()
                            })));
                        events.push((Tone::Info, "Wand session started".to_owned()));
                    }
                    Session::Stopped(cal) => {
                        self.session = Session::Running(cal);
                        events.push((Tone::Info, "Wand session resumed".to_owned()));
                    }
                    running @ Session::Running(_) => self.session = running,
                }
                false
            }
            CalibCommand::Stop => {
                if let Session::Running(cal) = std::mem::replace(&mut self.session, Session::None) {
                    self.session = Session::Stopped(cal);
                    events.push((
                        Tone::Info,
                        "Wand session paused (its frames are kept)".to_owned(),
                    ));
                }
                false
            }
            CalibCommand::Solve => {
                self.solve(events);
                false
            }
            CalibCommand::CancelSolve => {
                if self.solving.take().is_some() {
                    events.push((
                        Tone::Info,
                        "Solve cancelled; the wand session keeps its frames".to_owned(),
                    ));
                }
                false
            }
            CalibCommand::Apply => {
                let Some((s, applied)) = &mut self.solution else {
                    events.push((
                        Tone::Warning,
                        "Nothing to apply: solve the rig first".to_owned(),
                    ));
                    return false;
                };
                *applied = true;
                p.set_rig(s.rig.clone());
                self.upkeep = upkeep(&s.rig, &self.opts);
                // The wand session is over: a new one starts from nothing.
                self.session = Session::None;
                events.push((
                    Tone::Success,
                    format!(
                        "Calibration applied: {} cameras, reprojection error {}",
                        fmt::count(s.rig.cameras.len() as u64),
                        fmt::px(s.report.ba.rms_px)
                    ),
                ));
                true
            }
            CalibCommand::Save(path) => {
                match p.rig().save(&path) {
                    Ok(()) => {
                        events.push((Tone::Success, format!("Rig saved to {}", path.display())));
                        self.save_error = None;
                        self.saved = Some(Saved {
                            path,
                            at: Some(SystemTime::now()),
                            rig: p.rig().clone(),
                        });
                    }
                    Err(e) => {
                        let why = save_error(&path, &e);
                        events.push((Tone::Error, format!("Rig not saved: {why}")));
                        self.save_error = Some(capitalise(&why));
                    }
                }
                false
            }
            CalibCommand::Refine => {
                let Some(u) = &mut self.upkeep else {
                    events.push((
                        Tone::Warning,
                        "Not refined: there is no calibration to refine".to_owned(),
                    ));
                    return false;
                };
                match u.refine() {
                    Ok((rig, r)) => {
                        let moved = r.moved_m.iter().copied().fold(0.0, f64::max);
                        let turned = r.turned_deg.iter().copied().fold(0.0, f64::max);
                        events.push((
                            Tone::Success,
                            format!(
                                "Refined on {} points at {} places: reprojection error of the \
                                 held-back markers {} before, {} after; cameras moved up to \
                                 {:.1} mm and {:.3}°",
                                fmt::count(r.points as u64),
                                fmt::count(r.positions as u64),
                                fmt::px(r.held_out_before_px),
                                fmt::px(r.held_out_after_px),
                                moved * 1e3,
                                turned
                            ),
                        ));
                        p.set_rig(rig);
                        true
                    }
                    Err(e) => {
                        events.push((Tone::Warning, format!("Not refined: {e}")));
                        false
                    }
                }
            }
        }
    }

    /// Starts solving a snapshot of the session on a thread of its own.
    fn solve(&mut self, events: &mut Vec<(Tone, String)>) {
        if self.solving.is_some() {
            events.push((Tone::Warning, "A solve is already running".to_owned()));
            return;
        }
        let (Session::Running(cal) | Session::Stopped(cal)) = &self.session else {
            events.push((
                Tone::Warning,
                "Nothing to solve: start a wand session first".to_owned(),
            ));
            return;
        };
        let frames = fmt::count(cal.session().frame_count() as u64);
        let mut snapshot = cal.clone();
        let (tx, rx) = mpsc::channel();
        let spawned = thread::Builder::new().name("solve".into()).spawn(move || {
            let result = snapshot.solve();
            let _ = tx.send((snapshot, result));
        });
        match spawned {
            Ok(_) => {
                self.solving = Some(Solving {
                    rx,
                    started: Instant::now(),
                    generation: self.generation,
                });
                events.push((
                    Tone::Info,
                    format!("Solving the rig from {frames} wand frames…"),
                ));
            }
            Err(e) => events.push((Tone::Error, format!("Cannot start the solve: {e}"))),
        }
    }

    /// The operator checked the camera with this MAC after a knock: the pipeline takes its
    /// bump counter as the new baseline, and the upkeep's verdict leaves "bumped" (its
    /// baseline learnt afresh).
    pub fn clear_bump(&mut self, mac: Mac, p: &mut Pipeline, events: &mut Vec<(Tone, String)>) {
        let board = p.clear_bump(mac);
        let camera = self.upkeep.as_mut().is_some_and(|u| u.clear_bump(mac));
        events.push(if board || camera {
            (Tone::Success, format!("camera {mac}: knock cleared"))
        } else {
            (
                Tone::Warning,
                format!("camera {mac} is not in the rig: nothing to clear"),
            )
        });
    }

    /// The calibration's figures into `v`; `rig` is the pipeline's.
    pub fn view(&self, rig: &Rig, v: &mut CalibView) {
        let cal = match &self.session {
            Session::Running(c) | Session::Stopped(c) => Some(c),
            Session::None => None,
        };
        v.session = cal.is_some();
        v.running = matches!(self.session, Session::Running(_));
        v.solving = self.solving.is_some();
        v.solve_started = self.solving.as_ref().map(|s| s.started);
        if let Some(cal) = cal {
            v.progress = Some(cal.progress());
            let s = cal.session();
            let cov = s.coverage();
            let (cols, rows) = cov.grid();
            v.coverage.clear();
            v.coverage.extend(
                s.cameras()
                    .iter()
                    .enumerate()
                    .map(|(c, setup)| CoverageView {
                        mac: setup.mac,
                        cols,
                        rows,
                        cells: cov.cells(c).to_vec(),
                    }),
            );
        } else {
            v.progress = None;
            v.coverage.clear();
        }
        v.solution = self.solution.as_ref().map(|(s, applied)| {
            let r = &s.report;
            SolutionView {
                frames: r.frames,
                selected: r.selected,
                rms_px: r.ba.rms_px,
                cameras: s
                    .rig
                    .cameras
                    .iter()
                    .zip(&r.ba.camera_rms_px)
                    .map(|(c, rms)| (c.mac, *rms))
                    .collect(),
                outliers: r.outliers,
                warnings: warnings(s).collect(),
                world: world(s),
                applied: *applied,
            }
        });
        v.drift = self.upkeep.as_ref().map_or_else(Vec::new, Upkeep::status);
        v.refine = self.upkeep.as_ref().map(|u| {
            let (places, needed) = u.positions();
            RefineProgress { places, needed }
        });
        v.drift_limit_px = self.opts.drift.limit_px;
        v.saved = self.saved.as_ref().map(|s| SavedRig {
            path: s.path.clone(),
            at: s.at,
            current: s.rig == *rig,
        });
        v.save_error.clone_from(&self.save_error);
    }
}

fn upkeep(rig: &Rig, opts: &UpkeepOptions) -> Option<Upkeep> {
    (!rig.cameras.is_empty()).then(|| Upkeep::new(rig.clone(), opts.clone()))
}

/// How the solution's world frame was set, or that there is none, for the operator.
fn world(s: &Solution) -> String {
    match &s.world {
        Ok(w) => match w.up {
            UpSource::Floor => format!(
                "Set from the wand on the floor{}",
                w.disagreement_deg.map_or(String::new(), |d| format!(
                    " (level with gravity within {d:.2}°)"
                ))
            ),
            UpSource::Gravity(n) => format!(
                "Set from the wand on the floor, up from {} cameras' accelerometers",
                fmt::count(n as u64)
            ),
        },
        Err(_) => {
            let reference = s.report.warnings.iter().find_map(|w| match w {
                SolveWarning::NoFloor { reference } => Some(*reference),
                SolveWarning::GravityDisagrees { .. } => None,
            });
            match reference {
                Some(m) => format!("No floor found: the rig keeps camera {m}'s own axes"),
                None => "No floor found: the rig keeps the first camera's own axes".to_owned(),
            }
        }
    }
}

/// The solve's warnings as sentences, but the missing floor ([`world`] tells it).
fn warnings(s: &Solution) -> impl Iterator<Item = String> + '_ {
    s.report
        .warnings
        .iter()
        .filter(|w| !matches!(w, SolveWarning::NoFloor { .. }))
        .map(|w| capitalise(&w.to_string()))
}

/// `text` with its first letter upper-case.
fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// Why saving the rig to `path` failed, in plain words (no system error code).
fn save_error(path: &Path, e: &calib_file::Error) -> String {
    let calib_file::Error::Io(e) = e else {
        return format!("the rig cannot be written: {e}");
    };
    let p = path.display();
    match e.kind() {
        io::ErrorKind::IsADirectory => format!("{p} is a folder: give a file name"),
        io::ErrorKind::NotFound => match path.parent().filter(|d| !d.as_os_str().is_empty()) {
            Some(d) => format!("the folder {} does not exist", d.display()),
            None => format!("{p} cannot be created"),
        },
        io::ErrorKind::NotADirectory => format!("a part of {p} is a file, not a folder"),
        io::ErrorKind::PermissionDenied => format!("no permission to write {p}"),
        io::ErrorKind::ReadOnlyFilesystem => format!("{p} is on a read-only disk"),
        io::ErrorKind::StorageFull => format!("the disk is full: {p} not written"),
        _ => {
            let cause = e.to_string();
            let cause = cause
                .rsplit_once(" (os error ")
                .map_or(cause.as_str(), |(message, _)| message);
            format!("cannot write {p}: {}", cause.to_lowercase())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_save_says_why_in_plain_words() {
        let dir = std::env::temp_dir();
        let why = |path: &Path| save_error(path, &Rig::default().save(path).expect_err("fails"));
        assert_eq!(
            why(&dir),
            format!("{} is a folder: give a file name", dir.display())
        );
        let missing = dir.join("espion-viewer-no-such-folder");
        assert_eq!(
            why(&missing.join("rig.toml")),
            format!("the folder {} does not exist", missing.display())
        );
    }
}
