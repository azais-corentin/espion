//! espion-bringup: checks of an espion-cam board running the bring-up firmware.
//!
//! The firmware answers UDP echo (RFC 862) on port 7 at its link-local address (`fe80::` and
//! the modified EUI-64 of its MAC). Against it:
//!
//! - [`find`]: the boards on the link, each with the MAC its address is made from;
//! - [`soak`]: datagrams paced at a set rate, every echo checked byte for byte
//!   ([`pattern`]), lost, corrupt, out-of-order and duplicate echoes counted, and the round-trip
//!   times; PASS is 0 corrupt and 0 lost;
//! - [`ramp`]: short soaks at rising rates up to the first loss;
//! - [`boost`]: the LED boost of a `boost-test` build, driven over UDP while a [`meter`] on the
//!   board's USB input guards its current, with a live [`plot`] in a browser.
//!
//! [`responder`] is a local echo service with injectable faults, for the tests.

pub mod addr;
pub mod boost;
pub mod find;
pub mod meter;
pub mod pattern;
pub mod plot;
pub mod ramp;
pub mod responder;
pub mod soak;
