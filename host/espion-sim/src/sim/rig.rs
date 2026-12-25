//! The simulated rig: each camera's true calibration (the nominal lens plus a seeded
//! perturbation, its placement plus a seeded mounting error), its board's MAC and PTP clock
//! identity, its accelerometer (misaligned against the camera's axes, noisy) and the bumps
//! that move it during the run.

use espion_calib::{Camera, Distortion, Intrinsics, Mac, Rig};
use nalgebra::{Isometry3, Matrix3, Rotation3, Translation3, UnitQuaternion, Vector3};

use super::{
    config::{Placement, RigConfig},
    noise::{self, key, tag},
};

/// One camera and its board's identity.
#[derive(Debug, Clone, PartialEq)]
pub struct SimCamera {
    /// The true calibration in the streamed window, with the camera's present pose.
    pub camera: Camera,
    /// The true intrinsics at full resolution (1280 × 800).
    pub full: Intrinsics,
    /// The board's PTP `clockIdentity`: the EUI-64 of its MAC (`ff:fe` in the middle).
    pub clock_identity: [u8; 8],
    /// The accelerometer's axes from the camera's (its mounting error).
    pub accel: UnitQuaternion<f64>,
    /// Bumps since the board's boot.
    pub bumps: u32,
}

/// The rig.
#[derive(Debug, Clone, PartialEq)]
pub struct SimRig {
    pub cameras: Vec<SimCamera>,
    accel_noise_ug: f64,
    seed: u64,
}

/// The rotation (world from camera) of a camera at `p` looking at `target`, its rows level.
pub fn look_at(p: &Placement) -> UnitQuaternion<f64> {
    let z = (Vector3::from(p.target) - Vector3::from(p.position)).normalize();
    let side = z.cross(&Vector3::z());
    let x = if side.norm() < 1e-9 {
        Vector3::x()
    } else {
        side.normalize()
    };
    let y = z.cross(&x);
    UnitQuaternion::from_rotation_matrix(&Rotation3::from_matrix_unchecked(Matrix3::from_columns(
        &[x, y, z],
    )))
}

/// A small rotation of seeded hash `h`: each axis angle uniform within ±`deg` (or normal with
/// σ `deg` when `normal`).
fn small_rotation(h: u64, deg: f64, normal: bool) -> UnitQuaternion<f64> {
    let a = Vector3::from_fn(|i, _| {
        let hi = key(h, &[i as u64]);
        deg.to_radians()
            * if normal {
                noise::gauss(hi)
            } else {
                noise::uniform(hi, -1.0, 1.0)
            }
    });
    UnitQuaternion::from_scaled_axis(a)
}

impl SimRig {
    /// The rig of `cfg`, its perturbations drawn from `seed`.
    pub fn new(cfg: &RigConfig, seed: u64) -> Self {
        let mac_base = key(seed, &[tag::MAC]);
        let cameras = cfg
            .cameras
            .iter()
            .enumerate()
            .map(|(i, place)| {
                let r = |j: u64| noise::uniform(key(seed, &[tag::LENS, i as u64, j]), -1.0, 1.0);
                let (lens, s) = (cfg.lens, cfg.spread);
                let f = lens.f_px * (1.0 + s.focal_pct / 100.0 * r(0));
                let full = Intrinsics {
                    cx: 639.5 + s.principal_px * r(1),
                    cy: 399.5 + s.principal_px * r(2),
                    distortion: Distortion {
                        k1: lens.k1 + s.k1 * r(3),
                        k2: lens.k2 + s.k2 * r(4),
                        k3: lens.k3 + s.k3 * r(5),
                        k4: lens.k4 + s.k4 * r(8),
                        p1: s.tangential * r(6),
                        p2: s.tangential * r(7),
                    },
                    ..Intrinsics::pinhole(1280, 800, f)
                };
                let intrinsics = match cfg.resolution {
                    super::config::Resolution::Full => full,
                    super::config::Resolution::Binned => full.binned(),
                };
                let ph = key(seed, &[tag::POSE, i as u64]);
                let position = Vector3::from(place.position)
                    + Vector3::from_fn(|a, _| {
                        s.position_m * noise::uniform(key(ph, &[a as u64]), -1.0, 1.0)
                    });
                let rotation =
                    look_at(place) * small_rotation(key(ph, &[9]), s.rotation_deg, false);
                let b = mac_base.to_le_bytes();
                let mac = [0x02, 0x45, b[0], b[1], b[2], i as u8];
                SimCamera {
                    camera: Camera {
                        mac: Mac(mac),
                        intrinsics,
                        pose: Isometry3::from_parts(Translation3::from(position), rotation),
                    },
                    full,
                    clock_identity: [mac[0], mac[1], mac[2], 0xff, 0xfe, mac[3], mac[4], mac[5]],
                    accel: small_rotation(
                        key(seed, &[tag::ACCEL, i as u64]),
                        cfg.accel.misalignment_deg,
                        true,
                    ),
                    bumps: 0,
                }
            })
            .collect();
        Self {
            cameras,
            accel_noise_ug: cfg.accel.noise_ug,
            seed,
        }
    }

    /// The true calibration as it is now (the streamed window, the present poses).
    pub fn rig(&self) -> Rig {
        Rig {
            cameras: self.cameras.iter().map(|c| c.camera).collect(),
        }
    }

    /// What is known before any calibration, as a calibration file: each board's MAC with
    /// the nominal lens of `cfg` (focal length, k1 to k4, the principal point at the window's
    /// centre) and the pose its placement asks for (no mounting error), in the streamed
    /// window.
    pub fn nominal(&self, cfg: &RigConfig) -> Rig {
        let lens = cfg.lens;
        let full = Intrinsics {
            distortion: Distortion {
                k1: lens.k1,
                k2: lens.k2,
                k3: lens.k3,
                k4: lens.k4,
                ..Distortion::default()
            },
            ..Intrinsics::pinhole(1280, 800, lens.f_px)
        };
        let intrinsics = match cfg.resolution {
            super::config::Resolution::Full => full,
            super::config::Resolution::Binned => full.binned(),
        };
        Rig {
            cameras: self
                .cameras
                .iter()
                .zip(&cfg.cameras)
                .map(|(c, p)| Camera {
                    mac: c.camera.mac,
                    intrinsics,
                    pose: Isometry3::from_parts(
                        Translation3::from(Vector3::from(p.position)),
                        look_at(p),
                    ),
                })
                .collect(),
        }
    }

    /// The gravity camera `i`'s board reports in sample `n` (any index, e.g. its poll's), µg
    /// in the camera's axes as the board believes them: the true gravity in its misaligned
    /// accelerometer's axes, plus noise.
    pub fn gravity_ug(&self, i: usize, n: u64) -> [i32; 3] {
        let c = &self.cameras[i];
        let down = c.camera.pose.rotation.inverse() * Vector3::new(0.0, 0.0, -1.0);
        let g = c.accel.inverse() * down * 1e6;
        std::array::from_fn(|a| {
            let e = self.accel_noise_ug
                * noise::gauss(key(self.seed, &[tag::ACCEL_NOISE, i as u64, n, a as u64]));
            (g[a] + e).round() as i32
        })
    }

    /// Knocks camera `i`: its pose turns by `rotation_deg` about an axis and moves by
    /// `translation_mm` in a direction, both from seed hash `h`, and its bump counter moves.
    pub fn bump(&mut self, i: usize, rotation_deg: f64, translation_mm: f64, h: u64) {
        let dir = |j: u64| {
            let v = Vector3::from_fn(|a, _| noise::gauss(key(h, &[j, a as u64])));
            v.try_normalize(1e-12).unwrap_or_else(Vector3::x)
        };
        let c = &mut self.cameras[i];
        let turn = UnitQuaternion::from_scaled_axis(dir(0) * rotation_deg.to_radians());
        let pose = &mut c.camera.pose;
        pose.rotation *= turn;
        pose.translation.vector += dir(1) * translation_mm / 1000.0;
        c.bumps = c.bumps.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use nalgebra::Point3;

    use super::*;
    use crate::sim::config::default_cameras;

    #[test]
    fn cameras_look_where_they_are_placed() {
        let cfg = RigConfig::default();
        let rig = SimRig::new(&cfg, 1);
        for (c, p) in rig.cameras.iter().zip(default_cameras()) {
            let target = Point3::from(p.target);
            let px = c.camera.project(&target).expect("in front");
            let k = c.camera.intrinsics;
            // Within the spread of the mounting (1° per axis) and principal point.
            assert!(
                (px.x - k.cx).abs() < 20.0 && (px.y - k.cy).abs() < 20.0,
                "{px}"
            );
            // Level rows: the world's up goes up the picture (−y) for the corner cameras.
            if p.position[2] > 1.0 {
                let above = c.camera.to_camera(&(target + Vector3::z() * 0.3));
                let at = c.camera.to_camera(&target);
                assert!(above.y < at.y);
            }
        }
        let macs: std::collections::BTreeSet<_> =
            rig.cameras.iter().map(|c| c.camera.mac).collect();
        assert_eq!(macs.len(), 5);
        assert!(rig.cameras.iter().all(|c| c.camera.mac.0[0] & 0x03 == 0x02));
    }

    #[test]
    fn gravity_points_down_in_camera_axes() {
        let cfg = RigConfig {
            accel: crate::sim::config::AccelConfig {
                misalignment_deg: 0.0,
                noise_ug: 0.0,
            },
            ..RigConfig::default()
        };
        let rig = SimRig::new(&cfg, 1);
        // The floor camera looks up: gravity along −z of the camera.
        let g = rig.gravity_ug(4, 0);
        assert!(g[2] < -999_000, "{g:?}");
        // A corner camera tilted down: gravity mostly down the picture (+y), some forward.
        let g = rig.gravity_ug(0, 0);
        assert!(g[1] > 700_000 && g[2] > 300_000, "{g:?}");
        let n = g.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>().sqrt();
        assert!((n - 1e6).abs() < 2.0);
    }

    #[test]
    fn a_bump_moves_the_pose_and_the_counter() {
        let mut rig = SimRig::new(&RigConfig::default(), 1);
        let before = rig.cameras[2].camera.pose;
        rig.bump(2, 1.0, 5.0, 77);
        let after = rig.cameras[2].camera.pose;
        assert!((before.rotation.angle_to(&after.rotation).to_degrees() - 1.0).abs() < 1e-9);
        let moved = (before.translation.vector - after.translation.vector).norm();
        assert!((moved - 0.005).abs() < 1e-12);
        assert_eq!(rig.cameras[2].bumps, 1);
    }
}
