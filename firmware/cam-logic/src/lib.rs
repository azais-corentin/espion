//! What `cam-p4` decides, without the hardware: it reads the registers and carries the decisions
//! out, the arithmetic and the rules are here, where the host can test them.
//!
//! - [`budget`]: the times of a frame, and the relations between them, checked by the compiler.
//! - [`servo`]: network time against the capture timer, and the frame schedule.
//! - [`steering`]: the controller that keeps a slave's PTP clock on its master's.
//! - [`headroom`]: the LED boost's duty from the voltage left at the string's end.
//! - [`ring`]: the log's ring of numbered records.

#![cfg_attr(not(test), no_std)]

pub mod budget;
pub mod headroom;
pub mod ring;
pub mod servo;
pub mod steering;
