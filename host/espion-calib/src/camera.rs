//! The camera model every espion host crate shares: a pinhole with Brown-Conrady distortion
//! (OpenCV's convention: radial k1 to k4, tangential p1, p2), and the camera's pose in the
//! world.
//!
//! Conventions:
//! - **Pixels**: centres at integer coordinates (the blobs' convention, `docs/protocol.md`,
//!   "Position"), x to the right, y down; in the sensor window the camera streams.
//! - **Camera frame**: x right, y down, z along the optical axis out of the lens (as the
//!   board's gravity vector, `ImuState`).
//! - **World frame**: metres, z up.
//! - **Normalized coordinates**: `(x, y) = (X / Z, Y / Z)` of a point in the camera frame,
//!   before distortion.

use std::{fmt, str::FromStr};

use nalgebra::{Isometry3, Point2, Point3, Unit, Vector2, Vector3};
use serde::{Deserialize, Serialize};

/// A board's Ethernet MAC: the identity of its camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Mac(pub [u8; 6]);

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.0;
        write!(
            f,
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            m[0], m[1], m[2], m[3], m[4], m[5]
        )
    }
}

/// Why a MAC did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadMac(pub String);

impl fmt::Display for BadMac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a MAC (six hex bytes, colon-separated): {}", self.0)
    }
}

impl std::error::Error for BadMac {}

impl FromStr for Mac {
    type Err = BadMac;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || BadMac(s.to_owned());
        let mut m = [0u8; 6];
        let mut parts = s.split(':');
        for b in &mut m {
            let p = parts.next().ok_or_else(bad)?;
            if p.len() != 2 {
                return Err(bad());
            }
            *b = u8::from_str_radix(p, 16).map_err(|_| bad())?;
        }
        if parts.next().is_some() {
            return Err(bad());
        }
        Ok(Self(m))
    }
}

impl Serialize for Mac {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Mac {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// The cameras' lens at 1280 × 800: the mean of three measured by `espion-lens` (2026-12-25, visible
/// light, no protective film). Focal length, px: each within 0.3 % of it.
pub const LENS_F_PX: f64 = 969.4;
/// Its radial distortion. The four terms belong together: dropping one spoils the others.
pub const LENS: Distortion = Distortion {
    k1: 0.2746,
    k2: -1.4760,
    k3: 3.3863,
    k4: -2.7445,
    p1: 0.0,
    p2: 0.0,
};

/// Brown-Conrady distortion of normalized coordinates (OpenCV's model and names, but its k4 is the
/// next term of the same polynomial here, not the rational model's).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Distortion {
    pub k1: f64,
    pub k2: f64,
    pub k3: f64,
    pub k4: f64,
    pub p1: f64,
    pub p2: f64,
}

impl Distortion {
    fn radial(&self, r2: f64) -> f64 {
        1.0 + r2 * (self.k1 + r2 * (self.k2 + r2 * (self.k3 + r2 * self.k4)))
    }

    /// The distorted point of normalized point `n`.
    pub fn apply(&self, n: Vector2<f64>) -> Vector2<f64> {
        let (x, y) = (n.x, n.y);
        let r2 = x * x + y * y;
        let radial = self.radial(r2);
        Vector2::new(
            x * radial + 2.0 * self.p1 * x * y + self.p2 * (r2 + 2.0 * x * x),
            y * radial + self.p1 * (r2 + 2.0 * y * y) + 2.0 * self.p2 * x * y,
        )
    }

    /// The Jacobian of [`apply`](Self::apply) at `n`, row-major `[[dx/dx, dx/dy], [dy/dx,
    /// dy/dy]]`.
    pub fn jacobian(&self, n: Vector2<f64>) -> [[f64; 2]; 2] {
        let (x, y) = (n.x, n.y);
        let r2 = x * x + y * y;
        let radial = self.radial(r2);
        // d(radial)/d(r2)
        let dr = self.k1 + r2 * (2.0 * self.k2 + r2 * (3.0 * self.k3 + r2 * 4.0 * self.k4));
        [
            [
                radial + 2.0 * x * x * dr + 2.0 * self.p1 * y + 6.0 * self.p2 * x,
                2.0 * x * y * dr + 2.0 * self.p1 * x + 2.0 * self.p2 * y,
            ],
            [
                2.0 * x * y * dr + 2.0 * self.p1 * x + 2.0 * self.p2 * y,
                radial + 2.0 * y * y * dr + 6.0 * self.p1 * y + 2.0 * self.p2 * x,
            ],
        ]
    }

    /// The normalized point whose distorted point is `d`, by Newton's method from `d`; `None`
    /// when it does not converge to 1e-12 within 30 steps (far outside the lens's field).
    pub fn remove(&self, d: Vector2<f64>) -> Option<Vector2<f64>> {
        let mut n = d;
        for _ in 0..30 {
            let e = self.apply(n) - d;
            if e.norm_squared() < 1e-24 {
                return (n.norm_squared() < self.max_r2()).then_some(n);
            }
            let j = self.jacobian(n);
            let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
            if det.abs() < 1e-12 {
                return None;
            }
            n -= Vector2::new(
                (j[1][1] * e.x - j[0][1] * e.y) / det,
                (-j[1][0] * e.x + j[0][0] * e.y) / det,
            );
        }
        ((self.apply(n) - d).norm_squared() < 1e-20 && n.norm_squared() < self.max_r2())
            .then_some(n)
    }

    /// The squared normalized radius up to which the radial distortion is monotonic: where
    /// `d(r · radial)/dr = 1 + 3 k1 r² + 5 k2 r⁴ + 7 k3 r⁶ + 9 k4 r⁸` first reaches 0 (searched up to
    /// r² = 4, about 63° off the axis); infinite when it stays positive. Beyond it the model
    /// folds points back towards the centre, so they have no pixel.
    pub fn max_r2(&self) -> f64 {
        let slope = |u: f64| {
            let high = 7.0 * self.k3 + u * 9.0 * self.k4;
            1.0 + u * (3.0 * self.k1 + u * (5.0 * self.k2 + u * high))
        };
        const STEP: f64 = 0.05;
        let mut lo = 0.0;
        while lo < 4.0 {
            let hi = lo + STEP;
            if slope(hi) <= 0.0 {
                let (mut a, mut b) = (lo, hi);
                for _ in 0..40 {
                    let m = 0.5 * (a + b);
                    if slope(m) > 0.0 { a = m } else { b = m }
                }
                return a;
            }
            lo = hi;
        }
        f64::INFINITY
    }
}

/// A camera's intrinsics in one sensor window: its size, the pinhole and the distortion.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Intrinsics {
    /// The window the intrinsics hold for, pixels.
    pub width: u16,
    pub height: u16,
    /// Focal lengths, pixels.
    pub fx: f64,
    pub fy: f64,
    /// Principal point, pixels (pixel centres at integer coordinates).
    pub cx: f64,
    pub cy: f64,
    pub distortion: Distortion,
}

impl Intrinsics {
    /// Square pixels of focal length `f`, the principal point at the window's centre, no
    /// distortion.
    pub fn pinhole(width: u16, height: u16, f: f64) -> Self {
        Self {
            width,
            height,
            fx: f,
            fy: f,
            cx: (f64::from(width) - 1.0) / 2.0,
            cy: (f64::from(height) - 1.0) / 2.0,
            distortion: Distortion::default(),
        }
    }

    /// The pixel of normalized point `n`.
    pub fn pixel(&self, n: Vector2<f64>) -> Point2<f64> {
        let d = self.distortion.apply(n);
        Point2::new(self.fx * d.x + self.cx, self.fy * d.y + self.cy)
    }

    /// The normalized point of pixel `p`; `None` far outside the lens's field
    /// ([`Distortion::remove`]).
    pub fn normalized(&self, p: Point2<f64>) -> Option<Vector2<f64>> {
        self.distortion.remove(Vector2::new(
            (p.x - self.cx) / self.fx,
            (p.y - self.cy) / self.fy,
        ))
    }

    /// `p` is inside the window (pixel centres from 0 to size − 1, plus half a pixel).
    pub fn contains(&self, p: Point2<f64>) -> bool {
        p.x >= -0.5
            && p.y >= -0.5
            && p.x <= f64::from(self.width) - 0.5
            && p.y <= f64::from(self.height) - 0.5
    }

    /// The same camera in the 2x2 binned window (half the size): focal lengths halved, the
    /// principal point mapped with pixel centres at integer coordinates; the distortion, in
    /// normalized coordinates, is unchanged.
    pub fn binned(&self) -> Self {
        Self {
            width: self.width / 2,
            height: self.height / 2,
            fx: self.fx / 2.0,
            fy: self.fy / 2.0,
            cx: (self.cx + 0.5) / 2.0 - 0.5,
            cy: (self.cy + 0.5) / 2.0 - 0.5,
            distortion: self.distortion,
        }
    }
}

/// A camera: its board's MAC, its intrinsics and its pose (world from camera: a camera-frame
/// point `p` is at `pose * p` in the world; the camera's centre is `pose.translation`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub mac: Mac,
    pub intrinsics: Intrinsics,
    pub pose: Isometry3<f64>,
}

impl Camera {
    /// The camera's centre in the world.
    pub fn centre(&self) -> Point3<f64> {
        Point3::from(self.pose.translation.vector)
    }

    /// World point `p` in the camera frame.
    pub fn to_camera(&self, p: &Point3<f64>) -> Point3<f64> {
        self.pose.inverse_transform_point(p)
    }

    /// The pixel world point `p` lands on; `None` behind the camera (or on its plane) or
    /// beyond the distortion's monotonic range ([`Distortion::max_r2`]), where the model would
    /// fold it back into the picture. The pixel may be outside the window
    /// ([`Intrinsics::contains`]).
    pub fn project(&self, p: &Point3<f64>) -> Option<Point2<f64>> {
        let c = self.to_camera(p);
        if c.z <= 1e-9 {
            return None;
        }
        let n = Vector2::new(c.x / c.z, c.y / c.z);
        (n.norm_squared() < self.intrinsics.distortion.max_r2()).then(|| self.intrinsics.pixel(n))
    }

    /// The ray through pixel `p`: the camera's centre and a unit direction in the world;
    /// `None` far outside the lens's field.
    pub fn ray(&self, p: Point2<f64>) -> Option<(Point3<f64>, Unit<Vector3<f64>>)> {
        let n = self.intrinsics.normalized(p)?;
        let dir = self.pose.rotation * Vector3::new(n.x, n.y, 1.0);
        Some((self.centre(), Unit::new_normalize(dir)))
    }

    /// The camera's optical axis in the world (unit).
    pub fn axis(&self) -> Unit<Vector3<f64>> {
        Unit::new_normalize(self.pose.rotation * Vector3::z())
    }
}

#[cfg(test)]
mod tests {
    use nalgebra::{Translation3, UnitQuaternion};

    use super::*;

    fn lens() -> Intrinsics {
        Intrinsics {
            distortion: Distortion {
                p1: 0.001,
                p2: -0.0007,
                ..LENS
            },
            cx: 641.3,
            cy: 398.2,
            ..Intrinsics::pinhole(1280, 800, LENS_F_PX)
        }
    }

    #[test]
    fn mac_round_trips_through_text() {
        let m = Mac([0x80, 0xf1, 0xb2, 0xda, 0xe4, 0x67]);
        assert_eq!(m.to_string(), "80:f1:b2:da:e4:67");
        assert_eq!("80:F1:b2:da:e4:67".parse::<Mac>(), Ok(m));
        assert!("80:f1:b2:da:e4".parse::<Mac>().is_err());
        assert!("80:f1:b2:da:e4:67:00".parse::<Mac>().is_err());
        assert!("80:f1:b2:da:e4:6".parse::<Mac>().is_err());
    }

    #[test]
    fn undistortion_inverts_distortion_over_the_window() {
        let k = lens();
        for (u, v) in [(0.0, 0.0), (1279.0, 799.0), (640.0, 400.0), (100.0, 700.0)] {
            let p = Point2::new(u, v);
            let n = k.normalized(p).expect("converges in the window");
            assert!((k.pixel(n) - p).norm() < 1e-9, "{u} {v}");
        }
    }

    #[test]
    fn points_beyond_the_monotonic_range_have_no_pixel() {
        // Two radial terms: the limit solves 1 + 3 k1 u + 5 k2 u² = 0.
        let (k1, k2) = (0.093, -0.18);
        let k = Intrinsics {
            distortion: Distortion {
                k1,
                k2,
                ..Distortion::default()
            },
            ..lens()
        };
        let r2 = k.distortion.max_r2();
        let u = (-3.0 * k1 - (9.0 * k1 * k1 - 20.0 * k2).sqrt()) / (10.0 * k2);
        assert!((r2 - u).abs() < 1e-9, "{r2} {u}");
        let cam = Camera {
            mac: Mac::default(),
            intrinsics: k,
            pose: Isometry3::identity(),
        };
        let r = r2.sqrt();
        assert!(cam.project(&Point3::new(0.99 * r, 0.0, 1.0)).is_some());
        assert!(cam.project(&Point3::new(1.5, 0.0, 1.0)).is_none());
        assert_eq!(Distortion::default().max_r2(), f64::INFINITY);
    }

    #[test]
    fn distortion_jacobian_matches_finite_differences() {
        let d = lens().distortion;
        let n = Vector2::new(0.41, -0.27);
        let j = d.jacobian(n);
        let h = 1e-7;
        for (c, dn) in [Vector2::new(h, 0.0), Vector2::new(0.0, h)]
            .iter()
            .enumerate()
        {
            let fd = (d.apply(n + dn) - d.apply(n - dn)) / (2.0 * h);
            assert!((fd.x - j[0][c]).abs() < 1e-6 && (fd.y - j[1][c]).abs() < 1e-6);
        }
    }

    #[test]
    fn a_point_projects_onto_the_ray_through_its_pixel() {
        let cam = Camera {
            mac: Mac::default(),
            intrinsics: lens(),
            pose: Isometry3::from_parts(
                Translation3::new(1.9, -1.9, 2.4),
                UnitQuaternion::from_euler_angles(2.2, 0.1, 0.7),
            ),
        };
        let (o, d) = cam.ray(Point2::new(300.0, 500.0)).expect("a ray");
        let p = o + d.into_inner() * 3.7;
        let back = cam.project(&p).expect("in front");
        assert!((back - Point2::new(300.0, 500.0)).norm() < 1e-9);
        assert!(cam.project(&(o - d.into_inner())).is_none());
    }

    #[test]
    fn binning_halves_the_window_about_pixel_centres() {
        let k = Intrinsics::pinhole(1280, 800, 979.0);
        let b = k.binned();
        assert_eq!((b.width, b.height), (640, 400));
        assert_eq!((b.cx, b.cy), (319.5, 199.5));
        assert_eq!(b.fx, 489.5);
    }
}
