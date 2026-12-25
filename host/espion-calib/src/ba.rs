//! The bundle adjustment of a wand session: every camera's intrinsics (fx, fy, cx, cy, k1
//! to k4, p1, p2) and pose, and one 6-DoF pose per wand frame, against the wand markers'
//! pixels. The wand is rigid with known geometry, which fixes the scale; one camera's pose is
//! held (the gauge), so the solution sits in that camera's frame until [`crate::world`] sets
//! the world.
//!
//! Levenberg-Marquardt on nalgebra with analytic Jacobians and the Schur complement of the
//! wand poses: each residual involves one camera and one frame, so the wand block is 6 × 6 per
//! frame and the reduced camera system is dense but small (16 per camera). The loss is Huber
//! on each marker's pixel error (iteratively reweighted). Why our own solver: see the crate's
//! README (solver comparison).

use nalgebra::{
    DMatrix, DVector, Isometry3, Matrix2x3, Matrix3, Point2, Point3, SMatrix, SVector, Vector2,
    Vector3,
};

use crate::{
    camera::Intrinsics,
    geom::{perturb, skew},
    wand::Wand,
};

/// Parameters per camera: fx, fy, cx, cy, k1 to k4, p1, p2, then the pose's rotation (3)
/// and translation (3).
pub const CAMERA_PARAMS: usize = 16;
/// Parameters per wand frame: rotation (3) and translation (3).
pub const WAND_PARAMS: usize = 6;

type CamJ = SMatrix<f64, 2, CAMERA_PARAMS>;
type WandJ = SMatrix<f64, 2, WAND_PARAMS>;
type CamBlock = SMatrix<f64, CAMERA_PARAMS, CAMERA_PARAMS>;
type CrossBlock = SMatrix<f64, CAMERA_PARAMS, WAND_PARAMS>;
type WandBlock = SMatrix<f64, WAND_PARAMS, WAND_PARAMS>;

/// Intrinsics held at their current values during a solve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Fixed {
    pub focal: bool,
    /// fy = fx (square pixels); fy takes fx's value at the start.
    pub square: bool,
    pub principal: bool,
    pub k1: bool,
    pub k2: bool,
    pub k3: bool,
    pub k4: bool,
    /// p1 and p2.
    pub tangential: bool,
}

impl Fixed {
    /// Every intrinsic free.
    pub const NONE: Self = Self {
        focal: false,
        square: false,
        principal: false,
        k1: false,
        k2: false,
        k3: false,
        k4: false,
        tangential: false,
    };

    /// Every intrinsic held (an extrinsics-only solve).
    pub const ALL: Self = Self {
        focal: true,
        square: false,
        principal: true,
        k1: true,
        k2: true,
        k3: true,
        k4: true,
        tangential: true,
    };

    /// Which of a camera's [`CAMERA_PARAMS`] are free.
    fn free(&self, gauge: bool) -> [bool; CAMERA_PARAMS] {
        [
            !self.focal,
            !self.focal && !self.square,
            !self.principal,
            !self.principal,
            !self.k1,
            !self.k2,
            !self.k3,
            !self.k4,
            !self.tangential,
            !self.tangential,
            !gauge,
            !gauge,
            !gauge,
            !gauge,
            !gauge,
            !gauge,
        ]
    }
}

/// A camera in the adjustment: its intrinsics and its pose, camera from rig.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaCamera {
    pub intrinsics: Intrinsics,
    pub camera_from_rig: Isometry3<f64>,
}

/// One camera's view of the wand in one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaView {
    /// Index of the frame's wand pose.
    pub frame: usize,
    pub camera: usize,
    /// Markers in label order.
    pub pixels: [Point2<f64>; 4],
    /// Taken into the solve (outlier rejection clears it).
    pub active: bool,
}

/// The adjustment's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaOptions {
    pub fixed: Fixed,
    /// The camera whose pose is held.
    pub gauge: usize,
    /// Every camera's pose held too: with [`Fixed::ALL`], only the wand poses move (fitting
    /// wands to a solved rig).
    pub hold_poses: bool,
    /// Huber loss threshold, pixels (quadratic below, linear above).
    pub huber_px: f64,
    pub max_iterations: usize,
    /// Stop when an accepted step lowers the cost by less than this fraction.
    pub tolerance: f64,
}

impl Default for BaOptions {
    fn default() -> Self {
        Self {
            fixed: Fixed::NONE,
            gauge: 0,
            hold_poses: false,
            huber_px: 1.0,
            max_iterations: 100,
            tolerance: 1e-10,
        }
    }
}

/// What a solve did.
#[derive(Debug, Clone, PartialEq)]
pub struct BaReport {
    /// Linearisations (accepted steps + 1).
    pub iterations: usize,
    /// Robust cost (½ Σ Huber) before and after.
    pub initial_cost: f64,
    pub final_cost: f64,
    /// It stopped on the tolerance, not on the iteration limit.
    pub converged: bool,
    /// RMS of the active markers' pixel errors (per marker: the 2D error's norm).
    pub rms_px: f64,
    /// The same per camera (0 for a camera with no active view).
    pub camera_rms_px: Vec<f64>,
}

/// The pixel of wand marker `m` (wand frame) for a wand pose (rig from wand) and a camera;
/// `None` behind the camera.
pub fn project(cam: &BaCamera, wand_pose: &Isometry3<f64>, m: &Point3<f64>) -> Option<Point2<f64>> {
    let x = cam.camera_from_rig * (wand_pose * m);
    (x.z > 1e-6).then(|| cam.intrinsics.pixel(Vector2::new(x.x / x.z, x.y / x.z)))
}

/// The pixel of `m` and its Jacobians with respect to the camera's parameters and the wand
/// pose's (left-multiplied rotation vectors, added translations).
fn project_jac(
    cam: &BaCamera,
    wand_pose: &Isometry3<f64>,
    m: &Point3<f64>,
) -> Option<(Point2<f64>, CamJ, WandJ)> {
    let k = &cam.intrinsics;
    let pw = wand_pose.rotation * m.coords;
    let xw = pw + wand_pose.translation.vector;
    let rc = cam
        .camera_from_rig
        .rotation
        .to_rotation_matrix()
        .into_inner();
    let pc = rc * xw;
    let xc = pc + cam.camera_from_rig.translation.vector;
    if xc.z <= 1e-6 {
        return None;
    }
    let iz = 1.0 / xc.z;
    let n = Vector2::new(xc.x * iz, xc.y * iz);
    let dn = Matrix2x3::new(iz, 0.0, -n.x * iz, 0.0, iz, -n.y * iz);
    let d = k.distortion.apply(n);
    let jd = k.distortion.jacobian(n);
    let jd = nalgebra::Matrix2::new(
        k.fx * jd[0][0],
        k.fx * jd[0][1],
        k.fy * jd[1][0],
        k.fy * jd[1][1],
    );
    let dp_dxc = jd * dn;
    let mut jc = CamJ::zeros();
    let (x, y) = (n.x, n.y);
    let r2 = x * x + y * y;
    jc[(0, 0)] = d.x;
    jc[(1, 1)] = d.y;
    jc[(0, 2)] = 1.0;
    jc[(1, 3)] = 1.0;
    let r4 = r2 * r2;
    let radial = [r2, r4, r4 * r2, r4 * r4];
    for (i, r) in radial.iter().enumerate() {
        jc[(0, 4 + i)] = k.fx * x * r;
        jc[(1, 4 + i)] = k.fy * y * r;
    }
    jc[(0, 8)] = k.fx * 2.0 * x * y;
    jc[(1, 8)] = k.fy * (r2 + 2.0 * y * y);
    jc[(0, 9)] = k.fx * (r2 + 2.0 * x * x);
    jc[(1, 9)] = k.fy * 2.0 * x * y;
    jc.fixed_view_mut::<2, 3>(0, 10)
        .copy_from(&(dp_dxc * -skew(&pc)));
    jc.fixed_view_mut::<2, 3>(0, 13).copy_from(&dp_dxc);
    let dp_dxw = dp_dxc * rc;
    let mut jf = WandJ::zeros();
    jf.fixed_view_mut::<2, 3>(0, 0)
        .copy_from(&(dp_dxw * -skew(&pw)));
    jf.fixed_view_mut::<2, 3>(0, 3).copy_from(&dp_dxw);
    Some((Point2::new(k.fx * d.x + k.cx, k.fy * d.y + k.cy), jc, jf))
}

/// Huber's ρ of a squared error and the IRLS weight, threshold `delta`.
fn huber(e2: f64, delta: f64) -> (f64, f64) {
    if e2 <= delta * delta {
        (e2, 1.0)
    } else {
        let e = e2.sqrt();
        (2.0 * delta * e - delta * delta, delta / e)
    }
}

/// The robust cost ½ Σ ρ over the active views; infinite if a marker falls behind its
/// camera.
pub fn cost(
    cameras: &[BaCamera],
    wands: &[Isometry3<f64>],
    views: &[BaView],
    wand: &Wand,
    huber_px: f64,
) -> f64 {
    let mut c = 0.0;
    for v in views.iter().filter(|v| v.active) {
        for (m, p) in wand.markers.iter().zip(v.pixels) {
            match project(&cameras[v.camera], &wands[v.frame], m) {
                Some(q) => c += huber((q - p).norm_squared(), huber_px).0,
                None => return f64::INFINITY,
            }
        }
    }
    0.5 * c
}

/// Every view's four marker errors (pixels, the 2D error's norm; infinite behind the camera).
pub fn residuals(
    cameras: &[BaCamera],
    wands: &[Isometry3<f64>],
    views: &[BaView],
    wand: &Wand,
) -> Vec<[f64; 4]> {
    views
        .iter()
        .map(|v| {
            let mut e = [f64::INFINITY; 4];
            for (e, (m, p)) in e.iter_mut().zip(wand.markers.iter().zip(v.pixels)) {
                if let Some(q) = project(&cameras[v.camera], &wands[v.frame], m) {
                    *e = (q - p).norm();
                }
            }
            e
        })
        .collect()
}

/// Per-camera and overall RMS of the active views' marker errors.
pub fn rms(
    cameras: &[BaCamera],
    wands: &[Isometry3<f64>],
    views: &[BaView],
    wand: &Wand,
) -> (f64, Vec<f64>) {
    let mut sum = vec![(0.0, 0usize); cameras.len()];
    for (v, e) in views.iter().zip(residuals(cameras, wands, views, wand)) {
        if v.active {
            let s = &mut sum[v.camera];
            s.0 += e.iter().map(|e| e * e).sum::<f64>();
            s.1 += 4;
        }
    }
    let (t, n) = sum.iter().fold((0.0, 0), |a, s| (a.0 + s.0, a.1 + s.1));
    let per = sum
        .iter()
        .map(|&(s, n)| if n > 0 { (s / n as f64).sqrt() } else { 0.0 })
        .collect();
    (if n > 0 { (t / n as f64).sqrt() } else { 0.0 }, per)
}

/// The linearised problem: normal-equation blocks, reused from step to step.
struct Normal {
    u: Vec<CamBlock>,
    gc: Vec<SVector<f64, CAMERA_PARAMS>>,
    v: Vec<WandBlock>,
    gf: Vec<SVector<f64, WAND_PARAMS>>,
    /// Per view (in `order`), the camera-wand block.
    w: Vec<CrossBlock>,
}

/// Adjusts `cameras` and `wands` (rig from wand, one per frame index of `views`) to the
/// active `views`.
pub fn adjust(
    cameras: &mut [BaCamera],
    wands: &mut [Isometry3<f64>],
    views: &[BaView],
    wand: &Wand,
    opts: &BaOptions,
) -> BaReport {
    let nc = cameras.len();
    let nf = wands.len();
    if opts.fixed.square {
        for c in cameras.iter_mut() {
            c.intrinsics.fy = c.intrinsics.fx;
        }
    }
    let free: Vec<[bool; CAMERA_PARAMS]> = (0..nc)
        .map(|c| opts.fixed.free(opts.hold_poses || c == opts.gauge))
        .collect();
    // Active views grouped by frame.
    let mut order: Vec<usize> = (0..views.len()).filter(|&i| views[i].active).collect();
    order.sort_by_key(|&i| views[i].frame);
    let mut normal = Normal {
        u: vec![CamBlock::zeros(); nc],
        gc: vec![SVector::zeros(); nc],
        v: vec![WandBlock::zeros(); nf],
        gf: vec![SVector::zeros(); nf],
        w: vec![CrossBlock::zeros(); order.len()],
    };
    let dim = nc * CAMERA_PARAMS;
    let mut s = DMatrix::<f64>::zeros(dim, dim);
    let mut rhs = DVector::<f64>::zeros(dim);
    let mut vinv = vec![WandBlock::zeros(); nf];
    let mut wsum = vec![CrossBlock::zeros(); nc];
    let mut present: Vec<usize> = Vec::with_capacity(nc);
    let mut bf = vec![SVector::<f64, WAND_PARAMS>::zeros(); nf];
    let mut trial_c = cameras.to_vec();
    let mut trial_w = wands.to_vec();

    let initial_cost = cost(cameras, wands, views, wand, opts.huber_px);
    let mut current = initial_cost;
    let mut lambda = 1e-4;
    let mut iterations = 0;
    let mut converged = false;
    'outer: while iterations < opts.max_iterations {
        iterations += 1;
        linearise(
            cameras,
            wands,
            views,
            &order,
            wand,
            opts,
            &free,
            &mut normal,
        );
        loop {
            // Damped wand blocks, inverted.
            for (inv, v) in vinv.iter_mut().zip(&normal.v) {
                let mut b = *v;
                for i in 0..WAND_PARAMS {
                    b[(i, i)] += lambda * b[(i, i)] + 1e-12;
                }
                *inv = b.try_inverse().unwrap_or_else(WandBlock::zeros);
            }
            // Reduced camera system.
            s.fill(0.0);
            for c in 0..nc {
                let mut b = normal.u[c];
                for i in 0..CAMERA_PARAMS {
                    b[(i, i)] += lambda * b[(i, i)];
                }
                s.fixed_view_mut::<CAMERA_PARAMS, CAMERA_PARAMS>(
                    c * CAMERA_PARAMS,
                    c * CAMERA_PARAMS,
                )
                .copy_from(&b);
                rhs.fixed_rows_mut::<CAMERA_PARAMS>(c * CAMERA_PARAMS)
                    .copy_from(&(-normal.gc[c]));
            }
            // Per frame, the views' cross blocks summed per camera first: a frame with many
            // views of one camera (the floor wand's still spell) stays linear in its views.
            let mut start = 0;
            while start < order.len() {
                let f = views[order[start]].frame;
                let mut end = start;
                present.clear();
                while end < order.len() && views[order[end]].frame == f {
                    let c = views[order[end]].camera;
                    if !present.contains(&c) {
                        present.push(c);
                        wsum[c] = CrossBlock::zeros();
                    }
                    wsum[c] += normal.w[end];
                    end += 1;
                }
                for &a in &present {
                    let ya = wsum[a] * vinv[f];
                    let mut r = rhs.fixed_rows_mut::<CAMERA_PARAMS>(a * CAMERA_PARAMS);
                    r += ya * normal.gf[f];
                    for &b in &present {
                        let mut blk = s.fixed_view_mut::<CAMERA_PARAMS, CAMERA_PARAMS>(
                            a * CAMERA_PARAMS,
                            b * CAMERA_PARAMS,
                        );
                        blk -= ya * wsum[b].transpose();
                    }
                }
                start = end;
            }
            // Held parameters: identity rows.
            for (c, free) in free.iter().enumerate() {
                for (i, &fr) in free.iter().enumerate() {
                    if !fr {
                        let k = c * CAMERA_PARAMS + i;
                        s.row_mut(k).fill(0.0);
                        s.column_mut(k).fill(0.0);
                        s[(k, k)] = 1.0;
                        rhs[k] = 0.0;
                    }
                }
            }
            // Jacobi scaling, then Cholesky.
            let d: DVector<f64> = s
                .diagonal()
                .map(|x| if x > 0.0 { 1.0 / x.sqrt() } else { 1.0 });
            for i in 0..dim {
                for j in 0..dim {
                    s[(i, j)] *= d[i] * d[j];
                }
            }
            let scaled = rhs.component_mul(&d);
            let Some(ch) = s.clone().cholesky() else {
                lambda *= 10.0;
                if lambda > 1e12 {
                    break 'outer;
                }
                continue;
            };
            let dc = ch.solve(&scaled).component_mul(&d);

            // Back-substitution and the trial state.
            trial_c.copy_from_slice(cameras);
            for (c, t) in trial_c.iter_mut().enumerate() {
                let x = dc.fixed_rows::<CAMERA_PARAMS>(c * CAMERA_PARAMS);
                let k = &mut t.intrinsics;
                k.fx += x[0];
                k.fy += x[1];
                if opts.fixed.square {
                    k.fy = k.fx;
                }
                k.cx += x[2];
                k.cy += x[3];
                k.distortion.k1 += x[4];
                k.distortion.k2 += x[5];
                k.distortion.k3 += x[6];
                k.distortion.k4 += x[7];
                k.distortion.p1 += x[8];
                k.distortion.p2 += x[9];
                t.camera_from_rig = perturb(
                    &t.camera_from_rig,
                    &Vector3::new(x[10], x[11], x[12]),
                    &Vector3::new(x[13], x[14], x[15]),
                );
            }
            trial_w.copy_from_slice(wands);
            for (b, g) in bf.iter_mut().zip(&normal.gf) {
                *b = -g;
            }
            for (i, &vi) in order.iter().enumerate() {
                let v = &views[vi];
                let x = dc.fixed_rows::<CAMERA_PARAMS>(v.camera * CAMERA_PARAMS);
                bf[v.frame] -= normal.w[i].transpose() * x;
            }
            for f in 0..nf {
                let x = vinv[f] * bf[f];
                trial_w[f] = perturb(
                    &wands[f],
                    &Vector3::new(x[0], x[1], x[2]),
                    &Vector3::new(x[3], x[4], x[5]),
                );
            }
            let next = cost(&trial_c, &trial_w, views, wand, opts.huber_px);
            if next < current {
                cameras.copy_from_slice(&trial_c);
                wands.copy_from_slice(&trial_w);
                let gain = (current - next) / current.max(1e-300);
                current = next;
                lambda = (lambda / 3.0).max(1e-12);
                if gain < opts.tolerance {
                    converged = true;
                    break 'outer;
                }
                break;
            }
            lambda *= 4.0;
            if lambda > 1e12 {
                // No step lowers the cost: a minimum to the precision of the arithmetic.
                converged = true;
                break 'outer;
            }
        }
    }
    let (rms_px, camera_rms_px) = rms(cameras, wands, views, wand);
    BaReport {
        iterations,
        initial_cost,
        final_cost: current,
        converged,
        rms_px,
        camera_rms_px,
    }
}

#[allow(clippy::too_many_arguments)]
fn linearise(
    cameras: &[BaCamera],
    wands: &[Isometry3<f64>],
    views: &[BaView],
    order: &[usize],
    wand: &Wand,
    opts: &BaOptions,
    free: &[[bool; CAMERA_PARAMS]],
    n: &mut Normal,
) {
    n.u.iter_mut().for_each(|b| b.fill(0.0));
    n.gc.iter_mut().for_each(|b| b.fill(0.0));
    n.v.iter_mut().for_each(|b| b.fill(0.0));
    n.gf.iter_mut().for_each(|b| b.fill(0.0));
    for (i, &vi) in order.iter().enumerate() {
        let v = &views[vi];
        let cam = &cameras[v.camera];
        let mut w_blk = CrossBlock::zeros();
        for (m, p) in wand.markers.iter().zip(v.pixels) {
            let Some((q, mut jc, jf)) = project_jac(cam, &wands[v.frame], m) else {
                continue;
            };
            let r = q - p;
            let (_, wt) = huber(r.norm_squared(), opts.huber_px);
            if opts.fixed.square {
                let fy = jc.column(1).clone_owned();
                let mut fx = jc.column_mut(0);
                fx += fy;
            }
            for (k, &fr) in free[v.camera].iter().enumerate() {
                if !fr {
                    jc.column_mut(k).fill(0.0);
                }
            }
            let jct = jc.transpose() * wt;
            n.u[v.camera] += jct * jc;
            n.gc[v.camera] += jct * r;
            let jft = jf.transpose() * wt;
            n.v[v.frame] += jft * jf;
            n.gf[v.frame] += jft * r;
            w_blk += jct * jf;
        }
        n.w[i] = w_blk;
    }
}

/// The rotation matrix's angle to another, degrees.
pub fn angle_deg(a: &Matrix3<f64>, b: &Matrix3<f64>) -> f64 {
    let c = ((a.transpose() * b).trace() - 1.0) / 2.0;
    c.clamp(-1.0, 1.0).acos().to_degrees()
}

#[cfg(test)]
mod tests {
    use nalgebra::{Translation3, UnitQuaternion};

    use super::*;
    use crate::camera::Distortion;

    fn camera() -> BaCamera {
        BaCamera {
            intrinsics: Intrinsics {
                distortion: Distortion {
                    k1: 0.09,
                    k2: -0.17,
                    k3: 0.03,
                    k4: -0.02,
                    p1: 0.001,
                    p2: -0.0008,
                },
                cx: 322.0,
                cy: 195.0,
                ..Intrinsics::pinhole(640, 400, 489.5)
            },
            camera_from_rig: Isometry3::from_parts(
                Translation3::new(0.1, -0.2, 2.5),
                UnitQuaternion::from_euler_angles(0.2, -0.1, 0.4),
            ),
        }
    }

    #[test]
    fn analytic_jacobians_match_finite_differences() {
        let cam = camera();
        let pose = Isometry3::from_parts(
            Translation3::new(0.3, 0.2, 0.1),
            UnitQuaternion::from_euler_angles(0.5, 0.3, -0.8),
        );
        let m = Wand::ESPION.markers[3];
        let (q, jc, jf) = project_jac(&cam, &pose, &m).unwrap();
        let h = 1e-6;
        for k in 0..CAMERA_PARAMS {
            let mut x = SVector::<f64, CAMERA_PARAMS>::zeros();
            x[k] = h;
            let mut c = cam;
            let i = &mut c.intrinsics;
            i.fx += x[0];
            i.fy += x[1];
            i.cx += x[2];
            i.cy += x[3];
            i.distortion.k1 += x[4];
            i.distortion.k2 += x[5];
            i.distortion.k3 += x[6];
            i.distortion.k4 += x[7];
            i.distortion.p1 += x[8];
            i.distortion.p2 += x[9];
            c.camera_from_rig = perturb(
                &c.camera_from_rig,
                &Vector3::new(x[10], x[11], x[12]),
                &Vector3::new(x[13], x[14], x[15]),
            );
            let fd = (project(&c, &pose, &m).unwrap() - q) / h;
            let col = jc.column(k);
            assert!(
                (fd - col).norm() < 1e-3 * (1.0 + col.norm()),
                "camera param {k}"
            );
        }
        for k in 0..WAND_PARAMS {
            let mut x = SVector::<f64, WAND_PARAMS>::zeros();
            x[k] = h;
            let p = perturb(
                &pose,
                &Vector3::new(x[0], x[1], x[2]),
                &Vector3::new(x[3], x[4], x[5]),
            );
            let fd = (project(&cam, &p, &m).unwrap() - q) / h;
            let col = jf.column(k);
            assert!(
                (fd - col).norm() < 1e-3 * (1.0 + col.norm()),
                "wand param {k}"
            );
        }
    }
}
