//! The rig's calibration file: TOML, one table per camera keyed by its board's MAC, with the
//! intrinsics of the window they were solved in, the Brown-Conrady distortion and the pose.
//!
//! ```toml
//! version = 2
//!
//! [camera."80:f1:b2:da:e4:67"]
//! width = 640
//! height = 400
//! fx = 489.5
//! fy = 489.5
//! cx = 319.5
//! cy = 199.5
//! distortion = { k1 = 0.27, k2 = -1.48, k3 = 3.39, k4 = -2.74, p1 = 0.0, p2 = 0.0 }
//! # World from camera: unit quaternion [w, x, y, z], the camera's centre in metres.
//! rotation = [1.0, 0.0, 0.0, 0.0]
//! position = [0.0, 0.0, 2.4]
//! ```

use std::{collections::BTreeMap, fmt, fs, io, path::Path};

use nalgebra::{Isometry3, Quaternion, Translation3, UnitQuaternion};
use serde::{Deserialize, Serialize};

use crate::camera::{Camera, Distortion, Intrinsics, Mac};

/// The file format's version; a reader refuses any other.
pub const VERSION: u32 = 2;

/// The rig: every camera's calibration, in MAC order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rig {
    pub cameras: Vec<Camera>,
}

/// Why a calibration file could not be read or written.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Parse(toml::de::Error),
    Write(toml::ser::Error),
    /// The file's `version` is not [`VERSION`].
    Version(u32),
    /// A camera's rotation is not a unit quaternion (its norm).
    Rotation(Mac, f64),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "calibration file: {e}"),
            Self::Parse(e) => write!(f, "calibration file: {e}"),
            Self::Write(e) => write!(f, "calibration file: {e}"),
            Self::Version(v) => write!(f, "calibration file version {v}, expected {VERSION}"),
            Self::Rotation(m, n) => {
                write!(
                    f,
                    "camera {m}: rotation is not a unit quaternion (norm {n})"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

#[derive(Serialize, Deserialize)]
struct FileRepr {
    version: u32,
    #[serde(default)]
    camera: BTreeMap<Mac, CameraRepr>,
}

#[derive(Serialize, Deserialize)]
struct CameraRepr {
    width: u16,
    height: u16,
    fx: f64,
    fy: f64,
    cx: f64,
    cy: f64,
    distortion: Distortion,
    rotation: [f64; 4],
    position: [f64; 3],
}

/// Largest departure of a stored rotation's norm from 1 that is taken as rounding.
const UNIT_TOLERANCE: f64 = 1e-6;

impl Rig {
    /// The camera of board `mac`.
    pub fn camera(&self, mac: Mac) -> Option<&Camera> {
        self.cameras.iter().find(|c| c.mac == mac)
    }

    /// Parses a calibration file's text.
    pub fn from_toml(text: &str) -> Result<Self, Error> {
        let f: FileRepr = toml::from_str(text).map_err(Error::Parse)?;
        if f.version != VERSION {
            return Err(Error::Version(f.version));
        }
        let cameras = f
            .camera
            .into_iter()
            .map(|(mac, c)| {
                let [w, x, y, z] = c.rotation;
                let q = Quaternion::new(w, x, y, z);
                let norm = q.norm();
                if (norm - 1.0).abs() > UNIT_TOLERANCE {
                    return Err(Error::Rotation(mac, norm));
                }
                Ok(Camera {
                    mac,
                    intrinsics: Intrinsics {
                        width: c.width,
                        height: c.height,
                        fx: c.fx,
                        fy: c.fy,
                        cx: c.cx,
                        cy: c.cy,
                        distortion: c.distortion,
                    },
                    pose: Isometry3::from_parts(
                        Translation3::new(c.position[0], c.position[1], c.position[2]),
                        UnitQuaternion::from_quaternion(q),
                    ),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { cameras })
    }

    /// The calibration file's text.
    pub fn to_toml(&self) -> Result<String, Error> {
        let camera = self
            .cameras
            .iter()
            .map(|c| {
                let k = c.intrinsics;
                let q = c.pose.rotation.quaternion();
                let t = c.pose.translation.vector;
                (
                    c.mac,
                    CameraRepr {
                        width: k.width,
                        height: k.height,
                        fx: k.fx,
                        fy: k.fy,
                        cx: k.cx,
                        cy: k.cy,
                        distortion: k.distortion,
                        rotation: [q.w, q.i, q.j, q.k],
                        position: [t.x, t.y, t.z],
                    },
                )
            })
            .collect();
        toml::to_string(&FileRepr {
            version: VERSION,
            camera,
        })
        .map_err(Error::Write)
    }

    /// Reads a calibration file.
    pub fn load(path: &Path) -> Result<Self, Error> {
        Self::from_toml(&fs::read_to_string(path).map_err(Error::Io)?)
    }

    /// Writes a calibration file.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        fs::write(path, self.to_toml()?).map_err(Error::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rig() -> Rig {
        let mut cameras: Vec<Camera> = (0..3u8)
            .map(|i| Camera {
                mac: Mac([0x02, 0, 0, 0, 0, i]),
                intrinsics: Intrinsics {
                    distortion: Distortion {
                        k1: 0.09 + f64::from(i) * 0.01,
                        k2: -0.18,
                        k3: 0.02,
                        k4: -0.03,
                        p1: 1e-3,
                        p2: -2e-4,
                    },
                    ..Intrinsics::pinhole(640, 400, 489.5 + f64::from(i))
                },
                pose: Isometry3::from_parts(
                    Translation3::new(1.9, -1.9 + f64::from(i), 2.4),
                    UnitQuaternion::from_euler_angles(2.1, 0.2 * f64::from(i), 0.7),
                ),
            })
            .collect();
        cameras.sort_by_key(|c| c.mac);
        Rig { cameras }
    }

    #[test]
    fn a_rig_round_trips_through_its_file() {
        let r = rig();
        let text = r.to_toml().unwrap();
        assert!(text.contains("[camera.\"02:00:00:00:00:01\"]"), "{text}");
        let back = Rig::from_toml(&text).unwrap();
        assert_eq!(back.cameras.len(), 3);
        for (a, b) in r.cameras.iter().zip(&back.cameras) {
            assert_eq!(a.mac, b.mac);
            assert_eq!(a.intrinsics, b.intrinsics);
            assert!((a.pose.translation.vector - b.pose.translation.vector).norm() < 1e-12);
            assert!(a.pose.rotation.angle_to(&b.pose.rotation) < 1e-12);
        }
    }

    #[test]
    fn other_versions_and_bad_rotations_are_refused() {
        let text = rig().to_toml().unwrap();
        let v1 = text.replacen("version = 2", "version = 1", 1);
        assert!(matches!(Rig::from_toml(&v1), Err(Error::Version(1))));
        let r = Rig {
            cameras: rig().cameras[..1].to_vec(),
        };
        let one = r.to_toml().unwrap();
        let start = one.find("rotation = [").unwrap() + "rotation = [".len();
        let end = start + one[start..].find(']').unwrap();
        let bad = format!("{}2.0, 0.0, 0.0, 0.0{}", &one[..start], &one[end..]);
        assert!(matches!(Rig::from_toml(&bad), Err(Error::Rotation(..))));
    }
}
