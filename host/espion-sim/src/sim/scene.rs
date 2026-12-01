//! The scene as functions of true time (s): free markers on smooth random paths, the T wand's
//! scripted calibration session, and occluders (people) walking the room. The parts compose:
//! any of them may be present with the others.

use espion_calib::{Camera, Wand};
use nalgebra::{Isometry3, Point2, Point3, Translation3, UnitQuaternion, Vector2, Vector3};
use serde::{Deserialize, Serialize};

use super::{
    config::{SceneConfig, WandConfig},
    noise::{self, key, tag},
};

/// Which marker a position or a spot belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MarkerId {
    /// Free marker `i` ([`super::config::MarkersConfig`]).
    Free(u16),
    /// The wand's marker of this label ([`Wand::LONG`], [`Wand::ORIGIN`], [`Wand::SHORT`],
    /// [`Wand::SIDE`]).
    Wand(u8),
}

/// Where the wand's session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WandPhase {
    /// Waved through the room.
    Wave,
    /// Being laid down on the floor.
    Place,
    /// Lying still on the floor.
    Floor,
}

/// A person: a vertical cylinder standing on the floor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Occluder {
    /// Its axis, m.
    pub centre: Point2<f64>,
    pub radius: f64,
    pub height: f64,
}

/// Sinusoids per axis of a [`Path`].
const WAVES: usize = 4;

/// One sinusoid: amplitude (m), angular frequency (rad/s), phase (rad).
#[derive(Debug, Clone, Copy)]
struct Wave {
    amp: f64,
    omega: f64,
    phase: f64,
}

/// A smooth random path inside a box: per axis the box's centre plus a few sinusoids of
/// seeded frequencies (band-limited noise). Their amplitudes add up to the box's half-size,
/// so the path never leaves it, and their frequencies are scaled down where needed so the
/// speed never exceeds the limit.
#[derive(Debug, Clone)]
pub struct Path {
    centre: Vector3<f64>,
    waves: [[Wave; WAVES]; 3],
}

impl Path {
    /// The path of seed hash `h` in the box `low..high` at most `max_speed` m/s fast.
    pub fn new(h: u64, low: [f64; 3], high: [f64; 3], max_speed: f64) -> Self {
        let axis_speed = max_speed / 3f64.sqrt();
        let waves = std::array::from_fn(|a| {
            let half = (high[a] - low[a]) / 2.0;
            let r = |i: usize, j: u64| noise::unit(key(h, &[a as u64, i as u64, j]));
            let weights: [f64; WAVES] = std::array::from_fn(|i| 0.3 + 0.7 * r(i, 0));
            let total: f64 = weights.iter().sum();
            let mut w: [Wave; WAVES] = std::array::from_fn(|i| Wave {
                amp: half * weights[i] / total,
                // 0.03 to 0.45 Hz.
                omega: std::f64::consts::TAU * (0.03 + 0.42 * r(i, 1)),
                phase: std::f64::consts::TAU * r(i, 2),
            });
            let speed: f64 = w.iter().map(|w| w.amp * w.omega).sum();
            if speed > axis_speed {
                let s = axis_speed / speed;
                w.iter_mut().for_each(|w| w.omega *= s);
            }
            w
        });
        Self {
            centre: Vector3::from_fn(|a, _| (low[a] + high[a]) / 2.0),
            waves,
        }
    }

    /// The position at `t`.
    pub fn at(&self, t: f64) -> Point3<f64> {
        Point3::from(Vector3::from_fn(|a, _| {
            self.centre[a]
                + self.waves[a]
                    .iter()
                    .map(|w| w.amp * (w.omega * t + w.phase).sin())
                    .sum::<f64>()
        }))
    }

    /// The velocity at `t`, m/s.
    pub fn velocity(&self, t: f64) -> Vector3<f64> {
        Vector3::from_fn(|a, _| {
            self.waves[a]
                .iter()
                .map(|w| w.amp * w.omega * (w.omega * t + w.phase).cos())
                .sum::<f64>()
        })
    }
}

/// The wand's session ([`WandConfig`]).
#[derive(Debug, Clone)]
struct WandSession {
    cfg: WandConfig,
    /// The waving tour, in time order, the first at 0 and the last at `wave_s`.
    tour: Vec<Waypoint>,
    floor: Isometry3<f64>,
}

/// A pose the waving goes through: the wand's origin and orientation at `t` (s into the
/// waving).
#[derive(Debug, Clone, Copy)]
struct Waypoint {
    t: f64,
    origin: Vector3<f64>,
    rotation: UnitQuaternion<f64>,
}

/// Periods of the wand's yaw, pitch and roll while waved, s: incommensurate, so over tens of
/// seconds it takes every orientation.
const TURN_PERIODS: [f64; 3] = [9.0, 6.1, 5.3];
/// The tour's pace while it is planned, m/s; the tour is then stretched or squeezed to the
/// waving's length (the default 40 s squeezes one round by about 1.7: 2.3 m/s on average).
const TOUR_SPEED: f64 = 1.5;
/// Shortest leg of the tour, s.
const TOUR_MIN_LEG: f64 = 0.15;
/// The tour's fastest turn while it is planned, °/s.
const TOUR_TURN_RATE: f64 = 120.0;
/// How far the orientation's clock moves per waypoint (and per retry), s of [`turn`].
const TURN_STEP: f64 = 0.12;
/// The image targets of a camera ([`scan`]): from its window's edges this far inside, px at
/// full resolution (half a coverage cell; the calibration ignores wands within 2 binned px of
/// the edge) ...
const TARGET_INSET: f64 = 40.0;
/// ... about this far apart, across and down.
const TARGET_STEP: f64 = 180.0;
/// The wand's markers stay this far inside a window, and this far apart in it, px at full
/// resolution (a merged pair is no wand) ...
const VIEW_MARGIN: f64 = 30.0;
const VIEW_APART: f64 = 20.0;
/// ... with the bar at least this long (px at full resolution), the side marker's line at
/// least 35° off the bar (its sine) and this long against the bar: a wand seen well enough
/// to be told from its blobs.
const VIEW_BAR: f64 = 60.0;
const VIEW_SIDE_SIN: f64 = 0.57;
const VIEW_SIDE_RATIO: [f64; 2] = [0.25, 3.0];
/// The wand's markers keep inside the room: within this of the walls' planes (m) ...
const ROOM_XY: f64 = 1.9;
/// ... between these heights ...
const ROOM_Z: [f64; 2] = [0.1, 2.45];
/// ... and this far from any camera.
const CAMERA_CLEARANCE: f64 = 0.35;

/// The wand's orientation while waved, `t` s into the waving: yaw turning, pitch and roll
/// swinging (±75°, ±92°).
fn turn(t: f64, phase: &[f64; 3]) -> UnitQuaternion<f64> {
    let w = |i: usize| std::f64::consts::TAU * t / TURN_PERIODS[i] + phase[i];
    UnitQuaternion::from_axis_angle(&Vector3::z_axis(), w(0))
        * UnitQuaternion::from_axis_angle(&Vector3::y_axis(), 1.3 * w(1).sin())
        * UnitQuaternion::from_axis_angle(&Vector3::x_axis(), 1.6 * w(2).sin())
}

/// The targets over a window of `w` × `h` px: rows from [`TARGET_INSET`] inside its top
/// edge to as far inside its bottom edge, about [`TARGET_STEP`] apart, each crossed from
/// edge to edge (the same inset) with a target about every [`TARGET_STEP`], the rows in turn
/// in opposite directions (a serpentine): the window's corners and its four edges included.
/// `flip`: the scan starts at the bottom right instead of the top left.
fn scan(w: f64, h: f64, flip: bool) -> Vec<Point2<f64>> {
    let (x0, y0) = (TARGET_INSET - 0.5, TARGET_INSET - 0.5);
    let (x1, y1) = (w - 0.5 - TARGET_INSET, h - 0.5 - TARGET_INSET);
    let rows = ((y1 - y0) / TARGET_STEP).ceil().max(1.0) as usize;
    let cols = ((x1 - x0) / TARGET_STEP).ceil().max(1.0) as usize;
    let mut out = Vec::with_capacity((rows + 1) * (cols + 1));
    for r in 0..=rows {
        let y = y0 + (y1 - y0) * r as f64 / rows as f64;
        out.extend((0..=cols).map(|j| {
            let j = if r % 2 == 0 { j } else { cols - j };
            Point2::new(x0 + (x1 - x0) * j as f64 / cols as f64, y)
        }));
    }
    if flip {
        out.reverse();
    }
    out
}

/// Whether the wand at `pose` is waved in the room and whole in camera `c`'s view (its four
/// markers in the window and apart) and in at least one other camera's.
fn placeable(pose: &Isometry3<f64>, cams: &[Camera], c: usize) -> bool {
    let wand = Wand::ESPION;
    let markers = wand.markers.map(|m| pose * m);
    let in_room = markers.iter().all(|p| {
        p.x.abs() <= ROOM_XY
            && p.y.abs() <= ROOM_XY
            && (ROOM_Z[0]..=ROOM_Z[1]).contains(&p.z)
            && cams
                .iter()
                .all(|cam| (p - cam.centre()).norm() >= CAMERA_CLEARANCE)
    });
    let whole = |cam: &Camera| {
        let max_r2 = cam.intrinsics.distortion.max_r2();
        let mut px = [Point2::origin(); 4];
        for (o, p) in px.iter_mut().zip(&markers) {
            let q = cam.to_camera(p);
            if q.z <= 0.1 || (q.x * q.x + q.y * q.y) / (q.z * q.z) >= max_r2 {
                return false;
            }
            *o = cam.intrinsics.pixel(Vector2::new(q.x / q.z, q.y / q.z));
            let k = &cam.intrinsics;
            let (w, h) = (f64::from(k.width), f64::from(k.height));
            if o.x < VIEW_MARGIN
                || o.y < VIEW_MARGIN
                || o.x > w - 1.0 - VIEW_MARGIN
                || o.y > h - 1.0 - VIEW_MARGIN
            {
                return false;
            }
        }
        // Apart, and readable as a T: the bar long enough, the side marker well off it.
        let apart = (0..4).all(|i| (i + 1..4).all(|j| (px[i] - px[j]).norm() >= VIEW_APART));
        let bar = px[Wand::SHORT] - px[Wand::LONG];
        let side = px[Wand::SIDE] - px[Wand::ORIGIN];
        let (lb, ls) = (bar.norm(), side.norm());
        apart
            && lb >= VIEW_BAR
            && (bar.perp(&side) / (lb * ls)).abs() >= VIEW_SIDE_SIN
            && (VIEW_SIDE_RATIO[0]..=VIEW_SIDE_RATIO[1]).contains(&(ls / lb))
    };
    in_room && whole(&cams[c]) && cams.iter().enumerate().any(|(o, cam)| o != c && whole(cam))
}

/// The waving tour: for each camera in turn, the wand is carried over its whole image (one of
/// its markers on each target of [`scan`], rows of targets from edge to edge, corners
/// included; the other markers in view too and the wand readable), at the depth nearest the
/// last that keeps it in the room and in view of another camera, turning all the while
/// ([`turn`]: the orientation moves on until one fits); round after round, the cameras'
/// order and the scans' directions changing, until `wave_s` is filled at about
/// [`TOUR_SPEED`] and [`TOUR_TURN_RATE`]. `cams`: the cameras at full resolution (1280 ×
/// 800) as the live coverage shows them to the person waving: their true calibration.
fn plan_tour(wave_s: f64, cams: &[Camera], seed: u64) -> Vec<Waypoint> {
    let phase: [f64; 3] = std::array::from_fn(|i| {
        std::f64::consts::TAU * noise::unit(key(seed, &[tag::WAND_PATH, i as u64]))
    });
    let wand = Wand::ESPION;
    let depths: Vec<f64> = (0..21).map(|i| 1.0 + 0.15 * f64::from(i)).collect();
    let mut tour: Vec<Waypoint> = Vec::new();
    // `tau`: the orientation's clock ([`turn`]): it only moves on, a step per waypoint (more
    // when the next orientation would not do), so the wand turns smoothly.
    let (mut t, mut tau) = (0.0, 0.0);
    let mut order = Vec::with_capacity(depths.len());
    for round in 0u64.. {
        let n = cams.len();
        let first = (noise::unit(key(seed, &[tag::WAND_PATH, 100, round])) * n as f64) as usize;
        for ci in 0..n {
            let c = (first + ci) % n;
            let k = &cams[c].intrinsics;
            let flip = noise::unit(key(seed, &[tag::WAND_PATH, 101, round, c as u64])) < 0.5;
            let targets = scan(f64::from(k.width), f64::from(k.height), flip);
            // Each scan aims at its own depth (then keeps near the last), so the rounds see
            // the wand near and far in every part of the image.
            let mut depth =
                noise::uniform(key(seed, &[tag::WAND_PATH, 103, round, c as u64]), 1.2, 3.4);
            for (ti, target) in targets.iter().enumerate() {
                let Some(n) = k.normalized(*target) else {
                    continue;
                };
                order.clear();
                order.extend(depths.iter().copied());
                order.sort_by(|a: &f64, b| (a - depth).abs().total_cmp(&(b - depth).abs()));
                let h = key(seed, &[tag::WAND_PATH, 102, round, c as u64, ti as u64]);
                let found = (0..30).find_map(|attempt| {
                    let at = tau + TURN_STEP * f64::from(attempt + 1);
                    let rotation = turn(at, &phase);
                    order.iter().find_map(|&z| {
                        let on = cams[c].pose * Point3::new(n.x * z, n.y * z, z);
                        (0..4).find_map(|j| {
                            let m = (h as usize + j) % 4;
                            let origin = on.coords - rotation * wand.markers[m].coords;
                            let pose = Isometry3::from_parts(Translation3::from(origin), rotation);
                            placeable(&pose, cams, c).then_some((origin, rotation, z, at))
                        })
                    })
                });
                let Some((origin, rotation, z, at)) = found else {
                    continue;
                };
                if let Some(last) = tour.last() {
                    let turned = last.rotation.angle_to(&rotation).to_degrees();
                    t += ((origin - last.origin).norm() / TOUR_SPEED)
                        .max(turned / TOUR_TURN_RATE)
                        .max(TOUR_MIN_LEG);
                }
                (depth, tau) = (z, at);
                tour.push(Waypoint {
                    t,
                    origin,
                    rotation,
                });
                if round > 0 && t >= wave_s {
                    break;
                }
            }
            if round > 0 && t >= wave_s {
                break;
            }
        }
        if t >= wave_s || tour.len() < 2 {
            break;
        }
    }
    if tour.len() < 2 {
        // Nowhere to wave it (a rig with no overlap): held at the room's middle.
        let w = Waypoint {
            t: 0.0,
            origin: Vector3::new(0.0, 0.0, 1.25),
            rotation: UnitQuaternion::identity(),
        };
        return vec![w, Waypoint { t: wave_s, ..w }];
    }
    let scale = wave_s / t;
    for w in &mut tour {
        w.t *= scale;
    }
    tour
}

impl WandSession {
    fn new(cfg: WandConfig, cams: &[Camera], seed: u64) -> Self {
        let wand = Wand::ESPION;
        let floor = Isometry3::from_parts(
            Translation3::new(cfg.floor.x, cfg.floor.y, wand.diameter / 2.0),
            UnitQuaternion::from_axis_angle(&Vector3::z_axis(), cfg.floor.yaw_deg.to_radians()),
        );
        Self {
            cfg,
            tour: plan_tour(cfg.wave_s, cams, seed),
            floor,
        }
    }

    /// The waving's pose `s` seconds into it: through the tour's waypoints on a cubic Hermite
    /// curve (velocities from the neighbours), turning from one orientation to the next.
    fn waving(&self, s: f64) -> Isometry3<f64> {
        let w = &self.tour;
        let i = w.partition_point(|p| p.t <= s).clamp(1, w.len() - 1) - 1;
        let (a, b) = (&w[i], &w[i + 1]);
        let dt = (b.t - a.t).max(1e-9);
        let u = ((s - a.t) / dt).clamp(0.0, 1.0);
        let slope = |j: usize| {
            let (p, n) = (&w[j.saturating_sub(1)], &w[(j + 1).min(w.len() - 1)]);
            (n.origin - p.origin) / (n.t - p.t).max(1e-9)
        };
        let (ma, mb) = (slope(i) * dt, slope(i + 1) * dt);
        let (u2, u3) = (u * u, u * u * u);
        let origin = a.origin * (2.0 * u3 - 3.0 * u2 + 1.0)
            + ma * (u3 - 2.0 * u2 + u)
            + b.origin * (-2.0 * u3 + 3.0 * u2)
            + mb * (u3 - u2);
        Isometry3::from_parts(Translation3::from(origin), a.rotation.slerp(&b.rotation, u))
    }

    /// The wand's phase and pose (world from wand) at `t`; `None` before the session.
    fn pose(&self, t: f64) -> Option<(WandPhase, Isometry3<f64>)> {
        let c = &self.cfg;
        let s = t - c.start_s;
        if s < 0.0 {
            return None;
        }
        if s < c.wave_s {
            return Some((WandPhase::Wave, self.waving(s)));
        }
        let s = s - c.wave_s;
        if s < c.place_s {
            let from = self.waving(c.wave_s);
            let u = s / c.place_s;
            let u = u * u * (3.0 - 2.0 * u);
            let translation = from
                .translation
                .vector
                .lerp(&self.floor.translation.vector, u);
            let rotation = from.rotation.slerp(&self.floor.rotation, u);
            return Some((
                WandPhase::Place,
                Isometry3::from_parts(Translation3::from(translation), rotation),
            ));
        }
        Some((WandPhase::Floor, self.floor))
    }

    /// The wand's phase at `t` and the seconds left in it (infinite on the floor); `None`
    /// before the session.
    fn phase(&self, t: f64) -> Option<(WandPhase, f64)> {
        let c = &self.cfg;
        let s = t - c.start_s;
        if s < 0.0 {
            None
        } else if s < c.wave_s {
            Some((WandPhase::Wave, c.wave_s - s))
        } else if s < c.wave_s + c.place_s {
            Some((WandPhase::Place, c.wave_s + c.place_s - s))
        } else {
            Some((WandPhase::Floor, f64::INFINITY))
        }
    }
}

/// The scene.
#[derive(Debug, Clone)]
pub struct Scene {
    markers: Vec<Path>,
    marker_radius: f64,
    wand: Option<WandSession>,
    occluders: Vec<Path>,
    occluder_radius: f64,
    occluder_height: f64,
}

impl Scene {
    /// The scene of `cfg`, its random paths drawn from `seed`; the wand is waved over the
    /// images of `cams` (at full resolution, 1280 × 800).
    pub fn new(cfg: &SceneConfig, cams: &[Camera], seed: u64) -> Self {
        let m = &cfg.markers;
        let o = &cfg.occluders;
        let r = 1.8 - o.radius_m;
        Self {
            markers: (0..m.count)
                .map(|i| {
                    Path::new(
                        key(seed, &[tag::MARKER_PATH, i as u64]),
                        m.low,
                        m.high,
                        m.max_speed_mps,
                    )
                })
                .collect(),
            marker_radius: m.diameter_m / 2.0,
            wand: cfg.wand.map(|w| WandSession::new(w, cams, seed)),
            occluders: (0..o.count)
                .map(|i| {
                    Path::new(
                        key(seed, &[tag::OCCLUDER_PATH, i as u64]),
                        [-r, -r, 0.0],
                        [r, r, 0.0],
                        o.max_speed_mps,
                    )
                })
                .collect(),
            occluder_radius: o.radius_m,
            occluder_height: o.height_m,
        }
    }

    /// The markers there are at `t`, with their centres, into `out` (cleared): the free
    /// markers in order, then the wand's in label order.
    pub fn markers(&self, t: f64, out: &mut Vec<(MarkerId, Point3<f64>)>) {
        out.clear();
        out.extend(
            self.markers
                .iter()
                .enumerate()
                .map(|(i, p)| (MarkerId::Free(i as u16), p.at(t))),
        );
        if let Some((_, pose)) = self.wand_pose(t) {
            let wand = Wand::ESPION;
            out.extend(
                wand.markers
                    .iter()
                    .enumerate()
                    .map(|(l, m)| (MarkerId::Wand(l as u8), pose * m)),
            );
        }
    }

    /// The wand's phase and pose (world from wand frame) at `t`; `None` without a wand or
    /// before its session.
    pub fn wand_pose(&self, t: f64) -> Option<(WandPhase, Isometry3<f64>)> {
        self.wand.as_ref().and_then(|w| w.pose(t))
    }

    /// Where the wand lies on the floor (world from wand frame); `None` without a wand.
    pub fn wand_floor(&self) -> Option<Isometry3<f64>> {
        self.wand.as_ref().map(|w| w.floor)
    }

    /// The wand's phase at `t` and the seconds left in it (infinite once it lies on the
    /// floor); `None` without a wand or before its session.
    pub fn wand_phase(&self, t: f64) -> Option<(WandPhase, f64)> {
        self.wand.as_ref().and_then(|w| w.phase(t))
    }

    /// The wand's session starts over at `t`: picked up, waved over the same tour, laid
    /// down at the same place on the floor, left there. `false` without a wand.
    pub fn restart_wand(&mut self, t: f64) -> bool {
        let Some(w) = &mut self.wand else {
            return false;
        };
        w.cfg.start_s = t;
        true
    }

    /// The radius of marker `id`'s sphere, m.
    pub fn radius(&self, id: MarkerId) -> f64 {
        match id {
            MarkerId::Free(_) => self.marker_radius,
            MarkerId::Wand(_) => Wand::ESPION.diameter / 2.0,
        }
    }

    /// The occluders at `t`, into `out` (cleared).
    pub fn occluders(&self, t: f64, out: &mut Vec<Occluder>) {
        out.clear();
        out.extend(self.occluders.iter().map(|p| {
            let c = p.at(t);
            Occluder {
                centre: Point2::new(c.x, c.y),
                radius: self.occluder_radius,
                height: self.occluder_height,
            }
        }));
    }

    /// The velocity of free marker `i` at `t`, m/s.
    pub fn marker_velocity(&self, i: usize, t: f64) -> Option<Vector3<f64>> {
        self.markers.get(i).map(|p| p.velocity(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::config::{MarkersConfig, OccludersConfig};

    #[test]
    fn free_paths_stay_in_their_box_below_the_speed_limit() {
        let m = MarkersConfig::default();
        let paths: Vec<Path> = (0..20)
            .map(|i| Path::new(key(3, &[i]), m.low, m.high, m.max_speed_mps))
            .collect();
        let mut fastest: f64 = 0.0;
        for p in &paths {
            for i in 0..6000 {
                let t = f64::from(i) * 0.01;
                let x = p.at(t);
                for a in 0..3 {
                    assert!(x[a] >= m.low[a] - 1e-9 && x[a] <= m.high[a] + 1e-9);
                }
                fastest = fastest.max(p.velocity(t).norm());
            }
        }
        assert!(fastest <= m.max_speed_mps + 1e-9, "{fastest}");
        assert!(fastest > 1.0, "paths are too slow: {fastest}");
        // The velocity is the path's derivative.
        let (p, t, h) = (&paths[0], 3.3, 1e-6);
        let fd = (p.at(t + h) - p.at(t - h)) / (2.0 * h);
        assert!((fd - p.velocity(t)).norm() < 1e-6);
    }

    #[test]
    fn the_wand_waves_lies_down_and_keeps_still() {
        let cfg = SceneConfig {
            markers: MarkersConfig {
                count: 0,
                ..MarkersConfig::default()
            },
            wand: Some(WandConfig {
                start_s: 1.0,
                ..WandConfig::default()
            }),
            occluders: OccludersConfig::default(),
        };
        let rig = crate::sim::rig::SimRig::new(&crate::sim::config::RigConfig::default(), 5);
        let cams: Vec<Camera> = rig
            .cameras
            .iter()
            .map(|c| Camera {
                intrinsics: c.full,
                ..c.camera
            })
            .collect();
        let s = Scene::new(&cfg, &cams, 5);
        let mut m = Vec::new();
        s.markers(0.5, &mut m);
        assert!(m.is_empty());
        assert_eq!(s.wand_pose(10.0).unwrap().0, WandPhase::Wave);
        assert_eq!(s.wand_pose(42.0).unwrap().0, WandPhase::Place);
        // Continuous into and out of the placing.
        let a = s.wand_pose(41.0 - 1e-6).unwrap().1;
        let b = s.wand_pose(41.0 + 1e-6).unwrap().1;
        assert!((a.translation.vector - b.translation.vector).norm() < 1e-4);
        s.markers(44.0, &mut m);
        let still = m.clone();
        s.markers(47.5, &mut m);
        assert_eq!(still, m);
        // On the floor: every centre one radius up, the ORIGIN marker above the floor pose.
        for (_, p) in &m {
            assert!((p.z - 0.007).abs() < 1e-12);
        }
        assert!((m[Wand::ORIGIN].1.x - 0.6).abs() < 1e-12);
        // Its lengths hold while it is waved.
        s.markers(20.0, &mut m);
        let d = (m[Wand::LONG].1 - m[Wand::SHORT].1).norm();
        assert!((d - 0.4).abs() < 1e-12);
    }

    #[test]
    fn the_wand_restarts_its_session_from_the_floor() {
        let cfg = SceneConfig {
            markers: MarkersConfig {
                count: 0,
                ..MarkersConfig::default()
            },
            wand: Some(WandConfig::default()),
            occluders: OccludersConfig::default(),
        };
        let rig = crate::sim::rig::SimRig::new(&crate::sim::config::RigConfig::default(), 5);
        let cams: Vec<Camera> = rig
            .cameras
            .iter()
            .map(|c| Camera {
                intrinsics: c.full,
                ..c.camera
            })
            .collect();
        let mut s = Scene::new(&cfg, &cams, 5);
        let (phase, left) = s.wand_phase(10.0).unwrap();
        assert_eq!(phase, WandPhase::Wave);
        assert!((left - 30.0).abs() < 1e-9);
        assert_eq!(s.wand_phase(41.5).unwrap().0, WandPhase::Place);
        assert_eq!(
            s.wand_phase(60.0).unwrap(),
            (WandPhase::Floor, f64::INFINITY)
        );
        let floor = s.wand_floor();
        assert!(s.restart_wand(60.0));
        let (phase, left) = s.wand_phase(70.0).unwrap();
        assert_eq!(phase, WandPhase::Wave);
        assert!((left - 30.0).abs() < 1e-9);
        // The same tour from its start, and the same place on the floor at the end.
        assert_eq!(
            s.wand_pose(70.0),
            Scene::new(&cfg, &cams, 5).wand_pose(10.0)
        );
        assert_eq!(
            s.wand_pose(110.0).unwrap(),
            (WandPhase::Floor, floor.unwrap())
        );
        assert_eq!(s.wand_floor(), floor);
    }
}
