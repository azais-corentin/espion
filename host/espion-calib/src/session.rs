//! A wand session: per camera (by its board's MAC) the nominal intrinsics to start from and its
//! gravity in camera axes; per frame `k` the blobs each camera saw. The session finds the
//! wand in each camera's blobs as they come ([`crate::wand2d`]), keeps the labelled views and
//! the image coverage, and solves the rig from them: frame selection, the first estimate
//! (with a focal-length sweep), the bundle adjustment with outlier rejection, and the world
//! frame.

use std::collections::BTreeMap;

use nalgebra::{Isometry3, Point2, Vector2, Vector3};

use crate::{
    ba::{self, BaCamera, BaOptions, BaReport, BaView, Fixed},
    camera::{Camera, Intrinsics, Mac},
    coverage::Coverage,
    file::Rig,
    init::{self, InitError, InitOptions, median, wand_pose},
    select::{SelectOptions, select},
    wand::Wand,
    wand2d::{Found, Gates, Reject, WandFinder},
    world::{self, World, WorldError, WorldOptions},
};

/// One blob of a camera's frame, decoded from the board's report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    /// Pixel centre (pixel centres at integer coordinates).
    pub centre: Point2<f64>,
    /// Spot width (standard deviation), pixels.
    pub width: f64,
    /// The board's ID of the blob (0: none).
    pub id: u32,
}

/// A camera of the session.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraSetup {
    pub mac: Mac,
    /// The intrinsics to start from (the lens's nominal ones).
    pub nominal: Intrinsics,
    /// Gravity in camera axes, pointing down (any length); `None` without an accelerometer.
    pub gravity: Option<Vector3<f64>>,
}

/// The wand as one camera saw it in one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// The camera's index in the session.
    pub camera: usize,
    /// The markers' pixel centres in label order ([`crate::Wand::LONG`] ..
    /// [`crate::Wand::SIDE`]).
    pub pixels: [Point2<f64>; 4],
}

/// One frame of the session: every camera's view of the wand.
#[derive(Debug, Clone, PartialEq)]
pub struct WandFrame {
    /// The frame number (`T(k)`).
    pub k: u64,
    pub views: Vec<View>,
}

/// How a camera's wand search went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FindStats {
    /// Frames given.
    pub frames: u64,
    /// Wands found, and of those labelled from the remembered IDs.
    pub found: u64,
    pub by_ids: u64,
    /// Rejections: fewer than four blobs, too many blobs, no wand, ambiguous.
    pub too_few: u64,
    pub too_many: u64,
    pub no_wand: u64,
    pub ambiguous: u64,
    /// Wands with a marker at the window's edge, not kept.
    pub edge: u64,
}

/// Most ambient spots remembered per camera.
const MAX_AMBIENT: usize = 64;
/// A blob this close to an ambient spot (pixels) is taken for it.
const AMBIENT_PX: f64 = 2.0;
/// A wand marker this close to the window's edge (pixels) has its spot cut.
pub const EDGE_PX: f64 = 2.0;

/// A camera this close to the floor found, metres, stands on it: neither above nor below.
const FLOOR_M: f64 = 0.1;

/// The solve's settings.
#[derive(Debug, Clone, PartialEq)]
pub struct SolveOptions {
    pub select: SelectOptions,
    pub init: InitOptions,
    /// Focal lengths tried for the first estimate, as multiples of the nominal one; the one
    /// with the smallest reprojection error starts the bundle adjustment.
    pub focal_scales: Vec<f64>,
    /// Intrinsics held in the final adjustment: by default k4, at the nominal lens's. The cameras'
    /// k4 are alike, and k1 to k3 take up the difference (README, "The lens"); free, a corner the wand
    /// did not reach can end 1 px off. k3 needs the wand in the image's corners too, but held it
    /// leaves its whole effect there (1.5 px for 0.02).
    pub fixed: Fixed,
    /// Views whose worst marker error exceeds this many robust standard deviations (and
    /// [`SolveOptions::outlier_floor_px`]) are dropped.
    pub outlier_sigmas: f64,
    pub outlier_floor_px: f64,
    pub world: WorldOptions,
    /// Largest gravity/floor disagreement taken without a warning, degrees.
    pub max_disagreement_deg: f64,
}

impl Default for SolveOptions {
    fn default() -> Self {
        Self {
            select: SelectOptions::default(),
            init: InitOptions::default(),
            focal_scales: vec![0.8, 1.0, 1.25],
            fixed: Fixed {
                k4: true,
                ..Fixed::NONE
            },
            outlier_sigmas: 6.0,
            outlier_floor_px: 0.3,
            max_disagreement_deg: 1.0,
            world: WorldOptions::default(),
        }
    }
}

/// What the solve did, for the operator and the README's figures.
#[derive(Debug, Clone, PartialEq)]
pub struct SolveReport {
    /// Frames with the wand in two cameras or more, and those selected.
    pub frames: usize,
    pub selected: usize,
    /// The focal scale the first estimate kept, and every scale's median error (pixels).
    pub focal_scale: f64,
    pub sweep: Vec<(f64, f64)>,
    /// The final adjustment.
    pub ba: BaReport,
    /// Robust estimate of the blob noise (pixels, per axis).
    pub sigma_px: f64,
    /// Views dropped as outliers.
    pub outliers: usize,
    /// What the operator should look at.
    pub warnings: Vec<SolveWarning>,
}

/// Something wrong with a solve that still gave a rig.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SolveWarning {
    /// Gravity and the floor wand's normal disagree by more than
    /// [`SolveOptions::max_disagreement_deg`]: an accelerometer misread or a floor that is not
    /// level.
    GravityDisagrees { deg: f64 },
    /// The wand lay on the floor the wrong way up. A wand with a foot under its handle then tips onto the
    /// handle, and the floor with it.
    UpsideDown,
    /// Cameras are lower than the wand at rest and none is above it: it lay on something high, or
    /// the cameras' gravity points up.
    CamerasBelow,
    /// The wand never lay still on the floor: the rig is in the frame of camera `reference`
    /// (the session's first).
    NoFloor { reference: Mac },
}

impl std::fmt::Display for SolveWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GravityDisagrees { deg } => write!(
                f,
                "gravity and the floor wand disagree by {deg:.2}°: an accelerometer misread, or \
                 the floor is not level"
            ),
            Self::UpsideDown => f.write_str(
                "the wand lay upside down, so the floor may be tilted by a few degrees: lay it with \
                 the foot of its handle down",
            ),
            Self::CamerasBelow => f.write_str(
                "the cameras are below the floor found: the wand did not lie on the floor, or the \
                 cameras report gravity upside down (older firmware)",
            ),
            Self::NoFloor { reference } => write!(
                f,
                "the wand never lay still on the floor: the rig is in camera {reference}'s frame"
            ),
        }
    }
}

/// A solved rig.
#[derive(Debug, Clone, PartialEq)]
pub struct Solution {
    /// The cameras, in the world frame when the floor wand was found, in camera 0's frame
    /// otherwise.
    pub rig: Rig,
    /// The world frame (`Err`: why there is none; the rig is then in camera 0's frame).
    pub world: Result<World, WorldError>,
    pub report: SolveReport,
}

/// Why the rig could not be solved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SolveError {
    /// Too few frames with the wand in two cameras or more.
    TooFewFrames(usize),
    /// These cameras share too few wand frames with the others to be placed.
    Unconnected(Vec<Mac>),
}

impl std::fmt::Display for SolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooFewFrames(n) => write!(f, "only {n} frames show the wand in two cameras"),
            Self::Unconnected(macs) => {
                let one = macs.len() == 1;
                // Each camera named alone ("camera {mac}"), so a window can name it its own way.
                for (i, m) in macs.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "camera {m}")?;
                }
                write!(
                    f,
                    " {} too few wand frames with the other cameras: wave the wand where {} and \
                     another camera see it together",
                    if one { "shares" } else { "share" },
                    if one { "it" } else { "they" }
                )
            }
        }
    }
}

impl std::error::Error for SolveError {}

/// A wand session in progress.
#[derive(Debug, Clone)]
pub struct Session {
    wand: Wand,
    cameras: Vec<CameraSetup>,
    use_ids: bool,
    finders: Vec<WandFinder>,
    stats: Vec<FindStats>,
    frames: BTreeMap<u64, Vec<View>>,
    coverage: Coverage,
    /// Per camera, the ambient spots its dark frames showed.
    ambient: Vec<Vec<Point2<f64>>>,
    /// The last solution's rig (camera 0's frame), for the live reprojection error.
    solved: Option<Vec<BaCamera>>,
    /// The blobs left after the ambient mask.
    scratch: Vec<Spot>,
}

impl Session {
    /// A session for `cameras` with wand `wand`; the coverage grid has `cols × rows` cells.
    pub fn new(cameras: Vec<CameraSetup>, wand: Wand, cols: usize, rows: usize) -> Self {
        let mut s = Self {
            wand,
            cameras: Vec::new(),
            use_ids: true,
            finders: Vec::new(),
            stats: Vec::new(),
            frames: BTreeMap::new(),
            coverage: Coverage::new(&[], cols, rows),
            ambient: Vec::new(),
            solved: None,
            scratch: Vec::new(),
        };
        for c in cameras {
            s.add_camera(c);
        }
        s
    }

    /// A camera joins the session (a board found after it started); its index.
    pub fn add_camera(&mut self, setup: CameraSetup) -> usize {
        let finder = WandFinder::new(self.wand, setup.nominal, Gates::default());
        self.finders.push(if self.use_ids {
            finder
        } else {
            finder.without_ids()
        });
        self.stats.push(FindStats::default());
        self.ambient.push(Vec::new());
        self.coverage
            .add_camera(setup.nominal.width, setup.nominal.height);
        self.cameras.push(setup);
        self.cameras.len() - 1
    }

    /// The same session with the wand searched without the board's IDs.
    pub fn without_ids(mut self) -> Self {
        self.use_ids = false;
        self.finders = self
            .finders
            .into_iter()
            .map(WandFinder::without_ids)
            .collect();
        self
    }

    pub fn cameras(&self) -> &[CameraSetup] {
        &self.cameras
    }

    /// Camera `cam`'s gravity changed (the boards report it continuously).
    pub fn set_gravity(&mut self, cam: usize, gravity: Option<Vector3<f64>>) {
        self.cameras[cam].gravity = gravity;
    }

    /// Camera `cam`'s blobs of a dark frame (its LEDs off): what it shows is ambient light,
    /// and blobs there are left out of the wand search from now on.
    pub fn add_dark(&mut self, cam: usize, spots: &[Spot]) {
        let known = &mut self.ambient[cam];
        for s in spots {
            if known.len() < MAX_AMBIENT && known.iter().all(|a| (a - s.centre).norm() > AMBIENT_PX)
            {
                known.push(s.centre);
            }
        }
    }

    /// Camera `cam`'s blobs of frame `k`; each camera's frames must come in order. Blobs on a
    /// known ambient spot ([`Session::add_dark`]) are left out; a wand with a marker within
    /// [`EDGE_PX`] of the window's edge (its spot cut by the edge, its centre biased) is not
    /// kept.
    pub fn add(&mut self, cam: usize, k: u64, spots: &[Spot]) -> Result<Found, Reject> {
        let s = &mut self.stats[cam];
        s.frames += 1;
        let ambient = &self.ambient[cam];
        let r = if ambient.is_empty() {
            self.finders[cam].find(spots)
        } else {
            self.scratch.clear();
            self.scratch.extend(
                spots
                    .iter()
                    .filter(|s| ambient.iter().all(|a| (a - s.centre).norm() > AMBIENT_PX)),
            );
            self.finders[cam].find(&self.scratch)
        };
        let size = &self.cameras[cam].nominal;
        let (w, h) = (f64::from(size.width) - 1.0, f64::from(size.height) - 1.0);
        let near_edge = |p: &Point2<f64>| {
            p.x < EDGE_PX || p.y < EDGE_PX || p.x > w - EDGE_PX || p.y > h - EDGE_PX
        };
        let r = match r {
            Ok(f) if f.pixels.iter().any(near_edge) => {
                s.edge += 1;
                return Err(Reject::NoWand);
            }
            r => r,
        };
        match r {
            Ok(f) => {
                s.found += 1;
                s.by_ids += u64::from(f.by_ids);
                self.coverage.add_view(cam, &f.pixels);
                self.frames.entry(k).or_default().push(View {
                    camera: cam,
                    pixels: f.pixels,
                });
            }
            Err(Reject::TooFew) => s.too_few += 1,
            Err(Reject::TooMany) => s.too_many += 1,
            Err(Reject::NoWand) => s.no_wand += 1,
            Err(Reject::Ambiguous) => s.ambiguous += 1,
        }
        r
    }

    /// Frame `k` is complete (every camera has given it): with a solution, its views'
    /// reprojection errors go into the coverage's RMS (the views of cameras that joined
    /// after the solve aside).
    pub fn close_frame(&mut self, k: u64) {
        let (Some(rig), Some(views)) = (&self.solved, self.frames.get(&k)) else {
            return;
        };
        let frame = WandFrame {
            k,
            views: views
                .iter()
                .filter(|v| v.camera < rig.len())
                .cloned()
                .collect(),
        };
        let normalized = normalize(&frame, |c| rig[c].intrinsics);
        let poses: Vec<Isometry3<f64>> = rig.iter().map(|c| c.camera_from_rig).collect();
        let Some(pose) = wand_pose(&frame, &normalized, &poses, &self.wand, 0.01) else {
            return;
        };
        for v in &frame.views {
            let mut e = [0.0; 4];
            for (e, (m, p)) in e.iter_mut().zip(self.wand.markers.iter().zip(v.pixels)) {
                *e =
                    ba::project(&rig[v.camera], &pose, m).map_or(f64::INFINITY, |q| (q - p).norm());
            }
            self.coverage.add_errors(v.camera, &e);
        }
    }

    /// How many frames show the wand in two cameras or more.
    pub fn frame_count(&self) -> usize {
        self.frames.values().filter(|v| v.len() >= 2).count()
    }

    /// The frames with the wand in two cameras or more, in order of `k`.
    pub fn frames(&self) -> Vec<WandFrame> {
        self.frames
            .iter()
            .filter(|(_, v)| v.len() >= 2)
            .map(|(&k, v)| WandFrame {
                k,
                views: v.clone(),
            })
            .collect()
    }

    pub fn coverage(&self) -> &Coverage {
        &self.coverage
    }

    /// Camera `cam`'s wand search figures.
    pub fn stats(&self, cam: usize) -> FindStats {
        self.stats[cam]
    }

    /// Solves the rig from the frames so far, and keeps the solution for the live RMS.
    pub fn solve(&mut self, opts: &SolveOptions) -> Result<Solution, SolveError> {
        let frames = self.frames();
        let nominal: Vec<Intrinsics> = self.cameras.iter().map(|c| c.nominal).collect();
        let gravity: Vec<Option<Vector3<f64>>> = self.cameras.iter().map(|c| c.gravity).collect();
        let macs: Vec<Mac> = self.cameras.iter().map(|c| c.mac).collect();
        let (solution, rig) = solve(&frames, &nominal, &gravity, &macs, &self.wand, opts)?;
        self.solved = Some(rig);
        self.coverage.reset_errors();
        Ok(solution)
    }

    /// The live RMS follows the solution of `solved`, a copy of this session taken before
    /// it was solved (so its cameras are this one's first), as if this one had solved.
    pub fn adopt(&mut self, solved: &Session) {
        if let Some(rig) = &solved.solved {
            self.solved = Some(rig.clone());
            self.coverage.reset_errors();
        }
    }
}

/// Every view's markers in normalized coordinates (`None`: a marker outside the lens's
/// field).
pub(crate) fn normalize(
    frame: &WandFrame,
    intrinsics: impl Fn(usize) -> Intrinsics,
) -> Vec<Option<[Vector2<f64>; 4]>> {
    frame
        .views
        .iter()
        .map(|v| {
            let k = intrinsics(v.camera);
            let mut out = [Vector2::zeros(); 4];
            for (o, p) in out.iter_mut().zip(v.pixels) {
                *o = k.normalized(p)?;
            }
            Some(out)
        })
        .collect()
}

/// The intrinsics with the focal lengths scaled by `s`.
fn scaled(k: &Intrinsics, s: f64) -> Intrinsics {
    Intrinsics {
        fx: k.fx * s,
        fy: k.fy * s,
        ..*k
    }
}

/// Solves a rig from its wand `frames` (each with two views or more), starting from the
/// `nominal` intrinsics. Also returns the rig in camera 0's frame.
pub fn solve(
    frames: &[WandFrame],
    nominal: &[Intrinsics],
    gravity: &[Option<Vector3<f64>>],
    macs: &[Mac],
    wand: &Wand,
    opts: &SolveOptions,
) -> Result<(Solution, Vec<BaCamera>), SolveError> {
    let sizes: Vec<(u16, u16)> = nominal.iter().map(|k| (k.width, k.height)).collect();
    let chosen = select(frames, &sizes, &opts.select);
    if chosen.len() < opts.init.min_shared_frames {
        return Err(SolveError::TooFewFrames(chosen.len()));
    }
    let picked: Vec<WandFrame> = chosen.iter().map(|&i| frames[i].clone()).collect();

    // First estimate at every focal scale; keep the best.
    let mut sweep = Vec::new();
    let mut best: Option<(f64, init::Initial)> = None;
    let mut last_err = None;
    for &s in &opts.focal_scales {
        let k: Vec<Intrinsics> = nominal.iter().map(|k| scaled(k, s)).collect();
        match init::initialise(&picked, &k, wand, &opts.init) {
            Ok(i) => {
                sweep.push((s, i.median_px));
                if best.as_ref().is_none_or(|(_, b)| i.median_px < b.median_px) {
                    best = Some((s, i));
                }
            }
            Err(e) => last_err = Some(e),
        }
    }
    let (focal_scale, initial) = match (best, last_err) {
        (Some(b), _) => b,
        (None, Some(InitError::Unconnected(cams))) => {
            return Err(SolveError::Unconnected(
                cams.into_iter().map(|c| macs[c]).collect(),
            ));
        }
        (None, None) => return Err(SolveError::TooFewFrames(0)),
    };

    let mut cameras: Vec<BaCamera> = nominal
        .iter()
        .zip(&initial.poses)
        .map(|(k, p)| BaCamera {
            intrinsics: scaled(k, focal_scale),
            camera_from_rig: *p,
        })
        .collect();
    // The frames with a first wand pose, renumbered.
    let mut wands = Vec::new();
    let mut views = Vec::new();
    for (f, w) in picked.iter().zip(&initial.wands) {
        let Some(w) = w else { continue };
        let frame = wands.len();
        wands.push(*w);
        views.extend(f.views.iter().map(|v| BaView {
            frame,
            camera: v.camera,
            pixels: v.pixels,
            active: true,
        }));
    }

    // Coarse: square pixels, k3 and k4 as they are, no tangential terms, a wide Huber threshold.
    let coarse = Fixed {
        square: true,
        k3: true,
        k4: true,
        tangential: true,
        ..opts.fixed
    };
    ba::adjust(
        &mut cameras,
        &mut wands,
        &views,
        wand,
        &BaOptions {
            fixed: coarse,
            huber_px: 4.0,
            max_iterations: 50,
            tolerance: 1e-6,
            ..BaOptions::default()
        },
    );
    // Full model, then outliers out, then the final solve with the threshold at the noise.
    ba::adjust(
        &mut cameras,
        &mut wands,
        &views,
        wand,
        &BaOptions {
            fixed: opts.fixed,
            huber_px: 1.0,
            max_iterations: 50,
            tolerance: 1e-8,
            ..BaOptions::default()
        },
    );
    let errors = ba::residuals(&cameras, &wands, &views, wand);
    let mut all: Vec<f64> = errors.iter().flatten().copied().collect();
    // The norm of a 2D Gaussian error has median σ √(2 ln 2).
    let sigma = median(&mut all).unwrap_or(0.0) / (2.0 * std::f64::consts::LN_2).sqrt();
    let gate = (opts.outlier_sigmas * sigma).max(opts.outlier_floor_px);
    let mut outliers = 0;
    for (v, e) in views.iter_mut().zip(&errors) {
        if e.iter().any(|&e| e > gate) {
            v.active = false;
            outliers += 1;
        }
    }
    // A frame left with one view no longer ties cameras together.
    let mut active_per_frame = vec![0usize; wands.len()];
    for v in views.iter().filter(|v| v.active) {
        active_per_frame[v.frame] += 1;
    }
    for v in views.iter_mut() {
        if v.active && active_per_frame[v.frame] < 2 {
            v.active = false;
        }
    }
    let report = ba::adjust(
        &mut cameras,
        &mut wands,
        &views,
        wand,
        &BaOptions {
            fixed: opts.fixed,
            huber_px: (3.0 * sigma).max(0.01),
            max_iterations: 100,
            tolerance: 1e-12,
            ..BaOptions::default()
        },
    );

    let world = world::locate(&cameras, gravity, frames, wand, &opts.world);
    let world_from_rig = world
        .as_ref()
        .map_or(Isometry3::identity(), |w| w.world_from_rig);
    let mut warnings = Vec::new();
    match &world {
        Ok(w) => {
            if let Some(deg) = w
                .disagreement_deg
                .filter(|&d| d > opts.max_disagreement_deg)
            {
                warnings.push(SolveWarning::GravityDisagrees { deg });
            }
            if w.flipped {
                warnings.push(SolveWarning::UpsideDown);
            }
            let heights = cameras.iter().map(|c| {
                (w.world_from_rig * c.camera_from_rig.inverse())
                    .translation
                    .z
            });
            let (low, high) = heights.fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), z| {
                (l.min(z), h.max(z))
            });
            if low < -FLOOR_M && high < FLOOR_M {
                warnings.push(SolveWarning::CamerasBelow);
            }
        }
        Err(_) => warnings.push(SolveWarning::NoFloor { reference: macs[0] }),
    }
    let mut rig = Rig {
        cameras: cameras
            .iter()
            .zip(macs)
            .map(|(c, &mac)| Camera {
                mac,
                intrinsics: c.intrinsics,
                pose: world_from_rig * c.camera_from_rig.inverse(),
            })
            .collect(),
    };
    rig.cameras.sort_by_key(|c| c.mac);
    Ok((
        Solution {
            rig,
            world,
            report: SolveReport {
                frames: frames.len(),
                selected: chosen.len(),
                focal_scale,
                sweep,
                ba: report,
                sigma_px: sigma,
                outliers,
                warnings,
            },
        },
        cameras,
    ))
}
