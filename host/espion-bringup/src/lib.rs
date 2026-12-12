//! espion-bringup: Ethernet checks of an espion-cam board running the bring-up firmware.
//!
//! The firmware answers UDP echo (RFC 862) on port 7 at its link-local address (`fe80::` and
//! the modified EUI-64 of its MAC) and nothing else. Against it:
//!
//! - [`find`]: the boards on the link, each with the MAC its address is made from;
//! - [`soak`]: datagrams paced at a set rate, every echo checked byte for byte
//!   ([`pattern`]), lost, corrupt, out-of-order and duplicate echoes counted, and the round-trip
//!   times; PASS is 0 corrupt and 0 lost;
//! - [`ramp`]: short soaks at rising rates up to the first loss.
//!
//! [`responder`] is a local echo service with injectable faults, for the tests.

pub mod addr;
pub mod find;
pub mod pattern;
pub mod ramp;
pub mod responder;
pub mod soak;
