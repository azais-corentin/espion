//! espion-calib: the camera model the host crates share and the rig's calibration.
//!
//! - [`camera`]: pinhole with Brown-Conrady distortion, the camera's pose, its board's MAC.
//! - [`file`]: the calibration file (TOML, one table per camera keyed by MAC).
//! - [`wand`]: the calibration wand's geometry and the file with its measured size.
//! - [`session`]: a wand session's input and the solve (selection, first estimate, adjustment,
//!   world frame).
//! - [`wand2d`]: the wand found and labelled in one camera's blobs.
//! - [`init`]: the first estimate with no prior (essential matrices, spanning tree, wand scale).
//! - [`select`]: frame selection over each camera's image and the wand's looks.
//! - [`ba`]: the bundle adjustment (Levenberg-Marquardt, Schur complement, Huber).
//! - [`coverage`]: per-camera image coverage and reprojection RMS, live.
//! - [`world`]: the world frame from the floor wand, checked against gravity.
//! - [`refine`]: online extrinsics refinement from tracked markers, gauge held.
//! - [`drift`]: per-camera drift and bump flags.
//! - [`geom`]: shared geometry and the seeded generator.

pub mod ba;
pub mod camera;
pub mod coverage;
pub mod drift;
pub mod file;
pub mod geom;
pub mod init;
pub mod refine;
pub mod select;
pub mod session;
pub mod wand;
pub mod wand2d;
pub mod world;

pub use camera::{Camera, Distortion, Intrinsics, Mac};
pub use file::Rig;
pub use wand::Wand;
