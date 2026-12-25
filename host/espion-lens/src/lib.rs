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
//! - [`sim`]: pictures and corners of the board through a known lens, for the tests.

pub mod board;
pub mod detect;
pub mod keep;
pub mod lens;
pub mod progress;
pub mod session;
pub mod sim;
pub mod solve;
