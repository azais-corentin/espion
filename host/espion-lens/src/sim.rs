//! The board through a known lens: corners and pictures of frames taken from anywhere, for the
//! tests and the simulated camera.

use std::thread;

use nalgebra::{Isometry3, Rotation3, Translation3, UnitQuaternion, Vector2, Vector3};

use crate::{
    board::Board,
    detect::Corner,
    lens::Lens,
    solve::{Screen, project},
};

/// Small random numbers that are the same every run (SplitMix64).
#[derive(Debug, Clone)]
pub struct Random(pub u64);

impl Random {
    pub fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A normal deviate.
    pub fn normal(&mut self) -> f64 {
        let r = (-2.0 * (1.0 - self.unit()).ln()).sqrt();
        r * (std::f64::consts::TAU * self.unit()).cos()
    }
}

/// The lens of camera 78:74 with its protective film on, as measured on 2026-12-25 from 12 still
/// positions: its distortion needs four radial terms.
pub fn lens() -> Lens {
    Lens {
        fx: 971.59,
        fy: 971.93,
        cx: 653.83,
        cy: 405.47,
        p1: -0.000_809,
        p2: -0.000_427,
        k: [0.2789, -1.4849, 3.3677, -2.6931, 0.0],
        ..Lens::pinhole(1280, 800, 979.0)
    }
}

/// A laptop's screen, bent by about 1 mm.
pub fn screen() -> Screen {
    Screen {
        shape: [0.002, -0.001, 0.004, 0.0, 0.0, 0.0005, 0.0, -0.001],
    }
}

/// Where a hand holds the camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hold {
    /// The point of the screen it looks at (halves of the screen's width from the middle).
    pub at: Vector2<f64>,
    /// Its distance from there.
    pub distance: f64,
    /// Where it looks from: how far off the straight view, and to which side (0: from the right,
    /// 90: from below), degrees.
    pub tilt: f64,
    pub side: f64,
    /// How far it is turned about its own axis, degrees.
    pub turn: f64,
}

impl Hold {
    /// The pose: camera from screen.
    pub fn pose(&self) -> Isometry3<f64> {
        let (tilt, side) = (self.tilt.to_radians(), self.side.to_radians());
        // From the eye to the point looked at, in the screen's axes (z away from the viewer).
        let look = Vector3::new(
            -tilt.sin() * side.cos(),
            -tilt.sin() * side.sin(),
            tilt.cos(),
        );
        // The camera's axes, untwisted: the shortest turn from the straight view.
        let level =
            Rotation3::rotation_between(&Vector3::z(), &look).unwrap_or_else(Rotation3::identity);
        let turn = Rotation3::from_axis_angle(&Vector3::z_axis(), self.turn.to_radians());
        let rotation = (level * turn).inverse();
        let eye = self.at.push(0.0) - look * self.distance;
        Isometry3::from_parts(
            Translation3::from(rotation * -eye),
            UnitQuaternion::from_rotation_matrix(&rotation),
        )
    }
}

/// The corners a camera at `pose` sees, each off by `noise` pixels per axis.
pub fn corners(
    board: &Board,
    lens: &Lens,
    screen: &Screen,
    pose: &Isometry3<f64>,
    noise: f64,
    random: &mut Random,
) -> Vec<Corner> {
    let (w, h) = (f64::from(lens.width), f64::from(lens.height));
    board
        .corners()
        .filter_map(|(c, r)| {
            let screen_point = board.corner(c, r);
            // Far outside the picture the distortion folds back into it.
            let q =
                pose.rotation * screen.point(screen_point, &eye(pose)) + pose.translation.vector;
            if q.z <= 0.0 || q.xy().norm() > 0.85 * q.z {
                return None;
            }
            let p = project(lens, screen, pose, screen_point)?;
            (p.x > 8.0 && p.y > 8.0 && p.x < w - 9.0 && p.y < h - 9.0).then(|| Corner {
                id: (c, r),
                pixel: p + Vector2::new(random.normal(), random.normal()) * noise,
            })
        })
        .collect()
}

fn eye(pose: &Isometry3<f64>) -> Vector3<f64> {
    -(pose.rotation.inverse() * pose.translation.vector)
}

/// Takes pictures of the board with one lens.
pub struct Camera {
    board: Board,
    screen: Screen,
    width: usize,
    height: usize,
    /// The ray of each pixel's four sub-pixels.
    rays: Vec<Option<Vector2<f64>>>,
    /// Of each pixel, how much of the light in the middle arrives.
    shade: Vec<f32>,
}

impl Camera {
    /// `corner` is how much of the light in the middle arrives in the picture's corners.
    pub fn new(board: Board, lens: &Lens, screen: Screen, corner: f64) -> Self {
        let (w, h) = (usize::from(lens.width), usize::from(lens.height));
        let half = (w as f64).hypot(h as f64) / 2.0;
        let mut rays = Vec::with_capacity(4 * w * h);
        let mut shade = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                for (dx, dy) in [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
                    rays.push(lens.normalized(Vector2::new(x as f64 + dx, y as f64 + dy)));
                }
                let r = (x as f64 - w as f64 / 2.0).hypot(y as f64 - h as f64 / 2.0) / half;
                shade.push(corner.powf(r * r) as f32);
            }
        }
        Self {
            board,
            screen,
            width: w,
            height: h,
            rays,
            shade,
        }
    }

    /// The picture from `pose`: white is `white` in the middle, the noise `noise` (8-bit steps).
    pub fn picture(
        &self,
        pose: &Isometry3<f64>,
        white: f64,
        noise: f64,
        random: &mut Random,
    ) -> Vec<u8> {
        let to_screen = pose.inverse();
        let eye = to_screen.translation.vector;
        let (w, h) = (self.width, self.height);
        let mut sharp = vec![0.0f32; w * h];
        // The slow part, on every core: a simulated camera keeps up with a real one's rate.
        let cores = thread::available_parallelism().map_or(1, usize::from);
        let rows = h.div_ceil(cores);
        thread::scope(|scope| {
            for (n, part) in sharp.chunks_mut(rows * w).enumerate() {
                let (to_screen, eye) = (&to_screen, &eye);
                scope.spawn(move || {
                    for (i, out) in (n * rows * w..).zip(part) {
                        let light: f64 = self.rays[4 * i..4 * i + 4]
                            .iter()
                            .filter_map(|ray| self.seen(to_screen, eye, (*ray)?))
                            .sum();
                        *out = (light / 4.0) as f32 * self.shade[i];
                    }
                });
            }
        });
        // The lens's own blur: 1 2 1 each way.
        let at = |v: &[f32], x: usize, y: usize| v[y.min(h - 1) * w + x.min(w - 1)];
        let mut across = vec![0.0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                across[y * w + x] = 0.25 * at(&sharp, x.saturating_sub(1), y)
                    + 0.5 * at(&sharp, x, y)
                    + 0.25 * at(&sharp, x + 1, y);
            }
        }
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let v = 0.25 * at(&across, x, y.saturating_sub(1))
                    + 0.5 * at(&across, x, y)
                    + 0.25 * at(&across, x, y + 1);
                (f64::from(v) * white + 4.0 + noise * random.normal()).round() as u8
            })
            .collect()
    }

    /// The light along `ray` (camera axes) from `eye`; `None` past the screen.
    fn seen(
        &self,
        to_screen: &Isometry3<f64>,
        eye: &Vector3<f64>,
        ray: Vector2<f64>,
    ) -> Option<f64> {
        let d = to_screen.rotation * ray.push(1.0);
        if d.z <= 0.0 {
            return None;
        }
        // The point whose apparent place is on the ray: a few rounds, the screen being nearly flat.
        let mut p = (eye - d * (eye.z / d.z)).xy();
        for _ in 0..4 {
            let q = self.screen.point(p, eye);
            let hit = eye + d * ((q.z - eye.z) / d.z);
            p += hit.xy() - q.xy();
        }
        // An edge on the screen is one screen pixel wide.
        self.board.light(p, 1.0)
    }
}
