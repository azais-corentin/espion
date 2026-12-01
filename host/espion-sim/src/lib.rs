//! espion-sim: simulated camera boards for the host's tracking pipeline.
//!
//! - [`board`]: the board engine: a board speaking the whole camera stream of `espion-proto`
//!   (requests and their checks, state, frames raw and JPEG, blobs), as `poc-p4-stream` does,
//!   over UDP, seeing whatever its [`board::Sensor`] shows it.
//! - [`detect`]: one frame through the board's detector, measure and background sample.
//! - [`sim`]: the simulated rig: a 3D scene (free markers, the calibration wand), the cameras
//!   that see it (pinhole and Brown-Conrady, their true calibration), each board's PTP clock,
//!   the faults, the frames each board would send for each `k`, and the ground truth, which
//!   never goes on the wire.

pub mod board;
pub mod detect;
pub mod sim;
