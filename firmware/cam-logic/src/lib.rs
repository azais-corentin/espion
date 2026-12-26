//! What `cam-p4` decides, without the hardware: it reads the registers and carries the decisions
//! out, the arithmetic and the rules are here, where the host can test them.
//!
//! - [`budget`]: the times of a frame, and the relations between them, checked by the compiler.
//! - [`camera`]: the camera settings a board takes, and how it cuts their frames.
//! - [`clock`]: the second core's cycle counter on the board's own time.
//! - [`frames`]: which frame is triggered next, and which reading and picture is whose.
//! - [`servo`]: network time against the capture timer, and the frame schedule.
//! - [`steering`]: the controller that keeps a slave's PTP clock on its master's.
//! - [`headroom`]: the LED boost's duty from the voltage left at the string's end.
//! - [`lamp`]: when the IR LEDs may light, and what stops them.
//! - [`ring`]: the log's ring of numbered records.

#![cfg_attr(not(test), no_std)]

pub mod budget;
pub mod camera;
pub mod clock;
pub mod frames;
pub mod headroom;
pub mod lamp;
pub mod ring;
pub mod servo;
#[cfg(test)]
mod sim;
pub mod steering;
