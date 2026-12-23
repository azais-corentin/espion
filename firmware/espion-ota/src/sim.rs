//! The tests' flash and bootloader (feature `sim`): a NOR flash that loses power after a set number of
//! operations, and ESP-IDF v6.1's choice of the slot to start
//! (`bootloader_utility_get_selected_boot_partition`, `bootloader_utility_load_boot_image`)
//! with rollback on and no factory image.

use sha2::{Digest, Sha256};
use std::vec;
use std::vec::Vec;

use crate::layout::{OTADATA, SLOT_SIZE, SLOTS};
use crate::otadata::crc;
use crate::transfer::{CHUNK, Error, Transfer};
use crate::{Flash, SECTOR, Sector};

/// The supply went away: nothing works until [`Nor::power_on`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerCut;

/// Bytes kept of each slot; the tests' images are smaller.
const SLOT_KEPT: usize = 8 * SECTOR;

/// The flash: everything below the slots, and the start of each slot.
#[derive(Clone)]
pub struct Nor {
    low: Vec<u8>,
    slots: [Vec<u8>; 2],
    left: Option<u32>,
}

impl Nor {
    /// An erased flash.
    #[expect(
        clippy::new_without_default,
        reason = "an erased flash is no obvious default"
    )]
    pub fn new() -> Self {
        Self {
            low: vec![0xFF; SLOTS[0] as usize],
            slots: [vec![0xFF; SLOT_KEPT], vec![0xFF; SLOT_KEPT]],
            left: None,
        }
    }

    fn at(&mut self, at: u32, len: usize) -> &mut [u8] {
        let (bytes, at) = match crate::layout::slot_at(at) {
            Some(s) => (&mut self.slots[s], at - SLOTS[s]),
            None => (&mut self.low, at),
        };
        &mut bytes[at as usize..at as usize + len]
    }

    /// Puts `bytes` at `at`, as if flashed over USB.
    pub fn load(&mut self, at: u32, bytes: &[u8]) {
        self.at(at, bytes.len()).copy_from_slice(bytes);
    }

    /// What lies at `at`.
    pub fn bytes(&mut self, at: u32, len: usize) -> &[u8] {
        self.at(at, len)
    }

    /// The operation after `n` more is cut half-way.
    pub fn cut_after(&mut self, n: u32) {
        self.left = Some(n);
    }

    /// The supply is back.
    pub fn power_on(&mut self) {
        self.left = None;
    }

    /// Whether the next operation completes; the one the power goes in does its first half.
    fn spend(&mut self) -> Result<bool, PowerCut> {
        match &mut self.left {
            None => Ok(true),
            Some(u32::MAX) => Err(PowerCut),
            Some(0) => {
                self.left = Some(u32::MAX);
                Ok(false)
            }
            Some(n) => {
                *n -= 1;
                Ok(true)
            }
        }
    }

    fn record(&mut self, i: usize) -> (u32, u32, bool) {
        let b = self.bytes(OTADATA + (i * SECTOR) as u32, 32);
        let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        (word(0), word(24), word(28) == crc(word(0)))
    }

    fn set_state(&mut self, i: usize, state: u32) -> Result<(), PowerCut> {
        let at = OTADATA + (i * SECTOR) as u32;
        let mut b = self.bytes(at, 32).to_vec();
        b[24..28].copy_from_slice(&state.to_le_bytes());
        self.erase(at)?;
        self.write(at, &b)
    }

    /// Whether the slot's image is whole: its appended SHA-256 is right.
    fn bootable(&mut self, slot: usize) -> bool {
        let bytes = &self.slots[slot];
        let len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        (32..=SLOT_KEPT - 32).contains(&len)
            && Sha256::digest(&bytes[..len])[..] == bytes[len..len + 32]
    }

    /// One start: the slot started, `None` when no image is good.
    pub fn try_boot(&mut self) -> Result<Option<usize>, PowerCut> {
        for i in 0..2 {
            if self.record(i).1 == 1 {
                self.set_state(i, 4)?;
            }
        }
        let r = [self.record(0), self.record(1)];
        let invalid =
            |(seq, state, _): (u32, u32, bool)| seq == u32::MAX || [3, 4].contains(&state);
        let mut initial = false;
        let start = if invalid(r[0]) && invalid(r[1]) {
            initial = r.iter().all(|&(seq, _, ok)| seq == u32::MAX || !ok);
            Some(0)
        } else {
            let usable = |i: usize| !invalid(r[i]) && r[i].2;
            let active = match (usable(0), usable(1)) {
                (true, true) => Some(usize::from(r[1].0 > r[0].0)),
                (true, false) => Some(0),
                (false, true) => Some(1),
                (false, false) => None,
            };
            if let Some(i) = active
                && r[i].1 == 0
            {
                self.set_state(i, 1)?;
            }
            active.map(|i| ((r[i].0 - 1) % 2) as usize)
        };
        let order = match start {
            Some(1) => [1, 0],
            _ => [0, 1],
        };
        let Some(slot) = order.into_iter().find(|&s| self.bootable(s)) else {
            return Ok(None);
        };
        if initial {
            let seq = slot as u32 + 1;
            let mut b = [0xFF; 32];
            b[..4].copy_from_slice(&seq.to_le_bytes());
            b[24..28].copy_from_slice(&2u32.to_le_bytes());
            b[28..].copy_from_slice(&crc(seq).to_le_bytes());
            self.erase(OTADATA)?;
            self.write(OTADATA, &b)?;
        }
        Ok(Some(slot))
    }

    /// [`try_boot`](Self::try_boot) with the supply on.
    pub fn boot_slot(&mut self) -> Option<usize> {
        self.try_boot().unwrap()
    }

    /// The build number ([`image`]) of the image one start starts.
    pub fn boot_build(&mut self) -> Option<u8> {
        self.boot_slot().map(|s| self.slots[s][0x20 + 144])
    }
}

impl Flash for Nor {
    type Error = PowerCut;

    fn read(&mut self, at: u32, buf: &mut [u8]) -> Result<(), PowerCut> {
        assert!(at.is_multiple_of(4) && buf.len().is_multiple_of(4));
        if self.left == Some(u32::MAX) {
            return Err(PowerCut);
        }
        buf.copy_from_slice(self.at(at, buf.len()));
        Ok(())
    }

    fn erase(&mut self, at: u32) -> Result<(), PowerCut> {
        assert!(at.is_multiple_of(SECTOR as u32));
        let whole = self.spend()?;
        // An erase cut short leaves bits anywhere in between.
        let sector = self.at(at, SECTOR);
        if whole {
            sector.fill(0xFF);
            return Ok(());
        }
        sector.iter_mut().step_by(2).for_each(|b| *b = 0xFF);
        Err(PowerCut)
    }

    fn write(&mut self, at: u32, bytes: &[u8]) -> Result<(), PowerCut> {
        assert!(at.is_multiple_of(4) && bytes.len().is_multiple_of(4));
        assert!(at as usize + bytes.len() <= (SLOTS[1] + SLOT_SIZE) as usize);
        let whole = self.spend()?;
        let len = if whole { bytes.len() } else { bytes.len() / 2 };
        for (cell, b) in self.at(at, len).iter_mut().zip(bytes) {
            *cell &= b;
        }
        if whole { Ok(()) } else { Err(PowerCut) }
    }
}

/// An image of `len` bytes that names `project` and build `build`, its length (for
/// [`Nor::bootable`]) in the unchecked bytes 4..8 and its SHA-256 at the end.
pub fn image(project: &str, build: u8, len: usize) -> Vec<u8> {
    let mut b: Vec<u8> = (0..len - 32).map(|i| (i * 7 + i / 251) as u8).collect();
    b[..24].fill(0);
    b[0] = 0xE9;
    b[4..8].copy_from_slice(&((len - 32) as u32).to_le_bytes());
    b[12] = 0x12;
    b[23] = 1;
    b[0x20..0x24].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
    b[0x20 + 48..0x20 + 80].fill(0);
    b[0x20 + 48..][..project.len()].copy_from_slice(project.as_bytes());
    b[0x20 + 144..][..32].fill(build);
    let hash = Sha256::digest(&b);
    b.extend_from_slice(&hash);
    b
}

/// Sends a whole image into `slot` and checks it.
pub fn send(nor: &mut Nor, slot: usize, bytes: &[u8]) -> Result<(), Error<PowerCut>> {
    let mut sector = Sector::ERASED;
    let mut t = Transfer::new(slot, bytes.len() as u32, Sha256::digest(bytes).into())?;
    for (i, c) in bytes.chunks(CHUNK).enumerate() {
        t.data(nor, &mut sector, "cam-p4", (i * CHUNK) as u32, c)?;
    }
    t.verify(nor, &mut sector)
}
