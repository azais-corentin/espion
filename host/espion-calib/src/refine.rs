//! Online refinement of a calibrated rig's extrinsics from ordinary tracked markers: the 2D
//! sightings of 3D points (markers the tracker followed, each seen by several cameras of the
//! rig). Intrinsics stay fixed; every camera's pose and every point move (Levenberg-Marquardt,
//! Schur complement of the points, Huber loss). Nothing in the markers fixes the world, so the
//! solution's similarity gauge is then put back: the cameras' mean centre, their spread
//! (scale) and their mean orientation are those before the refinement, so repeated
//! refinements cannot drift.
//!
//! A refinement must be supported by its points, or it is refused ([`RefineError`]): the
//! markers' positions (clustered within 3 cm) must be many and spread through the volume,
//! not few or in one plane (the wand lying on the floor is four positions in a plane, which
//! leave the poses free to swing); every camera must see enough of them, spread over its
//! image. One position in five is held out of the fit, and the solution replaces the rig only if
//! the reprojection error of those held-out points drops, and no camera moves or turns more
//! than a knock could.

use std::collections::{HashMap, HashSet};

use nalgebra::{
    DMatrix, DVector, Isometry3, Matrix2x3, Matrix3, Point2, Point3, SMatrix, SVector, Vector2,
    Vector3,
};

use crate::{
    camera::{Camera, Mac},
    geom::{fit_rigid, perturb, skew, triangulate_rays},
};

/// One sighting: camera `camera` saw point `point` at `pixel`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sighting {
    pub point: usize,
    pub camera: usize,
    pub pixel: Point2<f64>,
}

/// The refinement's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RefineOptions {
    pub huber_px: f64,
    pub max_iterations: usize,
    /// Stop when an accepted step lowers the cost by less than this fraction.
    pub tolerance: f64,
    /// Points closer than this to a cluster's first point are one position, m.
    pub voxel_m: f64,
    /// Fewest distinct positions (clusters).
    pub min_positions: usize,
    /// Smallest standard deviation of the positions along their thinnest direction, m: below
    /// it they are a plane (or a line).
    pub min_spread_m: f64,
    /// Per camera: fewest distinct positions it saw, and fewest cells of a 4 × 4 grid of its
    /// image they fell in.
    pub min_camera_positions: usize,
    pub min_camera_cells: usize,
    /// One voxel in this many is held out of the fit to check it.
    pub holdout_every: u64,
    /// The held-out reprojection RMS must drop by at least this fraction.
    pub min_gain: f64,
    /// Largest move (m) and turn (degrees) of a camera taken.
    pub max_move_m: f64,
    pub max_turn_deg: f64,
}

impl Default for RefineOptions {
    fn default() -> Self {
        Self {
            huber_px: 1.0,
            max_iterations: 50,
            tolerance: 1e-10,
            voxel_m: 0.03,
            min_positions: 30,
            min_spread_m: 0.05,
            min_camera_positions: 10,
            min_camera_cells: 4,
            holdout_every: 5,
            min_gain: 0.02,
            max_move_m: 0.1,
            max_turn_deg: 3.0,
        }
    }
}

/// Why a refinement was refused; the rig is left as it was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RefineError {
    /// Fewer than three cameras.
    TooFewCameras,
    /// Too few distinct marker positions (clusters of `voxel_m`).
    TooFewPositions { found: usize, needed: usize },
    /// The positions lie in a plane or on a line: their thinnest spread, m.
    Flat { spread_m: f64 },
    /// A camera saw too few of the positions, or saw them in too small a part of its image.
    CameraUnsupported {
        camera: Mac,
        positions: usize,
        cells: usize,
    },
    /// The fit did not lower the held-out points' reprojection RMS (px) enough.
    NoImprovement { before_px: f64, after_px: f64 },
    /// The fit moved a camera further than a knock would (m, degrees).
    TooFar {
        camera: Mac,
        moved_m: f64,
        turned_deg: f64,
    },
}

impl std::fmt::Display for RefineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::TooFewCameras => f.write_str("refinement needs three cameras or more"),
            Self::TooFewPositions { found, needed } => write!(
                f,
                "the markers were at {found} distinct places, {needed} needed: move them \
                 through the volume"
            ),
            Self::Flat { spread_m } => write!(
                f,
                "the markers' places lie in a plane ({:.0} mm thick): move them through the \
                 volume",
                spread_m * 1000.0
            ),
            Self::CameraUnsupported {
                camera,
                positions,
                cells,
            } => write!(
                f,
                "camera {camera} saw the markers at {positions} places in {cells} of 16 cells \
                 of its image: too few to place it"
            ),
            Self::NoImprovement {
                before_px,
                after_px,
            } => write!(
                f,
                "no better on held-back markers ({before_px:.3} px before, {after_px:.3} px \
                 after): the rig is kept"
            ),
            Self::TooFar {
                camera,
                moved_m,
                turned_deg,
            } => write!(
                f,
                "camera {camera} would move {:.0} mm and turn {turned_deg:.2}°, more than the \
                 data supports: the rig is kept",
                moved_m * 1000.0
            ),
        }
    }
}

impl std::error::Error for RefineError {}

/// What a refinement did.
#[derive(Debug, Clone, PartialEq)]
pub struct RefineReport {
    /// Points used (seen by two cameras or more, triangulated).
    pub points: usize,
    /// RMS of the sightings' pixel errors with the points triangulated, before and after.
    pub rms_before: f64,
    pub rms_after: f64,
    /// How far each camera moved (metres) and turned (degrees).
    pub moved_m: Vec<f64>,
    pub turned_deg: Vec<f64>,
    /// Distinct positions (clusters) and their thinnest spread, m.
    pub positions: usize,
    pub spread_m: f64,
    /// Reprojection RMS of the held-out points, px, with the rig before and after.
    pub held_out_before_px: f64,
    pub held_out_after_px: f64,
}

const POSE: usize = 6;
type PoseBlock = SMatrix<f64, POSE, POSE>;
type Cross = SMatrix<f64, POSE, 3>;

/// Each point (by index) triangulated with `cameras` from its two sightings or more.
fn triangulate_all(cameras: &[Camera], sightings: &[Sighting]) -> Vec<Option<Point3<f64>>> {
    let np = sightings.iter().map(|s| s.point + 1).max().unwrap_or(0);
    let mut rays: Vec<Vec<(Point3<f64>, Vector3<f64>)>> = vec![Vec::new(); np];
    for s in sightings {
        if let Some((o, d)) = cameras[s.camera].ray(s.pixel) {
            rays[s.point].push((o, d.into_inner()));
        }
    }
    rays.into_iter()
        .map(|r| {
            if r.len() >= 2 {
                triangulate_rays(r)
            } else {
                None
            }
        })
        .collect()
}

/// Reprojection RMS (px) of `sightings` with their points triangulated with `cameras`.
fn triangulated_rms(cameras: &[Camera], sightings: &[Sighting]) -> f64 {
    let points = triangulate_all(cameras, sightings);
    let (mut sum, mut n) = (0.0, 0usize);
    for s in sightings {
        if let Some(p) = points[s.point] {
            let pose = cameras[s.camera].pose.inverse();
            sum += project(&cameras[s.camera], &pose, &p)
                .map_or(f64::INFINITY, |q| (q - s.pixel).norm_squared());
            n += 1;
        }
    }
    if n == 0 {
        f64::INFINITY
    } else {
        (sum / n as f64).sqrt()
    }
}

/// Points clustered into distinct positions.
struct Clusters {
    /// Each cluster's first point.
    centres: Vec<Point3<f64>>,
    /// Each point's cluster (`None`: not triangulated).
    of_point: Vec<Option<usize>>,
}

impl Clusters {
    /// A point joins the first cluster whose centre is within `radius`, else starts one. The
    /// centres are found through a grid of `radius` cells (the point's and its 26 neighbours).
    fn of(points: &[Option<Point3<f64>>], radius: f64) -> Self {
        let cell = |p: &Point3<f64>| {
            let v = |x: f64| (x / radius).floor() as i64;
            (v(p.x), v(p.y), v(p.z))
        };
        let mut grid: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::new();
        let mut centres: Vec<Point3<f64>> = Vec::new();
        let of_point = points
            .iter()
            .map(|p| {
                let p = (*p)?;
                let (x, y, z) = cell(&p);
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if let Some(found) = grid.get(&(x + dx, y + dy, z + dz)).and_then(|v| {
                                v.iter()
                                    .copied()
                                    .find(|&c| (centres[c] - p).norm() <= radius)
                            }) {
                                return Some(found);
                            }
                        }
                    }
                }
                centres.push(p);
                grid.entry((x, y, z)).or_default().push(centres.len() - 1);
                Some(centres.len() - 1)
            })
            .collect();
        Self { centres, of_point }
    }
}

/// The distinct positions (clusters of `voxel_m`) of the points of `sightings` triangulated
/// with `cameras`: what [`RefineError::TooFewPositions`] counts.
pub fn positions(cameras: &[Camera], sightings: &[Sighting], voxel_m: f64) -> usize {
    Clusters::of(&triangulate_all(cameras, sightings), voxel_m)
        .centres
        .len()
}

/// Refines the poses of `cameras` from `sightings` when they support it (module docs); on
/// refusal `cameras` is left as it was.
pub fn refine(
    cameras: &mut [Camera],
    sightings: &[Sighting],
    opts: &RefineOptions,
) -> Result<RefineReport, RefineError> {
    let nc = cameras.len();
    if nc < 3 {
        return Err(RefineError::TooFewCameras);
    }
    // The distinct positions: the points triangulated with the present rig, clustered (a
    // point within `voxel_m` of a cluster's first point joins it).
    let points = triangulate_all(cameras, sightings);
    let clusters = Clusters::of(&points, opts.voxel_m);
    let voxels = &clusters.centres;
    if voxels.len() < opts.min_positions {
        return Err(RefineError::TooFewPositions {
            found: voxels.len(),
            needed: opts.min_positions,
        });
    }
    let n = voxels.len() as f64;
    let mean = voxels.iter().map(|p| p.coords).sum::<Vector3<f64>>() / n;
    let cov = voxels
        .iter()
        .map(|p| (p.coords - mean) * (p.coords - mean).transpose())
        .sum::<Matrix3<f64>>()
        / n;
    let spread_m = cov.symmetric_eigenvalues().min().max(0.0).sqrt();
    if spread_m < opts.min_spread_m {
        return Err(RefineError::Flat { spread_m });
    }
    // Every camera's support.
    let mut seen: Vec<(HashSet<usize>, [bool; 16])> = vec![(HashSet::new(), [false; 16]); nc];
    for s in sightings {
        let Some(cluster) = clusters.of_point[s.point] else {
            continue;
        };
        let k = &cameras[s.camera].intrinsics;
        let cell =
            |x: f64, size: u16| ((x / f64::from(size) * 4.0).floor().clamp(0.0, 3.0)) as usize;
        let e = &mut seen[s.camera];
        e.0.insert(cluster);
        e.1[cell(s.pixel.y, k.height) * 4 + cell(s.pixel.x, k.width)] = true;
    }
    for (camera, (positions, cells)) in seen.iter().enumerate() {
        let cells = cells.iter().filter(|&&c| c).count();
        if positions.len() < opts.min_camera_positions || cells < opts.min_camera_cells {
            return Err(RefineError::CameraUnsupported {
                camera: cameras[camera].mac,
                positions: positions.len(),
                cells,
            });
        }
    }
    // Hold one cluster in `holdout_every` out of the fit.
    let (mut fit_set, mut check) = (Vec::new(), Vec::new());
    for s in sightings {
        match clusters.of_point[s.point] {
            Some(c) if (c as u64).is_multiple_of(opts.holdout_every) => check.push(*s),
            Some(_) => fit_set.push(*s),
            None => {}
        }
    }
    let mut trial = cameras.to_vec();
    let mut report = fit(&mut trial, &fit_set, opts).ok_or(RefineError::TooFewPositions {
        found: voxels.len(),
        needed: opts.min_positions,
    })?;
    let before_px = triangulated_rms(cameras, &check);
    let after_px = triangulated_rms(&trial, &check);
    // A NaN error counts as no gain.
    if after_px.is_nan() || after_px >= before_px * (1.0 - opts.min_gain) {
        return Err(RefineError::NoImprovement {
            before_px,
            after_px,
        });
    }
    for (camera, (&moved_m, &turned_deg)) in
        report.moved_m.iter().zip(&report.turned_deg).enumerate()
    {
        if moved_m > opts.max_move_m || turned_deg > opts.max_turn_deg {
            return Err(RefineError::TooFar {
                camera: cameras[camera].mac,
                moved_m,
                turned_deg,
            });
        }
    }
    cameras.copy_from_slice(&trial);
    report.positions = voxels.len();
    report.spread_m = spread_m;
    report.held_out_before_px = before_px;
    report.held_out_after_px = after_px;
    Ok(report)
}

/// The refinement itself, on every sighting given; `None` with no point seen twice.
fn fit(
    cameras: &mut [Camera],
    sightings: &[Sighting],
    opts: &RefineOptions,
) -> Option<RefineReport> {
    let nc = cameras.len();
    let np = sightings.iter().map(|s| s.point + 1).max().unwrap_or(0);
    // Each point triangulated from its sightings with the current rig.
    let mut order: Vec<usize> = (0..sightings.len()).collect();
    order.sort_by_key(|&i| sightings[i].point);
    let mut points = vec![None; np];
    let mut start = 0;
    while start < order.len() {
        let p = sightings[order[start]].point;
        let mut end = start;
        while end < order.len() && sightings[order[end]].point == p {
            end += 1;
        }
        if end - start >= 2 {
            points[p] = triangulate_rays(order[start..end].iter().filter_map(|&i| {
                let s = &sightings[i];
                cameras[s.camera]
                    .ray(s.pixel)
                    .map(|(o, d)| (o, d.into_inner()))
            }));
        }
        start = end;
    }
    order.retain(|&i| points[sightings[i].point].is_some());
    if order.is_empty() {
        return None;
    }
    let used = points.iter().filter(|p| p.is_some()).count();
    let mut pts: Vec<Point3<f64>> = points
        .iter()
        .map(|p| p.unwrap_or_else(Point3::origin))
        .collect();
    let before: Vec<Isometry3<f64>> = cameras.iter().map(|c| c.pose.inverse()).collect();
    let mut poses = before.clone();
    let rms_before = rms(cameras, &poses, &pts, sightings, &order);

    let cost = |poses: &[Isometry3<f64>], pts: &[Point3<f64>]| -> f64 {
        let mut c = 0.0;
        for &i in &order {
            let s = &sightings[i];
            match project(&cameras[s.camera], &poses[s.camera], &pts[s.point]) {
                Some(q) => {
                    let e2 = (q - s.pixel).norm_squared();
                    let d = opts.huber_px;
                    c += if e2 <= d * d {
                        e2
                    } else {
                        2.0 * d * e2.sqrt() - d * d
                    };
                }
                None => return f64::INFINITY,
            }
        }
        0.5 * c
    };

    let dim = nc * POSE;
    let mut u = vec![PoseBlock::zeros(); nc];
    let mut gc = vec![SVector::<f64, POSE>::zeros(); nc];
    let mut v = vec![Matrix3::zeros(); np];
    let mut gp = vec![Vector3::zeros(); np];
    let mut w = vec![Cross::zeros(); order.len()];
    let mut current = cost(&poses, &pts);
    let mut lambda = 1e-4;
    'outer: for _ in 0..opts.max_iterations {
        u.iter_mut().for_each(|b| b.fill(0.0));
        gc.iter_mut().for_each(|b| b.fill(0.0));
        v.iter_mut().for_each(|b| b.fill(0.0));
        gp.iter_mut().for_each(|b| b.fill(0.0));
        for (wi, &i) in w.iter_mut().zip(&order) {
            let s = &sightings[i];
            let Some((q, jc, jp)) =
                project_jac(&cameras[s.camera], &poses[s.camera], &pts[s.point])
            else {
                continue;
            };
            let r = q - s.pixel;
            let e = r.norm();
            let wt = if e <= opts.huber_px {
                1.0
            } else {
                opts.huber_px / e
            };
            let jct = jc.transpose() * wt;
            u[s.camera] += jct * jc;
            gc[s.camera] += jct * r;
            let jpt = jp.transpose() * wt;
            v[s.point] += jpt * jp;
            gp[s.point] += jpt * r;
            *wi = jct * jp;
        }
        loop {
            let vinv: Vec<Matrix3<f64>> = v
                .iter()
                .map(|b| {
                    let mut b = *b;
                    for k in 0..3 {
                        b[(k, k)] += lambda * b[(k, k)] + 1e-12;
                    }
                    b.try_inverse().unwrap_or_else(Matrix3::zeros)
                })
                .collect();
            let mut s = DMatrix::<f64>::zeros(dim, dim);
            let mut rhs = DVector::<f64>::zeros(dim);
            for c in 0..nc {
                let mut b = u[c];
                for k in 0..POSE {
                    b[(k, k)] += lambda * b[(k, k)] + 1e-9;
                }
                s.fixed_view_mut::<POSE, POSE>(c * POSE, c * POSE)
                    .copy_from(&b);
                rhs.fixed_rows_mut::<POSE>(c * POSE).copy_from(&(-gc[c]));
            }
            let mut a = 0;
            while a < order.len() {
                let p = sightings[order[a]].point;
                let mut b = a;
                while b < order.len() && sightings[order[b]].point == p {
                    b += 1;
                }
                for i in a..b {
                    let ci = sightings[order[i]].camera * POSE;
                    let y = w[i] * vinv[p];
                    let mut r = rhs.fixed_rows_mut::<POSE>(ci);
                    r += y * gp[p];
                    for j in a..b {
                        let cj = sightings[order[j]].camera * POSE;
                        let mut blk = s.fixed_view_mut::<POSE, POSE>(ci, cj);
                        blk -= y * w[j].transpose();
                    }
                }
                a = b;
            }
            let Some(ch) = s.cholesky() else {
                lambda *= 10.0;
                if lambda > 1e12 {
                    break 'outer;
                }
                continue;
            };
            let dc = ch.solve(&rhs);
            let trial_poses: Vec<Isometry3<f64>> = poses
                .iter()
                .enumerate()
                .map(|(c, p)| {
                    let x = dc.fixed_rows::<POSE>(c * POSE);
                    perturb(
                        p,
                        &Vector3::new(x[0], x[1], x[2]),
                        &Vector3::new(x[3], x[4], x[5]),
                    )
                })
                .collect();
            let mut bp: Vec<Vector3<f64>> = gp.iter().map(|g| -g).collect();
            for (wi, &i) in w.iter().zip(&order) {
                let s = &sightings[i];
                bp[s.point] -= wi.transpose() * dc.fixed_rows::<POSE>(s.camera * POSE);
            }
            let trial_pts: Vec<Point3<f64>> = pts
                .iter()
                .zip(&vinv)
                .zip(&bp)
                .map(|((p, vi), b)| p + vi * b)
                .collect();
            let next = cost(&trial_poses, &trial_pts);
            if next < current {
                let gain = (current - next) / current.max(1e-300);
                poses = trial_poses;
                pts = trial_pts;
                current = next;
                lambda = (lambda / 3.0).max(1e-12);
                if gain < opts.tolerance {
                    break 'outer;
                }
                break;
            }
            lambda *= 4.0;
            if lambda > 1e12 {
                break 'outer;
            }
        }
    }

    // Put the gauge back: the old mean centre, the old spread of the centres about it, and the
    // rotation that best maps the new centres onto the old ones.
    let old: Vec<Point3<f64>> = before
        .iter()
        .map(|p| Point3::from(p.inverse().translation.vector))
        .collect();
    let new: Vec<Point3<f64>> = poses
        .iter()
        .map(|p| Point3::from(p.inverse().translation.vector))
        .collect();
    let mean = |c: &[Point3<f64>]| c.iter().map(|p| p.coords).sum::<Vector3<f64>>() / nc as f64;
    let spread = |c: &[Point3<f64>], m: Vector3<f64>| {
        c.iter()
            .map(|p| (p.coords - m).norm_squared())
            .sum::<f64>()
            .sqrt()
    };
    let (old_mean, new_mean) = (mean(&old), mean(&new));
    let scale = spread(&old, old_mean) / spread(&new, new_mean);
    let rotation = fit_rigid(&new, &old)?.rotation;
    let map = |p: &Point3<f64>| Point3::from(old_mean + rotation * ((p.coords - new_mean) * scale));
    for (c, (p, centre)) in cameras.iter_mut().zip(poses.iter().zip(&new)) {
        c.pose = Isometry3::from_parts(map(centre).coords.into(), rotation * p.inverse().rotation);
    }
    for p in &mut pts {
        *p = map(p);
    }
    let poses: Vec<Isometry3<f64>> = cameras.iter().map(|c| c.pose.inverse()).collect();
    let rms_after = rms(cameras, &poses, &pts, sightings, &order);
    Some(RefineReport {
        points: used,
        rms_before,
        rms_after,
        moved_m: cameras
            .iter()
            .zip(&old)
            .map(|(c, o)| (c.centre() - o).norm())
            .collect(),
        turned_deg: cameras
            .iter()
            .zip(&before)
            .map(|(c, b)| c.pose.rotation.angle_to(&b.rotation.inverse()).to_degrees())
            .collect(),
        positions: 0,
        spread_m: 0.0,
        held_out_before_px: 0.0,
        held_out_after_px: 0.0,
    })
}

fn rms(
    cameras: &[Camera],
    poses: &[Isometry3<f64>],
    pts: &[Point3<f64>],
    sightings: &[Sighting],
    order: &[usize],
) -> f64 {
    let mut s = 0.0;
    for &i in order {
        let o = &sightings[i];
        s += project(&cameras[o.camera], &poses[o.camera], &pts[o.point])
            .map_or(f64::INFINITY, |q| (q - o.pixel).norm_squared());
    }
    (s / order.len() as f64).sqrt()
}

fn project(
    cam: &Camera,
    camera_from_world: &Isometry3<f64>,
    p: &Point3<f64>,
) -> Option<Point2<f64>> {
    let x = camera_from_world * p;
    (x.z > 1e-6).then(|| cam.intrinsics.pixel(Vector2::new(x.x / x.z, x.y / x.z)))
}

/// The pixel of `p` and its Jacobians with respect to the camera's pose (left rotation
/// vector, translation) and the point.
fn project_jac(
    cam: &Camera,
    camera_from_world: &Isometry3<f64>,
    p: &Point3<f64>,
) -> Option<(Point2<f64>, SMatrix<f64, 2, POSE>, SMatrix<f64, 2, 3>)> {
    let k = &cam.intrinsics;
    let r = camera_from_world.rotation.to_rotation_matrix().into_inner();
    let pc = r * p.coords;
    let x = pc + camera_from_world.translation.vector;
    if x.z <= 1e-6 {
        return None;
    }
    let iz = 1.0 / x.z;
    let n = Vector2::new(x.x * iz, x.y * iz);
    let dn = Matrix2x3::new(iz, 0.0, -n.x * iz, 0.0, iz, -n.y * iz);
    let jd = k.distortion.jacobian(n);
    let jd = nalgebra::Matrix2::new(
        k.fx * jd[0][0],
        k.fx * jd[0][1],
        k.fy * jd[1][0],
        k.fy * jd[1][1],
    );
    let dp = jd * dn;
    let mut jc = SMatrix::<f64, 2, POSE>::zeros();
    jc.fixed_view_mut::<2, 3>(0, 0)
        .copy_from(&(dp * -skew(&pc)));
    jc.fixed_view_mut::<2, 3>(0, 3).copy_from(&dp);
    Some((k.pixel(n), jc, dp * r))
}
