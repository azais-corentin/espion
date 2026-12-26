//! Triangulation of one marker from its blobs in two or more cameras: a linear estimate (DLT
//! on undistorted normalized coordinates), then Gauss-Newton on the reprojection error in
//! pixels through the full camera model (distortion included), with a Huber loss.

use espion_calib::Camera;
use nalgebra::{Matrix3, Point2, Point3, SMatrix, Vector2, Vector3};

/// One view of a marker: the camera and the blob's centre, pixels.
#[derive(Debug, Clone, Copy)]
pub struct View<'a> {
    pub camera: &'a Camera,
    pub pixel: Point2<f64>,
}

/// A triangulated point and how well its views agree.
#[derive(Debug, Clone, PartialEq)]
pub struct Triangulated {
    pub point: Point3<f64>,
    /// Each view's reprojection error, pixels, in the views' order.
    pub residuals: Vec<f64>,
    /// Root mean square of the residuals, pixels.
    pub rms: f64,
    /// What the views tell of the point: the inverse of its covariance for a noise of 1 px (m⁻²). Weak
    /// along the views' rays, most of all when they are nearly parallel.
    pub info: Matrix3<f64>,
}

/// Huber's threshold on a view's reprojection error, pixels: beyond it a view weighs less.
const HUBER_PX: f64 = 1.0;
/// Gauss-Newton steps at most.
const STEPS: usize = 10;

/// The marker seen in `views` (at least 2); `None` when the views do not determine a point in
/// front of every camera (parallel rays, a point behind one).
pub fn triangulate(views: &[View<'_>]) -> Option<Triangulated> {
    if views.len() < 2 {
        return None;
    }
    let mut x = linear(views)?;
    let mut info = Matrix3::zeros();
    for _ in 0..STEPS {
        let mut jtj = Matrix3::<f64>::zeros();
        let mut jtr = Vector3::<f64>::zeros();
        for v in views {
            let (r, j) = residual(v, &x)?;
            let e = r.norm();
            let w = if e <= HUBER_PX { 1.0 } else { HUBER_PX / e };
            jtj += w * j.transpose() * j;
            jtr += w * j.transpose() * r;
        }
        let step = jtj.cholesky()?.solve(&(-jtr));
        info = jtj;
        x += step;
        if step.norm() < 1e-9 {
            break;
        }
    }
    let residuals = views
        .iter()
        .map(|v| residual(v, &x).map(|(r, _)| r.norm()))
        .collect::<Option<Vec<_>>>()?;
    let rms = (residuals.iter().map(|r| r * r).sum::<f64>() / residuals.len() as f64).sqrt();
    Some(Triangulated {
        point: x,
        residuals,
        rms,
        info,
    })
}

/// The linear estimate: each view's undistorted normalized point `n` gives two rows of
/// `n × (P X) = 0` with `P = [Rᵀ | −Rᵀ C]`; the point is the right singular vector of the
/// smallest singular value.
fn linear(views: &[View<'_>]) -> Option<Point3<f64>> {
    let mut ata = SMatrix::<f64, 4, 4>::zeros();
    for v in views {
        let n = v.camera.intrinsics.normalized(v.pixel)?;
        let rt = v.camera.pose.rotation.inverse().to_rotation_matrix();
        let t = -(rt * v.camera.pose.translation.vector);
        let row = |i: usize| nalgebra::RowVector4::new(rt[(i, 0)], rt[(i, 1)], rt[(i, 2)], t[i]);
        let (p1, p2, p3) = (row(0), row(1), row(2));
        for r in [p3 * n.x - p1, p3 * n.y - p2] {
            ata += r.transpose() * r;
        }
    }
    let eig = ata.symmetric_eigen();
    let (i, _) = eig
        .eigenvalues
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))?;
    let h = eig.eigenvectors.column(i);
    (h[3].abs() > 1e-12).then(|| Point3::new(h[0] / h[3], h[1] / h[3], h[2] / h[3]))
}

/// The view's reprojection residual (projected minus observed, pixels) at `x` and its
/// Jacobian against `x`; `None` with `x` behind the camera.
pub(crate) fn residual(
    v: &View<'_>,
    x: &Point3<f64>,
) -> Option<(Vector2<f64>, SMatrix<f64, 2, 3>)> {
    let cam = v.camera;
    let k = &cam.intrinsics;
    let c = cam.to_camera(x);
    if c.z <= 1e-9 {
        return None;
    }
    let n = Vector2::new(c.x / c.z, c.y / c.z);
    let p = k.pixel(n);
    let jd = k.distortion.jacobian(n);
    // d pixel / d n
    let dp_dn = SMatrix::<f64, 2, 2>::new(
        k.fx * jd[0][0],
        k.fx * jd[0][1],
        k.fy * jd[1][0],
        k.fy * jd[1][1],
    );
    // d n / d c
    let iz = 1.0 / c.z;
    let dn_dc = SMatrix::<f64, 2, 3>::new(iz, 0.0, -c.x * iz * iz, 0.0, iz, -c.y * iz * iz);
    // d c / d x = Rᵀ
    let rt = cam
        .pose
        .rotation
        .inverse()
        .to_rotation_matrix()
        .into_inner();
    Some((p - v.pixel, dp_dn * dn_dc * rt))
}

#[cfg(test)]
mod tests {
    use espion_calib::{Distortion, Intrinsics, Mac};
    use nalgebra::{Isometry3, Point3, Vector3};

    use super::*;

    /// A camera at `at` looking at `target`, z up in the world.
    fn camera(at: Point3<f64>, target: Point3<f64>) -> Camera {
        let z = (target - at).normalize();
        let x = z.cross(&Vector3::z()).normalize();
        let y = z.cross(&x);
        let r = nalgebra::Rotation3::from_matrix_unchecked(Matrix3::from_columns(&[x, y, z]));
        Camera {
            mac: Mac::default(),
            intrinsics: Intrinsics {
                distortion: Distortion {
                    k1: 0.093,
                    k2: -0.18,
                    ..Distortion::default()
                },
                ..Intrinsics::pinhole(640, 400, 489.5)
            },
            pose: Isometry3::from_parts(at.coords.into(), r.into()),
        }
    }

    fn rig() -> Vec<Camera> {
        let c = Point3::new(0.0, 0.0, 1.25);
        vec![
            camera(Point3::new(1.9, 1.9, 2.4), c),
            camera(Point3::new(-1.9, 1.9, 2.4), c),
            camera(Point3::new(-1.9, -1.9, 2.4), c),
            camera(Point3::new(1.9, -1.9, 2.4), c),
        ]
    }

    #[test]
    fn exact_views_give_the_point_back() {
        let cams = rig();
        let p = Point3::new(0.3, -0.4, 1.1);
        let views: Vec<_> = cams
            .iter()
            .map(|c| View {
                camera: c,
                pixel: c.project(&p).unwrap(),
            })
            .collect();
        let t = triangulate(&views).unwrap();
        assert!((t.point - p).norm() < 1e-9, "{:?}", t.point);
        assert!(t.rms < 1e-6);
    }

    #[test]
    fn one_wrong_view_weighs_less_than_the_others() {
        let cams = rig();
        let p = Point3::new(-0.2, 0.5, 0.8);
        let mut views: Vec<_> = cams
            .iter()
            .map(|c| View {
                camera: c,
                pixel: c.project(&p).unwrap(),
            })
            .collect();
        views[2].pixel += Vector2::new(6.0, -4.0);
        let t = triangulate(&views).unwrap();
        let worst = t
            .residuals
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert_eq!(worst, 2);
        assert!((t.point - p).norm() < 0.01, "{:?}", t.point);
    }
}
