//! Synthetic wand sessions for the calibration's tests: the plan's default rig (four cameras
//! high in the corners of a 4 × 4 × 2.5 m room aimed at its centre, one on the floor looking
//! up), each with a perturbed lens, a T wand waved through the room and then laid on the
//! floor, blob noise, stray blobs and the board's blob IDs.

#![allow(dead_code)]

use espion_calib::{
    Camera, Distortion, Intrinsics, Mac, Wand,
    camera::{LENS, LENS_F_PX},
    geom::SplitMix,
    session::{CameraSetup, Session, Spot},
};
use nalgebra::{
    Isometry3, Matrix3, Point2, Point3, Rotation3, Translation3, UnitQuaternion, Vector3,
};

/// The nominal lens at 640 × 400 binned.
pub fn nominal() -> Intrinsics {
    Intrinsics {
        distortion: LENS,
        ..Intrinsics::pinhole(640, 400, LENS_F_PX / 2.0)
    }
}

/// World from camera for a camera at `eye` looking at `at` (image y as close to world down as
/// the view allows), turned by `roll` about its axis.
pub fn look_at(eye: Point3<f64>, at: Point3<f64>, roll: f64) -> Isometry3<f64> {
    let z = (at - eye).normalize();
    let reference = if z.cross(&Vector3::z()).norm() < 1e-6 {
        Vector3::y()
    } else {
        Vector3::z()
    };
    let x = z.cross(&reference).normalize();
    let y = z.cross(&x);
    let r = Matrix3::from_columns(&[x, y, z]);
    let rot = UnitQuaternion::from_rotation_matrix(&Rotation3::from_matrix_unchecked(r))
        * UnitQuaternion::from_axis_angle(&Vector3::z_axis(), roll);
    Isometry3::from_parts(Translation3::from(eye.coords), rot)
}

/// The true rig: the default five cameras with seeded lenses (f ± 3 %, principal point ± 8 px,
/// k1, k2, p1, p2 around the nominal lens).
pub fn rig(seed: u64) -> Vec<Camera> {
    let mut rng = SplitMix::new(seed);
    let mut u = move || 2.0 * rng.uniform() - 1.0;
    let centre = Point3::new(0.0, 0.0, 1.25);
    let eyes = [
        Point3::new(1.9, 1.9, 2.4),
        Point3::new(-1.9, 1.9, 2.4),
        Point3::new(-1.9, -1.9, 2.4),
        Point3::new(1.9, -1.9, 2.4),
        Point3::new(0.0, 0.0, 0.05),
    ];
    eyes.iter()
        .enumerate()
        .map(|(i, &eye)| {
            let at = if i == 4 {
                Point3::new(0.0, 0.0, 2.5)
            } else {
                centre
            };
            let f = LENS_F_PX / 2.0 * (1.0 + 0.03 * u());
            Camera {
                mac: Mac([0x02, 0xe5, 0x00, 0x00, 0x00, i as u8]),
                intrinsics: Intrinsics {
                    width: 640,
                    height: 400,
                    fx: f,
                    fy: f,
                    cx: 319.5 + 8.0 * u(),
                    cy: 199.5 + 8.0 * u(),
                    distortion: Distortion {
                        k1: LENS.k1 + 0.02 * u(),
                        k2: LENS.k2 + 0.03 * u(),
                        k3: LENS.k3,
                        k4: LENS.k4,
                        p1: 0.001 * u(),
                        p2: 0.001 * u(),
                    },
                },
                pose: look_at(eye, at, 0.05 * u()),
            }
        })
        .collect()
}

/// The pixel of world point `p` in `cam`: in front (at least 0.1 m) and inside the window.
pub fn image(cam: &Camera, p: &Point3<f64>) -> Option<Point2<f64>> {
    if cam.to_camera(p).z <= 0.1 {
        return None;
    }
    cam.project(p).filter(|q| cam.intrinsics.contains(*q))
}

/// The session's settings.
#[derive(Debug, Clone, Copy)]
pub struct SynthOptions {
    pub seed: u64,
    /// Seconds of waving through the room, then over the floor camera (as an operator does
    /// when its coverage lags), then of lying on the floor.
    pub wave_s: f64,
    pub over_floor_s: f64,
    /// Seconds at each of the eight edge and corner targets of each camera.
    pub corner_s: f64,
    pub floor_s: f64,
    /// Frames generated every `step` frames of 120 Hz.
    pub step: u64,
    /// Blob noise, pixels per axis.
    pub noise_px: f64,
    /// Chance of a stray blob in a camera's frame.
    pub stray: f64,
    /// Accelerometer misalignment, degrees (σ of the tilt).
    pub misalign_deg: f64,
}

impl Default for SynthOptions {
    fn default() -> Self {
        Self {
            seed: 7,
            wave_s: 120.0,
            over_floor_s: 40.0,
            corner_s: 2.0,
            floor_s: 2.0,
            step: 4,
            noise_px: 0.05,
            stray: 0.02,
            misalign_deg: 0.5,
        }
    }
}

/// A generated session.
pub struct Synth {
    pub truth: Vec<Camera>,
    /// Each camera's gravity in camera axes, pointing down, with its misalignment.
    pub gravity: Vec<Vector3<f64>>,
    /// Per frame `k`, each camera's blobs.
    pub frames: Vec<(u64, Vec<Vec<Spot>>)>,
    /// The wand laid on the floor, world from wand.
    pub floor: Isometry3<f64>,
    /// The wand's true pose per frame.
    pub wand_poses: Vec<Isometry3<f64>>,
}

/// The wand's pose at `t` seconds of waving: a smooth path through the room (x, y within
/// ±1.55 m × `reach`, z from `z0` − 1 m × `z_reach` to `z0` + 1 m × `z_reach`), turning
/// through every orientation.
pub fn wave(t: f64, phase: &[f64; 12], reach: f64, z0: f64, z_reach: f64) -> Isometry3<f64> {
    let tau = std::f64::consts::TAU;
    let s = |a: f64, f: f64, p: f64| a * (tau * f * t + p).sin();
    let x = reach * (s(0.95, 0.071, phase[0]) + s(0.6, 0.163, phase[1]));
    let y = reach * (s(0.95, 0.059, phase[2]) + s(0.6, 0.137, phase[3]));
    let z = z0 + z_reach * (s(0.6, 0.083, phase[4]) + s(0.4, 0.191, phase[5]));
    let roll = s(1.2, 0.047, phase[6]) + s(0.5, 0.21, phase[7]);
    let pitch = s(1.0, 0.061, phase[8]) + s(0.4, 0.17, phase[9]);
    let yaw = tau * 0.05 * t + s(1.5, 0.033, phase[10]) + s(0.5, 0.11, phase[11]);
    Isometry3::from_parts(
        Translation3::new(x, y, z),
        UnitQuaternion::from_euler_angles(roll, pitch, yaw),
    )
}

pub fn generate(truth: &[Camera], o: &SynthOptions) -> Synth {
    let mut rng = SplitMix::new(o.seed);
    let mut phase = [0.0; 12];
    for p in &mut phase {
        *p = rng.uniform() * std::f64::consts::TAU;
    }
    let gravity = truth
        .iter()
        .map(|c| {
            let down = c.pose.rotation.inverse() * -Vector3::z();
            let axis = Vector3::new(rng.normal(), rng.normal(), rng.normal()).normalize();
            let tilt = UnitQuaternion::from_scaled_axis(
                axis * (o.misalign_deg.to_radians() * rng.normal()),
            );
            tilt * down
        })
        .collect();
    let wand = Wand::ESPION;
    let floor = Isometry3::from_parts(
        Translation3::new(0.15, -0.1, wand.diameter / 2.0),
        UnitQuaternion::from_axis_angle(&Vector3::z_axis(), 0.5),
    );
    let wave_frames = (o.wave_s * 120.0) as u64;
    let over_frames = wave_frames + (o.over_floor_s * 120.0) as u64;
    // Then the image's edges and corners of each camera in turn, as the operator fills the
    // coverage display: one second at each, the wand turning and moving along the ray.
    let mut targets = Vec::new();
    for c in 0..truth.len() {
        for u in [0.04, 0.5, 0.96] {
            for v in [0.06, 0.5, 0.94] {
                if (u, v) != (0.5, 0.5) {
                    let turn = [rng.uniform(), rng.uniform(), rng.uniform()]
                        .map(|x| (x - 0.5) * std::f64::consts::TAU);
                    targets.push((c, Point2::new(u * 639.0, v * 399.0), turn));
                }
            }
        }
    }
    let target_frames = (o.corner_s * 120.0) as u64;
    let corner_frames = over_frames + target_frames * targets.len() as u64;
    let floor_frames = (o.floor_s * 120.0) as u64;
    let centroid = wand
        .markers
        .iter()
        .fold(Vector3::zeros(), |a, m| a + m.coords)
        / 4.0;
    let mut ids = vec![[0u32; 4]; truth.len()];
    let mut next_id = 1u32;
    let mut frames = Vec::new();
    let mut wand_poses = Vec::new();
    let mut k = 0;
    while k < corner_frames + floor_frames {
        let t = k as f64 / 120.0;
        let pose = if k < wave_frames {
            wave(t, &phase, 1.0, 1.2, 1.0)
        } else if k < over_frames {
            wave(t, &phase, 0.4, 0.9, 0.6)
        } else if k < corner_frames {
            let j = ((k - over_frames) / target_frames) as usize;
            let s = ((k - over_frames) % target_frames) as f64 / target_frames as f64;
            let w = (std::f64::consts::TAU * s).sin();
            let (c, px, turn) = targets[j];
            let (o, d) = truth[c].ray(px).expect("inside the lens's field");
            let depth = if c == 4 {
                2.0 + 0.25 * w
            } else {
                2.4 + 0.6 * w
            };
            let centre = o + d.into_inner() * depth;
            let rot = UnitQuaternion::from_euler_angles(
                turn[0] + 0.5 * w,
                0.5 * turn[1] + 0.3 * w,
                turn[2] + 0.8 * s,
            );
            Isometry3::from_parts(Translation3::from(centre.coords - rot * centroid), rot)
        } else {
            floor
        };
        let mut per_cam = Vec::with_capacity(truth.len());
        for (c, cam) in truth.iter().enumerate() {
            let mut spots = Vec::new();
            let px: Vec<Option<Point2<f64>>> = wand
                .markers
                .iter()
                .map(|m| {
                    image(cam, &(pose * m))
                        .filter(|q| q.x > 1.0 && q.y > 1.0 && q.x < 638.0 && q.y < 398.0)
                })
                .collect();
            // Markers closer than 3 px merge on the sensor: the camera loses them both.
            let mut seen = [false; 4];
            for i in 0..4 {
                seen[i] = px[i].is_some_and(|p| {
                    (0..4).all(|j| j == i || px[j].is_none_or(|q| (p - q).norm() > 3.0))
                });
            }
            for i in 0..4 {
                if !seen[i] {
                    ids[c][i] = 0;
                    continue;
                }
                if ids[c][i] == 0 {
                    ids[c][i] = next_id;
                    next_id += 1;
                }
                let p = px[i].expect("seen");
                spots.push(Spot {
                    centre: p + nalgebra::Vector2::new(rng.normal(), rng.normal()) * o.noise_px,
                    width: 0.8,
                    id: ids[c][i],
                });
            }
            if rng.uniform() < o.stray {
                spots.push(Spot {
                    centre: Point2::new(rng.uniform() * 639.0, rng.uniform() * 399.0),
                    width: 0.8,
                    id: next_id,
                });
                next_id += 1;
            }
            // The board reports blobs in no particular order.
            let n = spots.len();
            if n > 1 {
                spots.rotate_left(rng.below(n));
            }
            per_cam.push(spots);
        }
        frames.push((k, per_cam));
        wand_poses.push(pose);
        k += o.step;
    }
    Synth {
        truth: truth.to_vec(),
        gravity,
        frames,
        floor,
        wand_poses,
    }
}

/// A session over `synth` starting from intrinsics `start`, every frame fed.
pub fn session(synth: &Synth, start: Intrinsics, with_gravity: bool) -> Session {
    let cameras = synth
        .truth
        .iter()
        .zip(&synth.gravity)
        .map(|(c, g)| CameraSetup {
            mac: c.mac,
            nominal: start,
            gravity: with_gravity.then_some(*g),
        })
        .collect();
    let mut s = Session::new(cameras, Wand::ESPION, 16, 10);
    for (k, per_cam) in &synth.frames {
        for (c, spots) in per_cam.iter().enumerate() {
            let _ = s.add(c, *k, spots);
        }
    }
    s
}

/// How far a solved camera is from the truth.
#[derive(Debug, Clone, Copy, Default)]
pub struct CameraError {
    /// Relative focal errors.
    pub fx: f64,
    pub fy: f64,
    /// Principal point error, pixels.
    pub pp: f64,
    /// Largest error of the distortion alone over the whole window, pixels (the true pinhole
    /// applied to both distortions of the same undistorted point).
    pub distortion: f64,
    /// The error 99 % of the window stays within.
    pub distortion_99: f64,
    /// The same over the coverage cells the wand visited.
    pub distortion_visited: f64,
    /// Largest error of the whole intrinsic mapping over the window, pixels.
    pub mapping: f64,
    /// Position (m) and orientation (degrees) error after the rig's best rigid alignment.
    pub position: f64,
    pub orientation: f64,
}

/// The cells of a coverage grid the wand visited: counts row-major, columns, rows.
pub type Visited<'a> = (&'a [u32], usize, usize);

/// The intrinsic errors of `got` against `truth`, on an 8 px grid of the window (and its
/// last row and column).
pub fn intrinsic_error(got: &Intrinsics, truth: &Intrinsics, visited: Visited) -> CameraError {
    let mut e = CameraError {
        fx: (got.fx / truth.fx - 1.0).abs(),
        fy: (got.fy / truth.fy - 1.0).abs(),
        pp: ((got.cx - truth.cx).powi(2) + (got.cy - truth.cy).powi(2)).sqrt(),
        ..CameraError::default()
    };
    let (w, h) = (f64::from(truth.width), f64::from(truth.height));
    let (cells, cols, rows) = visited;
    let steps = |n: f64| {
        (0..)
            .map(|i| f64::from(i) * 8.0)
            .take_while(move |&v| v < n - 1.0)
            .chain([n - 1.0])
    };
    let mut all = Vec::new();
    for y in steps(h) {
        for x in steps(w) {
            let p = Point2::new(x, y);
            let Some(n) = truth.normalized(p) else {
                continue;
            };
            let dt = truth.distortion.apply(n);
            let dg = got.distortion.apply(n);
            let d = Point2::new(truth.fx * (dg.x - dt.x), truth.fy * (dg.y - dt.y))
                .coords
                .norm();
            all.push(d);
            let cell = ((y + 0.5) / h * rows as f64) as usize * cols
                + ((x + 0.5) / w * cols as f64) as usize;
            if cells[cell] > 0 {
                e.distortion_visited = e.distortion_visited.max(d);
            }
            e.mapping = e.mapping.max((got.pixel(n) - p).norm());
        }
    }
    all.sort_by(f64::total_cmp);
    e.distortion = all[all.len() - 1];
    e.distortion_99 = all[all.len() * 99 / 100];
    e
}

/// Every camera's error, the rig aligned on the truth by the rigid transform that best maps
/// the solved centres onto the true ones; also the rig's scale error (relative).
/// `visited(i)` gives camera `i`'s coverage.
pub fn rig_errors<'a>(
    got: &[Camera],
    truth: &[Camera],
    visited: impl Fn(usize) -> Visited<'a>,
) -> (Vec<CameraError>, f64) {
    let gc: Vec<Point3<f64>> = got.iter().map(Camera::centre).collect();
    let tc: Vec<Point3<f64>> = truth.iter().map(Camera::centre).collect();
    let align = espion_calib::geom::fit_rigid(&gc, &tc).expect("five cameras");
    let (_, scale) = espion_calib::geom::fit_similarity(&gc, &tc).expect("five cameras");
    let errors = got
        .iter()
        .zip(truth)
        .enumerate()
        .map(|(i, (g, t))| {
            let mut e = intrinsic_error(&g.intrinsics, &t.intrinsics, visited(i));
            let pose = align * g.pose;
            e.position = (pose.translation.vector - t.pose.translation.vector).norm();
            e.orientation = pose.rotation.angle_to(&t.pose.rotation).to_degrees();
            e
        })
        .collect();
    (errors, (scale - 1.0).abs())
}
