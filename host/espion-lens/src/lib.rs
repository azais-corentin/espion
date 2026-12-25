//! espion-lens: a camera's lens (focal length, optical centre, distortion) from live video of a
//! screen that shows a coded chessboard, the camera moved by hand.
//!
//! - [`board`]: the chessboard on the screen.
//! - [`detect`]: its corners in one frame.
//! - [`lens`]: the lens model, both ways, and how far two lenses are apart.
//! - [`solve`]: lens, screen and camera poses fitted to the frames together.
//! - [`keep`]: which frames are kept.
//! - [`progress`]: how far a measurement is, and what to do next.
//! - [`session`]: one camera's measurement, from its frames to its lens.
//! - [`camera`]: the cameras' pictures, and their settings put back.
//! - [`web`], [`tailscale`]: the screen's and the phone's page.
//! - [`run`]: the measurement from the first page to the last result.
//! - [`result`]: a measured lens as a file.
//! - [`sim`]: pictures and corners of the board through a known lens, for the tests.

pub mod board;
pub mod camera;
pub mod detect;
pub mod keep;
pub mod lens;
pub mod progress;
pub mod result;
pub mod run;
pub mod session;
pub mod sim;
pub mod solve;
pub mod tailscale;
pub mod web;
