//! An update on its way into the slot that is not running: chunks gathered into sectors, each
//! written when it is whole, then everything read back and checked.
//!
//! Chunks may come twice or not at all: a sector is only acknowledged whole, and the sender
//! repeats what was not.

use sha2::{Digest, Sha256};

use crate::layout::{SLOT_SIZE, SLOTS};
use crate::{Flash, SECTOR, Sector, image};

/// Bytes per chunk: every chunk but the image's last, at a multiple of it.
pub const CHUNK: usize = 1024;

/// Why an update stopped or a chunk was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    /// The flash failed.
    Flash(E),
    /// The image is empty or larger than a slot.
    Size,
    /// Not an image of this firmware for this chip.
    Image,
    /// A chunk off the grid, past the image or past the next sector; or not all came.
    Order,
    /// What was read back is not the image announced.
    Hash,
}

impl<E> From<E> for Error<E> {
    fn from(e: E) -> Self {
        Self::Flash(e)
    }
}

/// An image being written. The sector buffer is the caller's (a static on the board).
pub struct Transfer {
    slot: usize,
    size: u32,
    sha256: [u8; 32],
    /// Everything before it is written; a multiple of [`SECTOR`], or `size`.
    next: u32,
    /// Chunks of the sector at `next` that came.
    have: u8,
}

impl Transfer {
    /// Starts an update of `slot` with an image of `size` bytes. Nothing is written yet.
    pub fn new<E>(slot: usize, size: u32, sha256: [u8; 32]) -> Result<Self, Error<E>> {
        if !(image::HEAD as u32..=SLOT_SIZE).contains(&size) {
            return Err(Error::Size);
        }
        Ok(Self {
            slot,
            size,
            sha256,
            next: 0,
            have: 0,
        })
    }

    /// Whether this is the update of that image.
    pub fn is(&self, size: u32, sha256: &[u8; 32]) -> bool {
        self.size == size && self.sha256 == *sha256
    }

    /// Every byte before this offset is written.
    pub fn next(&self) -> u32 {
        self.next
    }

    /// Bytes of the image in the sector at `next`.
    fn sector_len(&self) -> usize {
        ((self.size - self.next) as usize).min(SECTOR)
    }

    /// Takes a chunk. The new [`next`](Self::next) when it completed a sector or that sector
    /// was written before; `None` while the sector lacks chunks. `project`: the name the
    /// image has to carry, checked before anything is written.
    pub fn data<F: Flash>(
        &mut self,
        flash: &mut F,
        sector: &mut Sector,
        project: &str,
        offset: u32,
        bytes: &[u8],
    ) -> Result<Option<u32>, Error<F::Error>> {
        let left = self.size.checked_sub(offset).ok_or(Error::Order)?;
        if !offset.is_multiple_of(CHUNK as u32) || bytes.len() != (left as usize).min(CHUNK) {
            return Err(Error::Order);
        }
        if offset < self.next || self.next == self.size {
            return Ok(Some(self.next));
        }
        let at = (offset - self.next) as usize;
        let len = self.sector_len();
        if at >= len {
            return Err(Error::Order);
        }
        sector.0[at..at + bytes.len()].copy_from_slice(bytes);
        self.have |= 1 << (at / CHUNK);
        if self.have.count_ones() as usize != len.div_ceil(CHUNK) {
            return Ok(None);
        }
        sector.0[len..].fill(0xFF);
        if self.next == 0 && image::describe(&sector.0).is_none_or(|d| d.project != project) {
            return Err(Error::Image);
        }
        let to = SLOTS[self.slot] + self.next;
        flash.erase(to)?;
        flash.write(to, &sector.0[..len.next_multiple_of(4)])?;
        self.next += len as u32;
        self.have = 0;
        Ok(Some(self.next))
    }

    /// Reads the whole image back from the flash and checks its SHA-256.
    pub fn verify<F: Flash>(
        &self,
        flash: &mut F,
        sector: &mut Sector,
    ) -> Result<(), Error<F::Error>> {
        if self.next != self.size {
            return Err(Error::Order);
        }
        let mut hash = Sha256::new();
        for at in (0..self.size).step_by(SECTOR) {
            let len = ((self.size - at) as usize).min(SECTOR);
            flash.read(
                SLOTS[self.slot] + at,
                &mut sector.0[..len.next_multiple_of(4)],
            )?;
            hash.update(&sector.0[..len]);
        }
        if hash.finalize()[..] != self.sha256 {
            return Err(Error::Hash);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{Nor, PowerCut, image, send};

    const OLD: u8 = 1;
    const NEW: u8 = 2;

    fn sha(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    #[test]
    fn image_of_an_odd_size_arrives_whole() {
        let mut nor = Nor::new();
        let bytes = image("cam-p4", NEW, 3 * SECTOR + 1025);
        send(&mut nor, 1, &bytes).unwrap();
        assert_eq!(nor.bytes(SLOTS[1], bytes.len()), &bytes[..]);
    }

    #[test]
    fn lost_and_repeated_chunks_are_harmless() {
        let mut nor = Nor::new();
        let bytes = image("cam-p4", NEW, 2 * SECTOR);
        let mut sector = Sector::ERASED;
        let mut t = Transfer::new::<PowerCut>(1, bytes.len() as u32, sha(&bytes)).unwrap();
        let mut put = |t: &mut Transfer, i: usize| {
            let at = i * CHUNK;
            t.data(
                &mut nor,
                &mut sector,
                "cam-p4",
                at as u32,
                &bytes[at..at + CHUNK],
            )
        };
        assert_eq!(put(&mut t, 3), Ok(None));
        assert_eq!(put(&mut t, 0), Ok(None));
        assert_eq!(put(&mut t, 0), Ok(None));
        assert_eq!(put(&mut t, 1), Ok(None));
        assert_eq!(put(&mut t, 5), Err(Error::Order), "chunk 2 is missing");
        assert_eq!(put(&mut t, 2), Ok(Some(4096)));
        assert_eq!(put(&mut t, 1), Ok(Some(4096)));
        for i in 4..7 {
            assert_eq!(put(&mut t, i), Ok(None));
        }
        assert_eq!(put(&mut t, 7), Ok(Some(8192)));
        let mut buf = Sector::ERASED;
        assert_eq!(t.verify(&mut nor, &mut buf), Ok(()));
    }

    #[test]
    fn another_projects_image_is_refused_before_anything_is_written() {
        let mut nor = Nor::new();
        nor.load(SLOTS[1], &[0x55; 64]);
        let bytes = image("poc-p4-eth", NEW, 2 * SECTOR);
        assert_eq!(send(&mut nor, 1, &bytes), Err(Error::Image));
        assert_eq!(nor.bytes(SLOTS[1], 64), &[0x55; 64]);
    }

    #[test]
    fn changed_byte_fails_the_check() {
        let mut nor = Nor::new();
        let bytes = image("cam-p4", NEW, 2 * SECTOR);
        let mut t = Transfer::new::<PowerCut>(1, bytes.len() as u32, sha(&bytes)).unwrap();
        let mut sector = Sector::ERASED;
        let mut sent = bytes.clone();
        sent[5000] ^= 1;
        for (i, c) in sent.chunks(CHUNK).enumerate() {
            t.data(&mut nor, &mut sector, "cam-p4", (i * CHUNK) as u32, c)
                .unwrap();
        }
        assert_eq!(t.verify(&mut nor, &mut sector), Err(Error::Hash));
    }

    #[test]
    fn sizes_no_slot_can_hold_are_refused() {
        for size in [0, SLOT_SIZE + 1] {
            let t = Transfer::new::<PowerCut>(1, size, [0; 32]);
            assert_eq!(t.err(), Some(Error::Size));
        }
    }

    /// A whole update, started from slot `from`; the new image confirms itself when `good`.
    fn update(nor: &mut Nor, from: usize, new: &[u8], good: bool) -> Result<(), PowerCut> {
        let cut = |_| PowerCut;
        crate::otadata::prepare(nor, from).map_err(cut)?;
        send(nor, 1 - from, new).map_err(|e| match e {
            Error::Flash(c) => c,
            e => panic!("{e:?}"),
        })?;
        crate::otadata::select_new(nor, from).map_err(cut)?;
        let slot = nor.try_boot()?.expect("bootable");
        assert_eq!(slot, 1 - from);
        if good {
            crate::otadata::confirm(nor, slot).map_err(cut)?;
        }
        Ok(())
    }

    /// Power lost after every flash operation of an update in turn, the bootloader's included:
    /// the board always starts a whole image, and keeps the new one only once it is confirmed.
    #[test]
    fn power_cut_anywhere_leaves_a_working_board() {
        let (old, new) = (image("cam-p4", OLD, 9000), image("cam-p4", NEW, 13_000));
        for from in [0, 1] {
            for good in [true, false] {
                let mut fresh = Nor::new();
                fresh.load(SLOTS[from], &old);
                fresh.load(SLOTS[1 - from], &image("cam-p4", 9, 7000));
                if from == 1 {
                    crate::otadata::prepare(&mut fresh, 1).unwrap();
                }
                assert_eq!(fresh.boot_slot(), Some(from));
                let mut cuts = 0;
                loop {
                    let mut nor = fresh.clone();
                    nor.cut_after(cuts);
                    let done = update(&mut nor, from, &new, good).is_ok();
                    nor.power_on();
                    let first = nor.boot_build().expect("a bootable image");
                    let second = nor.boot_build().expect("a bootable image");
                    assert_eq!(second, nor.boot_build().unwrap(), "settled");
                    if done {
                        assert_eq!(second, if good { NEW } else { OLD });
                        break;
                    }
                    assert!(
                        [OLD, NEW].contains(&first),
                        "cut {cuts} from slot {from}: build {first}"
                    );
                    // Unconfirmed: the new image may start once, then the old one is back.
                    assert_eq!(second, OLD, "cut {cuts} from slot {from}");
                    // And the next update works.
                    let slot = nor.boot_slot().unwrap();
                    update(&mut nor, slot, &new, true).unwrap();
                    assert_eq!(nor.boot_build(), Some(NEW));
                    cuts += 1;
                }
                assert!(cuts > 10, "the update took {cuts} operations");
            }
        }
    }

    /// The previous image is one request away, and has to be confirmed again.
    #[test]
    fn power_cut_while_going_back_leaves_one_of_the_two_images() {
        let (a, b) = (image("cam-p4", OLD, 9000), image("cam-p4", NEW, 9000));
        let mut fresh = Nor::new();
        fresh.load(SLOTS[0], &a);
        update(&mut fresh, 0, &b, true).unwrap();
        for cuts in 0..4 {
            let mut nor = fresh.clone();
            nor.cut_after(cuts);
            let done = crate::otadata::select_previous(&mut nor, 1, true).is_ok();
            nor.power_on();
            assert_eq!(nor.boot_build(), Some(if done { OLD } else { NEW }));
        }
    }
}
