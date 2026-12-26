//! Calibration from the pipeline: the wand session and the online upkeep.
//!
//! - [`Calibrator`]: a wand session fed with every frame set the pipeline closes (calibrated
//!   boards or not): each board's blobs go to `espion_calib`'s wand search, its dark frames
//!   teach it the ambient spots, its `State` gives its window and gravity. It shows its
//!   progress live (per camera the wands found, the image coverage, the reprojection RMS once
//!   solved), says when it has enough (the wand lay still on the floor, the images covered)
//!   and solves the rig, in the floor wand's world frame, for [`Pipeline::set_rig`].
//! - [`Upkeep`]: with a calibrated pipeline, every tracked point's blobs feed the drift
//!   monitor (per board its reprojection error against its baseline, and its bump counter)
//!   and a buffer of sightings for the extrinsics-only refinement.

use std::collections::VecDeque;

use espion_calib::{
    Camera, Intrinsics, Mac, Rig, Wand,
    camera::{LENS, LENS_F_PX},
    drift::{Drift, DriftOptions, Status},
    refine::{self, RefineError, RefineOptions, RefineReport, Sighting},
    session::{CameraSetup, FindStats, Session, Solution, SolveError, SolveOptions, Spot},
};
use espion_proto::cam::{Blob, CameraSettings, Readout, SUBPIXEL};
use nalgebra::{Point2, Vector3};

use crate::pipeline::{Pipeline, TrackedFrame};

/// The sensor's full array.
const SENSOR: (f64, f64) = (1280.0, 800.0);

/// The nominal intrinsics of a board streaming `camera`'s window: the measured lens, binned
/// or not, the principal point at the sensor's centre as the window sees it (the window
/// centred on the sensor unless its origin is given).
pub fn nominal_intrinsics(camera: &CameraSettings) -> Intrinsics {
    let bin = match camera.readout {
        Readout::Binned => 2.0,
        Readout::Crop => 1.0,
    };
    let (w, h) = (f64::from(camera.width), f64::from(camera.height));
    let (ox, oy) = camera.origin.map_or(
        ((SENSOR.0 - w * bin) / 2.0, (SENSOR.1 - h * bin) / 2.0),
        |o| (f64::from(o.x), f64::from(o.y)),
    );
    // Pixel centres at integer coordinates: a binned pixel i covers sensor pixels 2i, 2i + 1.
    let to_window = |c: f64| (c + 0.5) / bin - 0.5;
    Intrinsics {
        width: camera.width,
        height: camera.height,
        fx: LENS_F_PX / bin,
        fy: LENS_F_PX / bin,
        cx: to_window((SENSOR.0 - 1.0) / 2.0 - ox),
        cy: to_window((SENSOR.1 - 1.0) / 2.0 - oy),
        distortion: LENS,
    }
}

/// A blob's centre in pixels.
fn pixel(b: &Blob) -> Point2<f64> {
    let s = f64::from(SUBPIXEL);
    Point2::new(f64::from(b.x) / s, f64::from(b.y) / s)
}

/// A board's gravity in camera axes (µg as reported), if it has an accelerometer.
fn gravity(p: &Pipeline, board: usize) -> Option<Vector3<f64>> {
    p.boards()[board]
        .imu()
        .map(|i| Vector3::from(i.gravity_ug.map(f64::from)))
}

/// When the wand session has enough.
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrateOptions {
    /// The wand waved.
    pub wand: Wand,
    /// The solve's settings.
    pub solve: SolveOptions,
    /// Coverage grid per camera.
    pub cols: usize,
    pub rows: usize,
    /// Every camera's coverage must reach this fraction of its cells.
    pub min_coverage: f64,
    /// The wand must have lain still this long in two cameras or more, s (a little more than
    /// the world frame's 1 s, so the spell is whole).
    pub still_s: f64,
    /// Largest move of any wand marker from the spell's first frame, px.
    pub still_px: f64,
    /// Frames per second of `k`.
    pub frame_rate: f64,
}

impl Default for CalibrateOptions {
    fn default() -> Self {
        Self {
            wand: Wand::ESPION,
            solve: SolveOptions::default(),
            cols: 16,
            rows: 10,
            min_coverage: 0.6,
            still_s: 1.5,
            still_px: 0.5,
            frame_rate: 120.0,
        }
    }
}

/// One camera's progress.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraProgress {
    pub mac: Mac,
    /// The wand search's figures.
    pub stats: FindStats,
    /// Fraction of the image's cells the wand has visited.
    pub coverage: f64,
    /// Reprojection RMS of the frames since the last solve, px; `None` before a solve.
    pub rms_px: Option<f64>,
    /// How long the wand has been still in this camera, s.
    pub still_s: f64,
}

/// The session's progress.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub cameras: Vec<CameraProgress>,
    /// Frames with the wand in two cameras or more.
    pub frames: usize,
    /// The wand has lain still long enough in two cameras or more, now or earlier in the
    /// session (it stays so: the solve finds that spell among the session's frames).
    pub floor: bool,
    /// Every camera's coverage is enough.
    pub covered: bool,
    /// The coverage each camera needs, a fraction of its cells
    /// ([`CalibrateOptions::min_coverage`]).
    pub need_coverage: f64,
    /// How long the wand must lie still in two cameras, s ([`CalibrateOptions::still_s`]).
    pub need_still_s: f64,
}

impl Progress {
    /// Enough to solve.
    pub fn ready(&self) -> bool {
        self.floor && self.covered
    }
}

/// Where the wand last was in one camera.
#[derive(Debug, Clone, Copy)]
struct Still {
    /// The spell's first frame and the wand's pixels then.
    since_k: u64,
    anchor: [Point2<f64>; 4],
    /// The last frame that found it there.
    last_k: u64,
}

/// A wand session fed from the pipeline. A clone is a snapshot: it can be solved on another
/// thread while this one keeps capturing ([`Calibrator::adopt`] then takes its solution).
#[derive(Clone)]
pub struct Calibrator {
    opts: CalibrateOptions,
    session: Session,
    /// Session camera of each pipeline board.
    cameras: Vec<Option<usize>>,
    still: Vec<Option<Still>>,
    last_k: u64,
    spots: Vec<Spot>,
    /// The wand has lain still long enough in two cameras (latched).
    floor: bool,
}

impl Calibrator {
    pub fn new(opts: CalibrateOptions) -> Self {
        Self {
            session: Session::new(Vec::new(), opts.wand, opts.cols, opts.rows),
            opts,
            cameras: Vec::new(),
            still: Vec::new(),
            last_k: 0,
            spots: Vec::new(),
            floor: false,
        }
    }

    /// The wand session.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The session camera of pipeline board `board`, added on its first frame (its `State`
    /// is known by then: the pipeline drops a board's frames before it).
    fn camera(&mut self, p: &Pipeline, board: usize) -> Option<usize> {
        if self.cameras.len() <= board {
            self.cameras.resize(board + 1, None);
        }
        if self.cameras[board].is_none() {
            let b = &p.boards()[board];
            let state = b.state.as_ref()?;
            let c = self.session.add_camera(CameraSetup {
                mac: b.mac,
                nominal: nominal_intrinsics(&state.camera),
                gravity: gravity(p, board),
            });
            self.cameras[board] = Some(c);
            self.still.push(None);
        }
        self.cameras[board]
    }

    /// One frame set the pipeline closed.
    pub fn frame(&mut self, p: &Pipeline, f: &TrackedFrame) {
        let k = f.set.k;
        self.last_k = self.last_k.max(k);
        for bf in &f.set.frames {
            if !bf.locked {
                continue;
            }
            let Some(c) = self.camera(p, bf.board) else {
                continue;
            };
            self.session.set_gravity(c, gravity(p, bf.board));
            // Blobs the pipeline masked as ambient (from the board's dark frames) are left out.
            self.spots.clear();
            self.spots.extend(
                bf.blobs
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| bf.dark || !bf.ambient.get(i).copied().unwrap_or(false))
                    .map(|(_, b)| Spot {
                        centre: pixel(b),
                        width: f64::from(b.width) / f64::from(SUBPIXEL),
                        id: b.id,
                    }),
            );
            if bf.dark {
                self.session.add_dark(c, &self.spots);
                continue;
            }
            let Ok(found) = self.session.add(c, k, &self.spots) else {
                continue;
            };
            let (still_px, gap) = (self.opts.still_px, self.still_gap());
            match &mut self.still[c] {
                Some(s) if s.last_k + gap >= k => {
                    let mut moved = s.anchor.iter().zip(&found.pixels);
                    if moved.all(|(a, b)| (a - b).norm() <= still_px) {
                        s.last_k = k;
                    }
                }
                s => {
                    *s = Some(Still {
                        since_k: k,
                        anchor: found.pixels,
                        last_k: k,
                    });
                }
            }
        }
        self.session.close_frame(k);
        if !self.floor {
            self.floor = (0..self.still.len())
                .filter(|&c| self.still_s(c) >= self.opts.still_s)
                .count()
                >= 2;
        }
    }

    /// Frames without the wand in its place that don't end a spell: as long as the world frame's search
    /// allows between two of them.
    fn still_gap(&self) -> u64 {
        (self.opts.solve.world.max_gap_s * self.opts.frame_rate) as u64
    }

    /// How long the wand has been still in camera `c` up to the last frame, s.
    fn still_s(&self, c: usize) -> f64 {
        self.still[c]
            .filter(|s| s.last_k + self.still_gap() >= self.last_k)
            .map_or(0.0, |s| {
                (s.last_k - s.since_k) as f64 / self.opts.frame_rate
            })
    }

    /// The session's progress.
    pub fn progress(&self) -> Progress {
        let cov = self.session.coverage();
        let cameras: Vec<CameraProgress> = self
            .session
            .cameras()
            .iter()
            .enumerate()
            .map(|(c, setup)| CameraProgress {
                mac: setup.mac,
                stats: self.session.stats(c),
                coverage: cov.fraction(c),
                rms_px: cov.rms(c),
                still_s: self.still_s(c),
            })
            .collect();
        let floor = self.floor;
        let covered =
            cameras.len() >= 2 && cameras.iter().all(|c| c.coverage >= self.opts.min_coverage);
        Progress {
            frames: self.session.frame_count(),
            cameras,
            floor,
            need_coverage: self.opts.min_coverage,
            need_still_s: self.opts.still_s,
            covered,
        }
    }

    /// Solves the rig from the frames so far. The live RMS then follows this solution.
    pub fn solve(&mut self) -> Result<Solution, SolveError> {
        self.session.solve(&self.opts.solve)
    }

    /// The live RMS follows the solution of `solved`, a clone of this calibrator that was
    /// solved while this one went on capturing.
    pub fn adopt(&mut self, solved: &Calibrator) {
        self.session.adopt(&solved.session);
    }
}

/// Frames between two counts of the upkeep's distinct places ([`Upkeep::positions`]): half a
/// second at 120 Hz.
pub const POSITIONS_EVERY: u32 = 60;

/// How the upkeep runs.
#[derive(Debug, Clone, PartialEq)]
pub struct UpkeepOptions {
    pub drift: DriftOptions,
    /// Reprojection errors per camera that set its baseline after a (re)calibration.
    pub baseline_errors: u32,
    /// Most points kept for the refinement (the oldest dropped).
    pub max_points: usize,
    pub refine: RefineOptions,
}

impl Default for UpkeepOptions {
    fn default() -> Self {
        Self {
            drift: DriftOptions::default(),
            baseline_errors: 500,
            max_points: 3000,
            refine: RefineOptions::default(),
        }
    }
}

/// One board's drift, for the health panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoardDrift {
    pub mac: Mac,
    pub status: Status,
    /// Its reprojection error's RMS, px (smoothed), and its baseline (`None` while it is being
    /// learnt).
    pub rms_px: f64,
    pub baseline_px: Option<f64>,
}

/// One camera's baseline as it is learnt.
#[derive(Debug, Clone, Copy, Default)]
struct Baseline {
    sum_sq: f64,
    n: u32,
    done: Option<f64>,
}

/// The online upkeep of a calibrated rig.
pub struct Upkeep {
    opts: UpkeepOptions,
    rig: Rig,
    drift: Drift,
    baselines: Vec<Baseline>,
    /// Rig camera of each pipeline board.
    cameras: Vec<Option<usize>>,
    /// Each kept point's sightings (rig camera, pixel).
    points: VecDeque<Vec<(usize, Point2<f64>)>>,
    /// Distinct places of the points kept, counted every [`POSITIONS_EVERY`] frames.
    positions: usize,
    frames_since_count: u32,
}

impl Upkeep {
    /// The upkeep of `rig`, the pipeline's calibration.
    pub fn new(rig: Rig, opts: UpkeepOptions) -> Self {
        let n = rig.cameras.len();
        Self {
            drift: Drift::new(&vec![0.0; n], opts.drift),
            baselines: vec![Baseline::default(); n],
            opts,
            rig,
            cameras: Vec::new(),
            points: VecDeque::new(),
            positions: 0,
            frames_since_count: 0,
        }
    }

    pub fn rig(&self) -> &Rig {
        &self.rig
    }

    pub fn options(&self) -> &UpkeepOptions {
        &self.opts
    }

    /// The operator checked the camera with this MAC after a knock: its verdict leaves
    /// [`Status::Bumped`] and its baseline is learnt afresh (the knock may have moved it a
    /// little). `false` when the rig has no such camera.
    pub fn clear_bump(&mut self, mac: Mac) -> bool {
        let Some(c) = self.rig.cameras.iter().position(|cam| cam.mac == mac) else {
            return false;
        };
        self.baselines[c] = Baseline::default();
        self.drift.rebaseline(c, 0.0);
        true
    }

    fn camera(&mut self, p: &Pipeline, board: usize) -> Option<usize> {
        if self.cameras.len() <= board {
            self.cameras.resize(board + 1, None);
        }
        if self.cameras[board].is_none() {
            let mac = p.boards()[board].mac;
            self.cameras[board] = self.rig.cameras.iter().position(|c| c.mac == mac);
        }
        self.cameras[board]
    }

    /// One tracked frame of the calibrated pipeline.
    pub fn frame(&mut self, p: &Pipeline, f: &TrackedFrame) {
        for board in 0..p.boards().len() {
            let Some(c) = self.camera(p, board) else {
                continue;
            };
            if let Some(imu) = p.boards()[board].imu() {
                self.drift.bumps(c, imu.bumps);
            }
        }
        for point in &f.points {
            if point.views.len() < 2 {
                continue;
            }
            let mut sights = Vec::with_capacity(point.views.len());
            for (v, &r) in point.views.iter().zip(&point.residuals) {
                let Some(c) = self.camera(p, v.board) else {
                    continue;
                };
                let Some(blob) = f
                    .set
                    .frames
                    .iter()
                    .find(|bf| bf.board == v.board)
                    .and_then(|bf| bf.blobs.get(v.blob))
                else {
                    continue;
                };
                sights.push((c, pixel(blob)));
                let b = &mut self.baselines[c];
                match b.done {
                    Some(_) => {
                        self.drift.observe(c, r);
                    }
                    None => {
                        b.sum_sq += r * r;
                        b.n += 1;
                        if b.n >= self.opts.baseline_errors {
                            let base = (b.sum_sq / f64::from(b.n)).sqrt();
                            b.done = Some(base);
                            self.drift.rebaseline(c, base);
                        }
                    }
                }
            }
            if sights.len() >= 2 {
                if self.points.len() == self.opts.max_points {
                    self.points.pop_front();
                }
                self.points.push_back(sights);
            }
        }
        self.frames_since_count += 1;
        if self.frames_since_count >= POSITIONS_EVERY {
            self.frames_since_count = 0;
            self.positions = refine::positions(
                &self.rig.cameras,
                &self.sightings(),
                self.opts.refine.voxel_m,
            );
        }
    }

    /// The distinct places the markers kept for a refinement were at (as of the last count,
    /// at most [`POSITIONS_EVERY`] frames ago), and how many a refinement needs.
    pub fn positions(&self) -> (usize, usize) {
        (self.positions, self.opts.refine.min_positions)
    }

    /// The points kept, as the refinement takes them.
    fn sightings(&self) -> Vec<Sighting> {
        self.points
            .iter()
            .enumerate()
            .flat_map(|(point, s)| {
                s.iter().map(move |&(camera, pixel)| Sighting {
                    point,
                    camera,
                    pixel,
                })
            })
            .collect()
    }

    /// Every rig camera's drift.
    pub fn status(&self) -> Vec<BoardDrift> {
        self.rig
            .cameras
            .iter()
            .enumerate()
            .map(|(c, cam)| BoardDrift {
                mac: cam.mac,
                status: self.drift.status(c),
                rms_px: self.drift.rms(c),
                baseline_px: self.baselines[c].done,
            })
            .collect()
    }

    /// Refines the extrinsics from the points kept: the new rig (for [`Pipeline::set_rig`])
    /// and what moved; then the points are dropped, the baselines learnt again and the flags
    /// cleared. Refused, with the reason, when the points don't support it (too few distinct
    /// places, in a plane, a camera that saw too few, or no gain on held-back points; see
    /// [`espion_calib::refine`]): the rig and the points are kept as they were.
    pub fn refine(&mut self) -> Result<(Rig, RefineReport), RefineError> {
        let sightings = self.sightings();
        let mut cameras: Vec<Camera> = self.rig.cameras.clone();
        let report = refine::refine(&mut cameras, &sightings, &self.opts.refine)?;
        // `refine` only returns a rig whose held-back error dropped.
        self.rig = Rig { cameras };
        self.points.clear();
        self.positions = 0;
        self.baselines
            .iter_mut()
            .for_each(|b| *b = Baseline::default());
        let n = self.rig.cameras.len();
        self.drift = Drift::new(&vec![0.0; n], self.opts.drift);
        Ok((self.rig.clone(), report))
    }
}

#[cfg(test)]
mod tests {
    use espion_proto::cam::{Format, Origin, TestPattern};

    use super::*;

    fn settings(
        width: u16,
        height: u16,
        readout: Readout,
        origin: Option<Origin>,
    ) -> CameraSettings {
        CameraSettings {
            format: Format::Raw8,
            width,
            height,
            readout,
            origin,
            rate_mhz: 0,
            tolerance_mhz: 0,
            exposure_lines: 0,
            gain_sixteenths: 0,
            test_pattern: TestPattern::Off,
            auto_exposure: false,
        }
    }

    #[test]
    fn the_nominal_lens_follows_the_window() {
        let b = nominal_intrinsics(&settings(640, 400, Readout::Binned, None));
        assert_eq!((b.fx, b.cx, b.cy), (LENS_F_PX / 2.0, 319.5, 199.5));
        let f = nominal_intrinsics(&settings(1280, 800, Readout::Crop, None));
        assert_eq!((f.fx, f.cx, f.cy), (LENS_F_PX, 639.5, 399.5));
        let c = nominal_intrinsics(&settings(
            640,
            400,
            Readout::Crop,
            Some(Origin { x: 0, y: 0 }),
        ));
        assert_eq!((c.cx, c.cy), (639.5, 399.5));
    }
}
