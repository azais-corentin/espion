//! The ground truth of a simulated session beside the pipeline: from the embedded simulation
//! ([`LiveSim`]) or from a truth file with a replay. Each tracked frame's true markers are
//! put in the rig's world frame and scored against the markers ([`Scorer`]); the newest
//! frame's true markers and the true cameras go to the 3D view.
//!
//! The truth is in the room's frame. A rig solved from a wand session is in the floor wand's
//! frame (origin at the floor below the wand's origin marker, x along its bar); a rig given
//! as the truth's is in the room's. The truth is shown in whichever of the two the rig's
//! cameras fit.

use espion_calib::{Mac, Rig, Wand};
use espion_server::{
    pipeline::{Pipeline, TrackedFrame},
    score::{Scorer, TruthMarker, truth_markers},
};
use espion_sim::sim::{
    live::LiveSim,
    scene::{self, MarkerId},
    truth::{TrueCamera, Truth, TruthFrame},
};
use nalgebra::{Isometry3, Point3, Vector3};

use crate::worker::Tone;

/// What the window asks of the simulation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SimCommand {
    /// Knocks the camera of board `i` (an index into [`TruthView::boards`]) by 1° and 5 mm.
    Bump(usize),
    /// The grandmaster drops out for this long, s.
    Failover(f64),
    /// The simulated wand's session starts over now: waved over every camera, laid down on
    /// the floor, left there.
    RestartWand,
    /// Every displaced camera back to its true pose.
    ResetBumps,
}

/// Where the simulated wand is in its session.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WandPhase {
    /// Waved through the room; this many seconds of waving left.
    Waving { left_s: f64 },
    /// Being laid down on the floor; this many seconds left.
    Laying { left_s: f64 },
    /// Lying still on the floor, for good.
    Resting,
}

/// Where the truth comes from.
pub enum Source {
    /// The embedded simulation.
    Live(LiveSim),
    /// A truth file, its frames in `k` order.
    File(Box<Truth>),
}

/// One true marker as the 3D view shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct TrueMark {
    /// The scorer's ID: free marker `i` is `i`, the wand's markers 10 000 + their label.
    pub id: u32,
    pub label: String,
    /// In the rig's world frame.
    pub pos: Point3<f64>,
}

/// The score so far, as the window shows it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScoreView {
    pub frames: u64,
    pub visible: u64,
    pub matched: u64,
    pub misses: u64,
    pub ghosts: u64,
    pub id_switches: u64,
    pub rms_mm: f64,
}

/// The truth as the window shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct TruthView {
    /// The newest frame's `k` and its true markers.
    pub k: Option<u64>,
    pub markers: Vec<TrueMark>,
    /// The true cameras now, in the rig's world frame.
    pub rig: Rig,
    /// The frame the truth is drawn in: "room" or "floor wand".
    pub frame: &'static str,
    /// Scored since the rig was last set; `None` while the pipeline has no calibration.
    pub score: Option<ScoreView>,
    /// The simulation's boards, in its order (empty for a truth file).
    pub boards: Vec<Mac>,
    /// The simulated wand's phase now (`None` without a wand, or with a truth file).
    pub wand: Option<WandPhase>,
    /// A grandmaster outage running: the seconds left (`None` with a truth file).
    pub outage_left_s: Option<f64>,
    /// The cameras the simulation has displaced since its start or the last
    /// [`SimCommand::ResetBumps`].
    pub bumped: Vec<Mac>,
}

pub struct TruthTrack {
    source: Source,
    /// The floor wand's world from the room's, when the scenario lays the wand down.
    wand_from_room: Option<Isometry3<f64>>,
    scorer: Scorer,
    /// Sum of the squared errors and their count, over the scorer's errors so far.
    errors: (f64, usize),
    view: TruthView,
}

/// Room labels of the wand's markers, by label index.
const WAND_LABELS: [&str; 4] = ["LONG", "ORIGIN", "SHORT", "SIDE"];

impl TruthTrack {
    pub fn new(source: Source) -> Self {
        let (floor, boards) = match &source {
            Source::Live(sim) => (
                sim.truth().wand_floor,
                sim.macs().iter().map(|m| Mac(*m)).collect(),
            ),
            Source::File(t) => (t.wand_floor, Vec::new()),
        };
        let wand_from_room = floor.map(|pose| {
            let floor: Isometry3<f64> = pose.into();
            // The world's origin is on the floor, a sphere's radius below the origin marker.
            let room_from_wand = Isometry3::from_parts(
                (floor.translation.vector - Vector3::z() * Wand::ESPION.diameter / 2.0).into(),
                floor.rotation,
            );
            room_from_wand.inverse()
        });
        Self {
            source,
            wand_from_room,
            scorer: Scorer::default(),
            errors: (0.0, 0),
            view: TruthView {
                k: None,
                markers: Vec::new(),
                rig: Rig::default(),
                frame: "room",
                score: None,
                boards,
                wand: None,
                outage_left_s: None,
                bumped: Vec::new(),
            },
        }
    }

    /// The truth is the embedded simulation's (its controls work).
    pub fn simulated(&self) -> bool {
        matches!(self.source, Source::Live(_))
    }

    /// Carries out `c` on the embedded simulation (refused with a truth file); its outcome
    /// into `events`.
    pub fn command(&mut self, c: SimCommand, events: &mut Vec<(Tone, String)>) {
        let Source::Live(sim) = &self.source else {
            events.push((
                Tone::Warning,
                "The simulation's controls need the embedded simulation (--sim)".to_owned(),
            ));
            return;
        };
        let name = |i: usize| self.view.boards.get(i).copied();
        events.push(match c {
            SimCommand::Bump(i) => match (name(i), sim.bump(i)) {
                (Some(mac), Ok(())) => (
                    Tone::Warning,
                    format!("Camera {mac} bumped: turned 1° and moved 5 mm"),
                ),
                (_, Err(_)) | (None, _) => (
                    Tone::Error,
                    "Cannot bump: the simulation has no such camera".to_owned(),
                ),
            },
            SimCommand::Failover(s) => {
                sim.failover(s);
                (
                    Tone::Warning,
                    format!("Grandmaster failover: its link is down for {s:.1} s"),
                )
            }
            SimCommand::RestartWand => {
                if sim.restart_wand() {
                    let wave = sim
                        .wand_phase()
                        .map_or(String::new(), |(_, left)| format!(" for {left:.0} s"));
                    (
                        Tone::Info,
                        format!(
                            "Simulated wand picked up: waved{wave}, then laid down on the floor"
                        ),
                    )
                } else {
                    (
                        Tone::Warning,
                        "The simulation has no wand: its scenario has no wand session".to_owned(),
                    )
                }
            }
            SimCommand::ResetBumps => {
                let displaced: Vec<String> = sim
                    .displaced()
                    .into_iter()
                    .filter_map(|b| name(b).map(|m| m.to_string()))
                    .collect();
                sim.reset_bumps();
                if displaced.is_empty() {
                    (Tone::Info, "No camera was displaced".to_owned())
                } else {
                    (
                        Tone::Success,
                        format!("Back in place: camera {}", displaced.join(", camera ")),
                    )
                }
            }
        });
    }

    /// The simulation's state now (wand, outage, displaced cameras) into the view.
    pub fn refresh(&mut self) {
        let Source::Live(sim) = &self.source else {
            return;
        };
        let v = &mut self.view;
        v.wand = sim.wand_phase().map(|(phase, left_s)| match phase {
            scene::WandPhase::Wave => WandPhase::Waving { left_s },
            scene::WandPhase::Place => WandPhase::Laying { left_s },
            scene::WandPhase::Floor => WandPhase::Resting,
        });
        v.outage_left_s = sim.outage_left_s();
        v.bumped.clear();
        v.bumped.extend(
            sim.displaced()
                .into_iter()
                .filter_map(|b| v.boards.get(b).copied()),
        );
    }

    /// The scores start over (a new calibration, a replay from elsewhere, or asked for).
    pub fn reset_score(&mut self) {
        self.scorer = Scorer::default();
        self.errors = (0.0, 0);
        if let Some(s) = &mut self.view.score {
            *s = ScoreView::default();
        }
    }

    /// The truth of frame `k`.
    fn truth_frame(&self, k: u64) -> Option<TruthFrame> {
        match &self.source {
            Source::Live(sim) => sim.truth_frame(k),
            Source::File(t) => t
                .frames
                .binary_search_by_key(&k, |f| f.k)
                .ok()
                .map(|i| t.frames[i].clone()),
        }
    }

    /// The true rig at frame `f`'s time.
    fn true_rig(&self, f: &TruthFrame) -> Rig {
        match &self.source {
            Source::Live(sim) => sim.rig(),
            Source::File(t) => t.rig_at(f.capture_ns as f64 * 1e-9),
        }
    }

    /// One tracked frame: its truth in the rig's frame, scored against its markers.
    pub fn frame(&mut self, p: &Pipeline, f: &TrackedFrame) {
        let Some(tf) = self.truth_frame(f.set.k) else {
            return;
        };
        let true_rig = self.true_rig(&tf);
        if let Source::File(truth) = &self.source {
            self.view.bumped = displaced(&truth.rig, &true_rig);
        }
        let (t, frame) = align(&true_rig, p.rig(), self.wand_from_room);
        let calibrated = p.rig().cameras.len() >= 2;
        if calibrated {
            let truth: Vec<TruthMarker> = truth_markers(&tf)
                .into_iter()
                .map(|m| TruthMarker {
                    pos: t * m.pos,
                    ..m
                })
                .collect();
            self.scorer.frame(&truth, &f.markers);
            let errors = &self.scorer.score().errors;
            for e in &errors[self.errors.1..] {
                self.errors.0 += e * e;
            }
            self.errors.1 = errors.len();
        }
        let v = &mut self.view;
        v.k = Some(tf.k);
        v.frame = frame;
        v.markers.clear();
        v.markers.extend(tf.markers.iter().map(|m| {
            let (id, label) = match m.id {
                MarkerId::Free(i) => (u32::from(i), format!("marker {i}")),
                MarkerId::Wand(l) => (
                    10_000 + u32::from(l),
                    format!(
                        "wand {}",
                        WAND_LABELS.get(usize::from(l)).copied().unwrap_or("?")
                    ),
                ),
            };
            TrueMark {
                id,
                label,
                pos: t * Point3::from(m.position),
            }
        }));
        v.rig = Rig {
            cameras: true_rig
                .cameras
                .into_iter()
                .map(|mut c| {
                    c.pose = t * c.pose;
                    c
                })
                .collect(),
        };
        v.score = calibrated.then(|| {
            let s = self.scorer.score();
            ScoreView {
                frames: s.frames,
                visible: s.visible,
                matched: s.matched,
                misses: s.misses,
                ghosts: s.ghosts,
                id_switches: s.id_switches,
                rms_mm: (self.errors.0 / self.errors.1.max(1) as f64).sqrt() * 1e3,
            }
        });
    }

    pub fn view(&self) -> &TruthView {
        &self.view
    }
}

/// The cameras of `now` off their pose in `start` (by more than a micrometre or a
/// microradian).
fn displaced(start: &[TrueCamera], now: &Rig) -> Vec<Mac> {
    start
        .iter()
        .filter_map(|c| {
            let n = now.camera(c.mac)?;
            let p: Isometry3<f64> = c.pose.into();
            let moved = (n.pose.translation.vector - p.translation.vector).norm() > 1e-6
                || n.pose.rotation.angle_to(&p.rotation) > 1e-6;
            moved.then_some(c.mac)
        })
        .collect()
}

/// The transform from the truth's room frame to `rig`'s world frame, and its name: the room's
/// own or the floor wand's, whichever puts the true cameras nearer `rig`'s (the room's when
/// `rig` has none of them).
pub fn align(
    truth: &Rig,
    rig: &Rig,
    wand_from_room: Option<Isometry3<f64>>,
) -> (Isometry3<f64>, &'static str) {
    let misfit = |t: &Isometry3<f64>| {
        let (sum, n) = truth
            .cameras
            .iter()
            .filter_map(|c| Some((t * c.centre() - rig.camera(c.mac)?.centre()).norm()))
            .fold((0.0, 0), |(s, n), d| (s + d, n + 1));
        (n > 0).then(|| sum / f64::from(n))
    };
    let room = (Isometry3::identity(), "room");
    let Some(w) = wand_from_room else {
        return room;
    };
    match (misfit(&room.0), misfit(&w)) {
        (Some(r), Some(f)) if f < r => (w, "floor wand"),
        _ => room,
    }
}

#[cfg(test)]
mod tests {
    use espion_calib::{Camera, Intrinsics};
    use nalgebra::{Translation3, UnitQuaternion};

    use super::*;

    fn rig(t: &Isometry3<f64>) -> Rig {
        let cam = |i: u8, x: f64, y: f64| Camera {
            mac: Mac([2, 0, 0, 0, 0, i]),
            intrinsics: Intrinsics::pinhole(640, 400, 489.5),
            pose: t * Isometry3::from_parts(
                Translation3::new(x, y, 2.4),
                UnitQuaternion::from_euler_angles(0.3, -0.2, f64::from(i)),
            ),
        };
        Rig {
            cameras: vec![cam(1, -1.9, -1.9), cam(2, 1.9, -1.9), cam(3, 0.0, 1.9)],
        }
    }

    #[test]
    fn the_truth_goes_into_the_frame_the_rig_fits() {
        let wand = Isometry3::from_parts(
            Translation3::new(-0.6, 0.6, -0.007),
            UnitQuaternion::from_euler_angles(0.0, 0.0, 0.4),
        );
        let truth = rig(&Isometry3::identity());
        // A rig in the room's frame: as is.
        let (t, name) = align(&truth, &truth, Some(wand));
        assert_eq!((t, name), (Isometry3::identity(), "room"));
        // A solved rig (in the floor wand's frame, a few mm off): moved into it.
        let mut solved = rig(&wand);
        solved.cameras[0].pose.translation.vector.x += 0.004;
        let (t, name) = align(&truth, &solved, Some(wand));
        assert_eq!(name, "floor wand");
        let c = &truth.cameras[1];
        let moved = t * c.centre();
        assert!((moved - solved.camera(c.mac).unwrap().centre()).norm() < 1e-9);
        // No calibration, or no wand in the scenario: the room.
        assert_eq!(align(&truth, &Rig::default(), Some(wand)).1, "room");
        assert_eq!(align(&truth, &solved, None).1, "room");
    }
}
