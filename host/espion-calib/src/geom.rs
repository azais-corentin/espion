//! Small geometry the calibration shares: rotations as vectors, triangulation of rays, rigid
//! and similarity fits between point sets, and the seeded random numbers of RANSAC and the
//! tests.

use nalgebra::{
    Isometry3, Matrix3, Point2, Point3, Rotation3, Translation3, UnitQuaternion, Vector2, Vector3,
};

/// The cross-product matrix of `v`: `skew(v) * w == v × w`.
pub fn skew(v: &Vector3<f64>) -> Matrix3<f64> {
    Matrix3::new(0.0, -v.z, v.y, v.z, 0.0, -v.x, -v.y, v.x, 0.0)
}

/// The rotation of rotation vector `w` (axis times angle, radians).
pub fn exp_so3(w: &Vector3<f64>) -> UnitQuaternion<f64> {
    UnitQuaternion::from_scaled_axis(*w)
}

/// `pose` turned by the small rotation `w` on the left and moved by `t`: the update of a
/// pose in the bundle adjustment (`x' = exp(w) R x + t0 + t`).
pub fn perturb(pose: &Isometry3<f64>, w: &Vector3<f64>, t: &Vector3<f64>) -> Isometry3<f64> {
    Isometry3::from_parts(
        Translation3::from(pose.translation.vector + t),
        exp_so3(w) * pose.rotation,
    )
}

/// The point closest, in the least-squares sense, to the rays `(origin, unit direction)`;
/// `None` when the rays are too close to parallel (fewer than two, or no baseline).
pub fn triangulate_rays<I>(rays: I) -> Option<Point3<f64>>
where
    I: IntoIterator<Item = (Point3<f64>, Vector3<f64>)>,
{
    let mut a = Matrix3::zeros();
    let mut b = Vector3::zeros();
    let mut n = 0;
    for (o, d) in rays {
        let p = Matrix3::identity() - d * d.transpose();
        a += p;
        b += p * o.coords;
        n += 1;
    }
    if n < 2 {
        return None;
    }
    // The smallest eigenvalue of `a` measures the rays' spread in angle; parallel rays leave
    // one direction free.
    let eig = a.symmetric_eigen();
    if eig.eigenvalues.min() < 1e-9 {
        return None;
    }
    a.cholesky().map(|c| Point3::from(c.solve(&b)))
}

/// The ray through normalized point `n` of a camera whose pose is `camera_from_world`: its
/// centre and unit direction in the world.
pub fn ray(camera_from_world: &Isometry3<f64>, n: Vector2<f64>) -> (Point3<f64>, Vector3<f64>) {
    let world_from_camera = camera_from_world.inverse();
    let d = world_from_camera.rotation * Vector3::new(n.x, n.y, 1.0);
    (
        Point3::from(world_from_camera.translation.vector),
        d.normalize(),
    )
}

/// The rigid transform `T` minimising `Σ |T·model_i − measured_i|²` (Kabsch); `None` with
/// fewer than three points or a degenerate set.
pub fn fit_rigid(model: &[Point3<f64>], measured: &[Point3<f64>]) -> Option<Isometry3<f64>> {
    fit(model, measured, false).map(|(t, _)| t)
}

/// The similarity `s·R·x + t` minimising `Σ |s·R·model_i + t − measured_i|²` (Umeyama): the
/// rigid part and the scale `s`.
pub fn fit_similarity(
    model: &[Point3<f64>],
    measured: &[Point3<f64>],
) -> Option<(Isometry3<f64>, f64)> {
    fit(model, measured, true)
}

fn fit(
    model: &[Point3<f64>],
    measured: &[Point3<f64>],
    with_scale: bool,
) -> Option<(Isometry3<f64>, f64)> {
    let n = model.len();
    if n < 3 || n != measured.len() {
        return None;
    }
    let inv = 1.0 / n as f64;
    let cm = model.iter().fold(Vector3::zeros(), |a, p| a + p.coords) * inv;
    let cs = measured.iter().fold(Vector3::zeros(), |a, p| a + p.coords) * inv;
    let mut h = Matrix3::zeros();
    let mut var = 0.0;
    for (m, s) in model.iter().zip(measured) {
        let dm = m.coords - cm;
        h += (s.coords - cs) * dm.transpose();
        var += dm.norm_squared();
    }
    if var < 1e-18 {
        return None;
    }
    let svd = h.svd(true, true);
    let (u, v_t) = (svd.u?, svd.v_t?);
    let mut d = Matrix3::identity();
    if (u * v_t).determinant() < 0.0 {
        d[(2, 2)] = -1.0;
    }
    let r = u * d * v_t;
    let s = if with_scale {
        (svd.singular_values.component_mul(&d.diagonal())).sum() / var
    } else {
        1.0
    };
    let rot = UnitQuaternion::from_rotation_matrix(&Rotation3::from_matrix_unchecked(r));
    let t = cs - s * (rot * cm);
    Some((Isometry3::from_parts(Translation3::from(t), rot), s))
}

/// Distance of point `p` from the line through `a` and `b`, and the parameter of its foot
/// (0 at `a`, 1 at `b`).
pub fn line_distance(a: Point2<f64>, b: Point2<f64>, p: Point2<f64>) -> (f64, f64) {
    let ab = b - a;
    let len2 = ab.norm_squared();
    if len2 <= 0.0 {
        return ((p - a).norm(), 0.0);
    }
    let t = (p - a).dot(&ab) / len2;
    ((p - (a + ab * t)).norm(), t)
}

/// SplitMix64: a small, seeded, reproducible generator (RANSAC samples, test data).
#[derive(Debug, Clone)]
pub struct SplitMix(u64);

impl SplitMix {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Uniform in [0, n); `n` > 0.
    pub fn below(&mut self, n: usize) -> usize {
        (((self.next_u64() >> 32) * n as u64) >> 32) as usize
    }

    /// Standard normal (Box-Muller).
    pub fn normal(&mut self) -> f64 {
        let u = 1.0 - self.uniform();
        let v = self.uniform();
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rigid_and_similarity_fits_recover_a_known_transform() {
        let model = [
            Point3::new(0.0, 0.0, 0.0),
            Point3::new(1.0, 0.0, 0.0),
            Point3::new(0.0, 2.0, 0.0),
            Point3::new(0.3, 0.1, 0.7),
        ];
        let t = Isometry3::from_parts(
            Translation3::new(0.4, -1.0, 2.0),
            UnitQuaternion::from_euler_angles(0.3, -0.7, 1.9),
        );
        let measured: Vec<_> = model.iter().map(|p| t * p).collect();
        let got = fit_rigid(&model, &measured).unwrap();
        assert!((got.to_homogeneous() - t.to_homogeneous()).norm() < 1e-12);
        let scaled: Vec<_> = model
            .iter()
            .map(|p| Point3::from(t * (p.coords * 1.5)))
            .map(|p| p + (t.translation.vector * -0.5))
            .collect();
        let (_, s) = fit_similarity(&model, &scaled).unwrap();
        assert!((s - 1.5).abs() < 1e-12);
    }

    #[test]
    fn rays_through_a_point_meet_there() {
        let p = Point3::new(0.2, 0.5, 1.1);
        let origins = [Point3::new(2.0, 0.0, 2.0), Point3::new(-2.0, 1.0, 2.5)];
        let got = triangulate_rays(origins.iter().map(|o| (*o, (p - o).normalize()))).unwrap();
        assert!((got - p).norm() < 1e-12);
        let o = origins[0];
        assert!(triangulate_rays([(o, Vector3::x()), (o, Vector3::x())]).is_none());
    }
}
