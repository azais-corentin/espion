//! espion-bringup: an espion-cam board from the host, over Ethernet: development of its firmware
//! and checks of the hardware.
//!
//! The management service (UDP 5011, `espion_proto::mgmt`) is in every build of the firmware:
//!
//! - [`boards`]: finding the boards, choosing among them, what this computer remembers of them;
//! - [`update`]: a new image on one or all boards, confirmed or rolled back;
//! - [`follow`]: the live log; [`crash`]: crash reports as source lines;
//! - [`client`]: the requests under them; [`fake`]: simulated boards, for the tests.
//!
//! The firmware answers UDP echo (RFC 862) on port 7 at its link-local address (`fe80::` and
//! the modified EUI-64 of its MAC). Against it:
//!
//! - [`find`]: the boards on the link, each with the MAC its address is made from;
//! - [`soak`]: datagrams paced at a set rate, every echo checked byte for byte
//!   ([`pattern`]), lost, corrupt, out-of-order and duplicate echoes counted, and the round-trip
//!   times; PASS is 0 corrupt and 0 lost;
//! - [`ramp`]: short soaks at rising rates up to the first loss;
//! - [`boost`]: the LED boost of a `boost-test` image, driven over UDP while a [`meter`] on the
//!   board's USB input guards its current, with a live [`plot`] in a browser.
//!
//! [`responder`] is a local echo service with injectable faults, for the tests.

pub mod addr;
pub mod boards;
pub mod boost;
pub mod client;
pub mod crash;
pub mod fake;
pub mod find;
pub mod follow;
pub mod meter;
pub mod pattern;
pub mod plot;
pub mod ramp;
pub mod responder;
pub mod soak;
pub mod update;
