//! Online refinement of a calibrated rig's extrinsics from ordinary tracked markers: the 2D
//! sightings of 3D points (markers the tracker followed, each seen by several cameras of the
//! rig). Intrinsics stay fixed; every camera's pose and every point move (Levenberg-Marquardt,
//! Schur complement of the points, Huber loss). Nothing in the markers fixes the world, so the
//! solution's similarity gauge is then put back: the cameras' mean centre, their spread
//! (scale) and their mean orientation are those before the refinement, so repeated
//! refinements cannot drift.

use nalgebra::{
    DMatrix, DVector, Isometry3, Matrix2x3, Matrix3, Point2, Point3, SMatrix, SVector, Vector2,
    Vector3,
};

use crate::{
    camera::Camera,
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
}

impl Default for RefineOptions {
    fn default() -> Self {
        Self {
            huber_px: 1.0,
            max_iterations: 50,
            tolerance: 1e-10,
        }
    }
}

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
}

const POSE: usize = 6;
type PoseBlock = SMatrix<f64, POSE, POSE>;
type Cross = SMatrix<f64, POSE, 3>;

/// Refines the poses of `cameras` from `sightings`; `None` when fewer than three cameras or
/// no point seen twice (nothing to refine against).
pub fn refine(
    cameras: &mut [Camera],
    sightings: &[Sighting],
    opts: &RefineOptions,
) -> Option<RefineReport> {
    let nc = cameras.len();
    if nc < 3 {
        return None;
    }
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
