//! poc-viewer: live view and control of the OV9281 on the ESP32-P4-ETH proof of concept, over
//! the camera stream of `espion-proto` (`docs/protocol.md`, "Camera stream").
//!
//! The library holds everything but the window, so the tests run it without one:
//!
//! - [`camera`]: the camera settings checked with the `ov9281` driver, as the firmware checks
//!   them, and the figures the viewer shows before anything is sent.
//! - [`net`]: the network thread: requests with retry, polling, chunk reassembly, the newest
//!   complete frame, statistics.
//! - [`fake`]: a fake camera that speaks the protocol (`--fake`, the `poc-fake-cam` binary,
//!   the tests).
//! - [`jpeg`]: JPEG frames: the header check and decoding to RAW8.
//! - [`decode`]: the decoding stage between the network thread and the window (JPEG decoded
//!   off the UI thread, only what can be shown).
//! - [`stream`]: the stream settings as the window edits them: the JPEG quality set by hand,
//!   kept apart from the ceiling sent with automatic quality.
//! - [`timing`]: where a frame's time goes, from its exposure to the GPU: the board's times
//!   from the state, this PC's from each frame presented, one typical frame a second.
//! - [`addr`]: camera addresses with an interface scope, and the local address to bind.
//! - [`blobs`]: the board's blobs as the window shows them: the frame that goes with the
//!   picture, the single-marker statistics, the trail.
//! - [`echo`]: settings sent and not yet shown by the board, told apart from changes the
//!   board makes itself.
//! - [`screen_target`]: the screen target: a page that draws simulated markers on a screen in front
//!   of the camera, the calibration of that screen on the sensor and the check of the blobs.
//! - [`ptp`]: the board's PTP figures over its last states (the offset from the master, the
//!   PPS capture spacing).

pub mod addr;
pub mod blobs;
pub mod camera;
pub mod decode;
pub mod echo;
pub mod fake;
pub mod jpeg;
pub mod net;
pub mod ptp;
pub mod screen_target;
pub mod stream;
pub mod timing;
