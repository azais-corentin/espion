//! A/B firmware updates of `cam-p4`, without the hardware: which slot boots, writing and
//! checking the other one, confirming or giving up an image, the crash report and the
//! crash-loop count. README.md tells how the pieces work together.
//!
//! - [`layout`]: where everything lies in flash, and the check of the partition table.
//! - [`otadata`]: the two records ESP-IDF's bootloader picks the slot from.
//! - [`image`]: the header and descriptor of an application image.
//! - [`transfer`]: an update on its way into a slot.
//! - [`crash`]: the crash report and the crash-loop count kept across a restart.
//!
//! The flash is a [`Flash`]; the tests run on a simulated one that loses power after any
//! operation, booted by a model of the bootloader.

#![no_std]

#[cfg(any(test, feature = "sim"))]
extern crate std;

pub mod crash;
pub mod image;
pub mod layout;
pub mod otadata;
pub mod transfer;

#[cfg(any(test, feature = "sim"))]
pub mod sim;

/// Bytes of a flash sector, the erase unit.
pub const SECTOR: usize = 4096;

/// NOR flash: an erase sets every bit of a sector, a write only clears bits.
pub trait Flash {
    /// What the flash reports when it fails.
    type Error;

    /// Reads `buf.len()` bytes at `at`. Both are multiples of 4.
    fn read(&mut self, at: u32, buf: &mut [u8]) -> Result<(), Self::Error>;
    /// Erases the sector at `at`.
    fn erase(&mut self, at: u32) -> Result<(), Self::Error>;
    /// Writes `bytes` at `at`. Both are multiples of 4.
    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), Self::Error>;
}

/// A sector's bytes, aligned for the flash.
#[repr(C, align(4))]
pub struct Sector(pub [u8; SECTOR]);

impl Sector {
    /// All bytes erased.
    pub const ERASED: Self = Self([0xFF; SECTOR]);
}
