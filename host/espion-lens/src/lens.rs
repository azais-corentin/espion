//! The lens: a pinhole with Brown-Conrady distortion of up to [`MAX_TERMS`] radial terms (the
//! model of `espion-calib`, which has three).

use nalgebra::{Matrix2, Matrix3, Rotation3, SMatrix, Vector2, Vector3};

/// Most radial terms.
pub const MAX_TERMS: usize = 5;
/// Parameters of a lens, in this order: fx, fy, cx, cy, p1, p2, k1..k5.
pub const PARAMS: usize = 6 + MAX_TERMS;

/// A lens in a window of `width` x `height` pixels, pixel centres at integer coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lens {
    pub width: u16,
    pub height: u16,
    pub fx: f64,
    pub fy: f64,
    pub cx: f64,
    pub cy: f64,
    pub p1: f64,
    pub p2: f64,
    /// k1..: the radial factor is `1 + k1 r² + k2 r⁴ + ...` on normalized coordinates.
    pub k: [f64; MAX_TERMS],
}

/// How far two lenses are apart over the picture, pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Apart {
    pub median: f64,
    /// 95 % of the picture is within.
    pub p95: f64,
    /// The worst of the four corners (32 pixels inside them).
    pub corner: f64,
}

impl Lens {
    /// Focal length `f`, centred, no distortion.
    pub fn pinhole(width: u16, height: u16, f: f64) -> Self {
        Self {
            width,
            height,
            fx: f,
            fy: f,
            cx: (f64::from(width) - 1.0) / 2.0,
            cy: (f64::from(height) - 1.0) / 2.0,
            p1: 0.0,
            p2: 0.0,
            k: [0.0; MAX_TERMS],
        }
    }

    pub(crate) fn params(&self) -> [f64; PARAMS] {
        let mut p = [0.0; PARAMS];
        p[..6].copy_from_slice(&[self.fx, self.fy, self.cx, self.cy, self.p1, self.p2]);
        p[6..].copy_from_slice(&self.k);
        p
    }

    pub(crate) fn with_params(&self, p: &[f64; PARAMS]) -> Self {
        let mut k = [0.0; MAX_TERMS];
        k.copy_from_slice(&p[6..]);
        Self {
            fx: p[0],
            fy: p[1],
            cx: p[2],
            cy: p[3],
            p1: p[4],
            p2: p[5],
            k,
            ..*self
        }
    }

    /// The radial factor and its derivative by r², at r² = `r2`.
    fn radial(&self, r2: f64) -> (f64, f64) {
        let (mut q, mut d) = (0.0, 0.0);
        for &k in self.k.iter().rev() {
            d = d * r2 + q;
            q = q * r2 + k;
        }
        (1.0 + r2 * q, q + r2 * d)
    }

    fn distort(&self, n: Vector2<f64>) -> (Vector2<f64>, Matrix2<f64>) {
        let (x, y, r2) = (n.x, n.y, n.norm_squared());
        let (q, dq) = self.radial(r2);
        let (p1, p2) = (self.p1, self.p2);
        let cross = 2.0 * (x * y * dq + p1 * x + p2 * y);
        (
            Vector2::new(
                x * q + 2.0 * p1 * x * y + p2 * (r2 + 2.0 * x * x),
                y * q + p1 * (r2 + 2.0 * y * y) + 2.0 * p2 * x * y,
            ),
            Matrix2::new(
                q + 2.0 * x * x * dq + 2.0 * p1 * y + 6.0 * p2 * x,
                cross,
                cross,
                q + 2.0 * y * y * dq + 6.0 * p1 * y + 2.0 * p2 * x,
            ),
        )
    }

    /// The pixel of normalized point `n` (`x / z`, `y / z` in the camera's axes).
    pub fn pixel(&self, n: Vector2<f64>) -> Vector2<f64> {
        let (d, _) = self.distort(n);
        Vector2::new(self.fx * d.x + self.cx, self.fy * d.y + self.cy)
    }

    /// [`pixel`](Self::pixel) with its derivatives by `n` and by the parameters.
    pub(crate) fn linear(
        &self,
        n: Vector2<f64>,
    ) -> (Vector2<f64>, Matrix2<f64>, SMatrix<f64, 2, PARAMS>) {
        let (d, dn) = self.distort(n);
        let (x, y, r2) = (n.x, n.y, n.norm_squared());
        let mut j = SMatrix::<f64, 2, PARAMS>::zeros();
        j[(0, 0)] = d.x;
        j[(1, 1)] = d.y;
        j[(0, 2)] = 1.0;
        j[(1, 3)] = 1.0;
        j[(0, 4)] = self.fx * 2.0 * x * y;
        j[(1, 4)] = self.fy * (r2 + 2.0 * y * y);
        j[(0, 5)] = self.fx * (r2 + 2.0 * x * x);
        j[(1, 5)] = self.fy * 2.0 * x * y;
        let mut r = 1.0;
        for t in 0..MAX_TERMS {
            r *= r2;
            j[(0, 6 + t)] = self.fx * x * r;
            j[(1, 6 + t)] = self.fy * y * r;
        }
        let f = Matrix2::new(self.fx, 0.0, 0.0, self.fy);
        (
            Vector2::new(self.fx * d.x + self.cx, self.fy * d.y + self.cy),
            f * dn,
            j,
        )
    }

    /// The normalized point of pixel `p`, by Newton's method; `None` where the lens has none.
    pub fn normalized(&self, p: Vector2<f64>) -> Option<Vector2<f64>> {
        let d = Vector2::new((p.x - self.cx) / self.fx, (p.y - self.cy) / self.fy);
        let mut n = d;
        for _ in 0..50 {
            let (at, j) = self.distort(n);
            let e = at - d;
            if e.norm_squared() < 1e-22 {
                return Some(n);
            }
            let step = j.try_inverse()? * e;
            // A step longer than the point itself overshoots a turning radial curve.
            let limit = 0.2 / step.norm().max(0.2);
            n -= step * limit;
        }
        None
    }

    /// The same lens in the 2x2 binned window.
    pub fn binned(&self) -> Self {
        Self {
            width: self.width / 2,
            height: self.height / 2,
            fx: self.fx / 2.0,
            fy: self.fy / 2.0,
            cx: (self.cx + 0.5) / 2.0 - 0.5,
            cy: (self.cy + 0.5) / 2.0 - 0.5,
            ..*self
        }
    }

    /// The angle between the rays of two pixels, degrees.
    fn angle(&self, a: Vector2<f64>, b: Vector2<f64>) -> Option<f64> {
        let (a, b) = (self.normalized(a)?.push(1.0), self.normalized(b)?.push(1.0));
        Some(a.angle(&b).to_degrees())
    }

    /// The field of view across, down and corner to corner, degrees.
    pub fn field(&self) -> Option<[f64; 3]> {
        let (w, h) = (f64::from(self.width) - 1.0, f64::from(self.height) - 1.0);
        Some([
            self.angle(Vector2::new(0.0, self.cy), Vector2::new(w, self.cy))?,
            self.angle(Vector2::new(self.cx, 0.0), Vector2::new(self.cx, h))?,
            self.angle(Vector2::zeros(), Vector2::new(w, h))?,
        ])
    }

    /// How far `self` is from `other`: the rays of `self`'s pixels put through `other`, after the
    /// rotation that fits them best (turning the camera undoes it, so it is no lens error).
    /// `None` when one of them does not cover the picture.
    pub fn apart(&self, other: &Self) -> Option<Apart> {
        const STEP: usize = 40;
        const IN: usize = 32;
        let (w, h) = (usize::from(self.width), usize::from(self.height));
        let mut at: Vec<Vector2<f64>> = (IN..=h - 1 - IN)
            .step_by(STEP)
            .flat_map(|y| (IN..=w - 1 - IN).step_by(STEP).map(move |x| (x, y)))
            .map(|(x, y)| Vector2::new(x as f64, y as f64))
            .collect();
        let grid = at.len();
        for x in [IN, w - 1 - IN] {
            for y in [IN, h - 1 - IN] {
                at.push(Vector2::new(x as f64, y as f64));
            }
        }
        let rays: Vec<Vector3<f64>> = at
            .iter()
            .map(|p| self.normalized(*p).map(|n| n.push(1.0)))
            .collect::<Option<_>>()?;
        let mut turn = Rotation3::identity();
        let error = |turn: &Rotation3<f64>| -> Vec<f64> {
            rays.iter()
                .zip(&at)
                .map(|(r, p)| {
                    let q = turn * r;
                    (other.pixel(q.xy() / q.z) - p).norm()
                })
                .collect()
        };
        for _ in 0..8 {
            let (mut a, mut b) = (Matrix3::zeros(), Vector3::zeros());
            for (r, p) in rays.iter().zip(&at) {
                let q = turn * r;
                let n = q.xy() / q.z;
                let (u, dn, _) = other.linear(n);
                let e = u - p;
                let j = dn * by_point(&q) * -q.cross_matrix();
                // The bulk of the picture decides, not a corner that is off.
                let weight = 1.0 / e.norm().max(0.05);
                a += j.transpose() * j * weight;
                b += j.transpose() * e * weight;
            }
            let step = a.cholesky()?.solve(&b);
            turn = Rotation3::new(-step) * turn;
            if step.norm() < 1e-10 {
                break;
            }
        }
        let mut e = error(&turn);
        let corner = e.split_off(grid).into_iter().fold(0.0, f64::max);
        e.sort_by(f64::total_cmp);
        Some(Apart {
            median: e[grid / 2],
            p95: e[grid * 95 / 100],
            corner,
        })
    }
}

/// The derivative of `(x / z, y / z)` by the point `q`.
pub(crate) fn by_point(q: &Vector3<f64>) -> SMatrix<f64, 2, 3> {
    let z = 1.0 / q.z;
    SMatrix::<f64, 2, 3>::new(z, 0.0, -q.x * z * z, 0.0, z, -q.y * z * z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim;

    #[test]
    fn normalized_inverts_pixel_up_to_the_corners() {
        let l = sim::lens();
        for p in [[0.0, 0.0], [1279.0, 799.0], [640.0, 400.0], [20.0, 780.0]] {
            let p = Vector2::from(p);
            let n = l.normalized(p).expect("in the picture");
            assert!((l.pixel(n) - p).norm() < 1e-6, "{p:?}");
        }
    }

    #[test]
    fn derivatives_match_differences() {
        let l = sim::lens();
        let n = Vector2::new(0.31, -0.22);
        let (_, dn, dp) = l.linear(n);
        let h = 1e-6;
        for i in 0..2 {
            let mut e = Vector2::zeros();
            e[i] = h;
            let d = (l.pixel(n + e) - l.pixel(n - e)) / (2.0 * h);
            assert!((d - dn.column(i)).norm() < 1e-5);
        }
        for i in 0..PARAMS {
            let (mut a, mut b) = (l.params(), l.params());
            a[i] += h;
            b[i] -= h;
            let d = (l.with_params(&a).pixel(n) - l.with_params(&b).pixel(n)) / (2.0 * h);
            assert!((d - dp.column(i)).norm() < 1e-4, "parameter {i}");
        }
    }

    #[test]
    fn apart_ignores_a_turned_camera_but_not_a_longer_lens() {
        let l = sim::lens();
        let same = l.apart(&l).expect("covers");
        assert!(same.corner < 1e-6, "{same:?}");
        // 0.1 % longer: 0.4 px at 400 px from the centre.
        let longer = Lens {
            fx: l.fx * 1.001,
            fy: l.fy * 1.001,
            ..l
        };
        let d = l.apart(&longer).expect("covers");
        assert!(d.median > 0.2 && d.corner > 0.5, "{d:?}");
    }
}
