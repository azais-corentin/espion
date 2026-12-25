//! espion-lens: a camera's lens (focal length, optical centre, distortion) from live video of a
//! screen that shows a coded chessboard, the camera moved by hand.
//!
//! - [`board`]: the chessboard on the screen.
//! - [`detect`]: its corners in one frame.
//! - [`lens`]: the lens model, both ways, and how far two lenses are apart.
//! - [`solve`]: lens, screen and camera poses fitted to the frames together.
//! - [`sim`]: pictures and corners of the board through a known lens, for the tests.

pub mod board;
pub mod detect;
pub mod lens;
pub mod sim;
pub mod solve;
