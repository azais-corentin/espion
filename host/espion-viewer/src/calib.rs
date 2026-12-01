//! The calibration on the pipeline's thread: the wand session (a [`Calibrator`] fed with
//! every frame set while it runs, solved on a thread of its own so the pipeline keeps up), the
//! solution's report, its application to the pipeline, and with a calibrated pipeline the
//! upkeep (each camera's drift and bump, the extrinsics' refinement).

use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use espion_calib::{
    Mac, Rig,
    session::{Solution, SolveError},
};
use espion_server::{
    calibrate::{BoardDrift, CalibrateOptions, Calibrator, Progress, Upkeep, UpkeepOptions},
    pipeline::{Pipeline, TrackedFrame},
};

/// What the window asks of the calibration.
#[derive(Debug, Clone, PartialEq)]
pub enum CalibCommand {
    /// Starts a wand session, or resumes the stopped one.
    Start,
    /// Stops feeding the wand session (its frames are kept).
    Stop,
    /// Solves the rig from the session's frames, ready or not.
    Solve,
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
    pub warnings: Vec<String>,
    /// The world frame: how it was set, or why there is none.
    pub world: String,
    /// The pipeline runs on it.
    pub applied: bool,
}

/// The calibration as the window shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CalibView {
    /// A wand session exists (running, stopped or solving).
    pub session: bool,
    pub running: bool,
    pub solving: bool,
    pub progress: Option<Progress>,
    pub coverage: Vec<CoverageView>,
    pub solution: Option<SolutionView>,
    /// The upkeep's figures per calibrated camera (empty without a calibration).
    pub drift: Vec<BoardDrift>,
    /// The last action's outcome (saved, refined, failed).
    pub note: Option<String>,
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

type Solved = (Box<Calibrator>, Result<Solution, SolveError>);

enum Session {
    None,
    Running(Box<Calibrator>),
    Stopped(Box<Calibrator>),
    Solving(Receiver<Solved>),
}

pub struct Calibration {
    session: Session,
    solution: Option<(Solution, bool)>,
    upkeep: Option<Upkeep>,
    note: Option<String>,
}

impl Calibration {
    /// The calibration of a pipeline on `rig`: the upkeep runs from the start if it has
    /// cameras.
    pub fn new(rig: &Rig) -> Self {
        Self {
            session: Session::None,
            solution: None,
            upkeep: upkeep(rig),
            note: None,
        }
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

    /// Takes a finished solve.
    pub fn poll(&mut self) {
        let Session::Solving(rx) = &self.session else {
            return;
        };
        match rx.try_recv() {
            Ok((cal, result)) => {
                self.session = Session::Stopped(cal);
                match result {
                    Ok(s) => {
                        self.note = Some(format!(
                            "Solved: reprojection RMS {:.3} px",
                            s.report.ba.rms_px
                        ));
                        self.solution = Some((s, false));
                    }
                    Err(e) => self.note = Some(format!("The solve failed: {e}")),
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.session = Session::None;
                self.note = Some("The solve stopped (its thread failed)".to_owned());
            }
        }
    }

    /// Carries out `c`; `true` when the pipeline's rig changed.
    pub fn command(&mut self, c: CalibCommand, p: &mut Pipeline) -> bool {
        match c {
            CalibCommand::Start => {
                self.session = match std::mem::replace(&mut self.session, Session::None) {
                    Session::None => {
                        Session::Running(Box::new(Calibrator::new(CalibrateOptions::default())))
                    }
                    Session::Stopped(cal) | Session::Running(cal) => Session::Running(cal),
                    solving @ Session::Solving(_) => solving,
                };
                false
            }
            CalibCommand::Stop => {
                if let Session::Running(cal) = std::mem::replace(&mut self.session, Session::None) {
                    self.session = Session::Stopped(cal);
                }
                false
            }
            CalibCommand::Solve => {
                let cal = match std::mem::replace(&mut self.session, Session::None) {
                    Session::Running(cal) | Session::Stopped(cal) => cal,
                    other => {
                        self.session = other;
                        return false;
                    }
                };
                let (tx, rx) = mpsc::channel();
                let spawned = thread::Builder::new().name("solve".into()).spawn(move || {
                    let mut cal = cal;
                    let result = cal.solve();
                    let _ = tx.send((cal, result));
                });
                match spawned {
                    Ok(_) => {
                        self.session = Session::Solving(rx);
                        self.note = Some("Solving…".to_owned());
                    }
                    Err(e) => self.note = Some(format!("Cannot start the solve: {e}")),
                }
                false
            }
            CalibCommand::Apply => {
                let Some((s, applied)) = &mut self.solution else {
                    return false;
                };
                *applied = true;
                p.set_rig(s.rig.clone());
                self.upkeep = upkeep(&s.rig);
                // The wand session is over: a new one starts from nothing.
                if !matches!(self.session, Session::Solving(_)) {
                    self.session = Session::None;
                }
                self.note = Some("Calibration applied".to_owned());
                true
            }
            CalibCommand::Save(path) => {
                self.note = Some(match p.rig().save(&path) {
                    Ok(()) => format!("Rig saved to {}", path.display()),
                    Err(e) => format!("Saving {} failed: {e}", path.display()),
                });
                false
            }
            CalibCommand::Refine => {
                let Some(u) = &mut self.upkeep else {
                    return false;
                };
                match u.refine() {
                    Ok((rig, r)) => {
                        let moved = r.moved_m.iter().copied().fold(0.0, f64::max);
                        let turned = r.turned_deg.iter().copied().fold(0.0, f64::max);
                        self.note = Some(format!(
                            "Refined on {} points at {} places: held-out error {:.3} px before, \
                             {:.3} px after; cameras moved up to {:.1} mm and {:.3}°",
                            r.points,
                            r.positions,
                            r.held_out_before_px,
                            r.held_out_after_px,
                            moved * 1e3,
                            turned
                        ));
                        p.set_rig(rig);
                        true
                    }
                    Err(e) => {
                        self.note = Some(format!("Not refined: {e}"));
                        false
                    }
                }
            }
        }
    }

    /// The calibration's figures into `v`.
    pub fn view(&self, v: &mut CalibView) {
        let cal = match &self.session {
            Session::Running(c) | Session::Stopped(c) => Some(c),
            Session::None | Session::Solving(_) => None,
        };
        v.session = !matches!(self.session, Session::None);
        v.running = matches!(self.session, Session::Running(_));
        v.solving = matches!(self.session, Session::Solving(_));
        // While it solves, the last figures stay.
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
        } else if !v.solving {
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
                warnings: r.warnings.iter().map(ToString::to_string).collect(),
                world: match &s.world {
                    Ok(w) => format!(
                        "floor wand (up from {:?}{})",
                        w.up,
                        w.disagreement_deg
                            .map_or(String::new(), |d| format!(", gravity off by {d:.2}°"))
                    ),
                    Err(e) => format!("camera 0's frame: {e}"),
                },
                applied: *applied,
            }
        });
        v.drift = self.upkeep.as_ref().map_or_else(Vec::new, Upkeep::status);
        v.note.clone_from(&self.note);
    }
}

fn upkeep(rig: &Rig) -> Option<Upkeep> {
    (!rig.cameras.is_empty()).then(|| Upkeep::new(rig.clone(), UpkeepOptions::default()))
}
