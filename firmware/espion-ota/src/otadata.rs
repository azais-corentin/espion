//! The OTA data: two records, each in its own sector, from which ESP-IDF's bootloader picks
//! the slot to start (`bootloader_utility.c`, `bootloader_common.c` of ESP-IDF v6.1).
//!
//! A record holds a sequence number, an image state and the number's CRC. The usable record
//! with the highest number is the selected one, and slot `(number - 1) % 2` starts. With
//! rollback on (`firmware/bootloader`), the bootloader turns the state `New` into `Pending` as it
//! starts an image, and at the next start a `Pending` record into `Aborted`, which is not
//! usable: the other record's slot starts.
//!
//! `esp-bootloader-esp-idf` 0.6.0 has an API for these records, not used here because it
//! selects a slot in two steps (number, then state; power lost in between starts the image
//! without rollback), reports nothing at all when one record is damaged, and confirms the
//! selected image even when another one is running.
//!
//! Every change here touches the sector of one record and leaves the running image's record
//! alone, or rewrites that one alone. Its number is written last, so a record cut short is not
//! usable.

use crate::layout::OTADATA;
use crate::{Flash, SECTOR};

/// State of a slot's image. The values are ESP-IDF's `esp_ota_img_states_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum State {
    /// Selected, not started yet.
    New = 0,
    /// Started once, not confirmed: dropped at the next start.
    Pending = 1,
    /// Confirmed.
    Valid = 2,
    /// Given up by the firmware.
    Invalid = 3,
    /// Given up by the bootloader.
    Aborted = 4,
    /// Set by tools that keep no state; the bootloader starts it.
    Undefined = 0xFFFF_FFFF,
}

impl State {
    fn from_raw(raw: u32) -> Option<Self> {
        Some(match raw {
            0 => Self::New,
            1 => Self::Pending,
            2 => Self::Valid,
            3 => Self::Invalid,
            4 => Self::Aborted,
            u32::MAX => Self::Undefined,
            _ => return None,
        })
    }

    /// Whether the bootloader starts an image in this state.
    fn usable(self) -> bool {
        !matches!(self, Self::Invalid | Self::Aborted)
    }

    /// Whether the image was confirmed (or needs no confirmation).
    fn trusted(self) -> bool {
        matches!(self, Self::Valid | Self::Undefined)
    }
}

/// A record with a right CRC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// Sequence number, from 1.
    pub seq: u32,
    /// State of the image it selects.
    pub state: State,
}

impl Entry {
    /// The slot it selects.
    pub fn slot(self) -> usize {
        (self.seq.wrapping_sub(1) % 2) as usize
    }
}

/// Why the OTA data could not be changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    /// The flash failed.
    Flash(E),
    /// The running image is not the selected one, or not awaiting confirmation.
    NotPending,
    /// The running image is not confirmed: the other slot is the only good one.
    Unconfirmed,
    /// The other slot holds no confirmed image.
    NoPrevious,
}

impl<E> From<E> for Error<E> {
    fn from(e: E) -> Self {
        Self::Flash(e)
    }
}

/// CRC-32 of the sequence number, as the bootloader computes it (`esp_rom_crc32_le` from
/// `u32::MAX`).
pub(crate) fn crc(seq: u32) -> u32 {
    crate::crash::crc32(&seq.to_le_bytes(), 0)
}

#[repr(align(4))]
struct Raw([u8; 32]);

/// The two records as read; `None`: erased, or damaged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OtaData {
    /// By sector.
    pub entries: [Option<Entry>; 2],
}

impl OtaData {
    /// Reads both records.
    pub fn read<F: Flash>(flash: &mut F) -> Result<Self, F::Error> {
        let mut entries = [None; 2];
        for (i, entry) in entries.iter_mut().enumerate() {
            let mut raw = Raw([0; 32]);
            flash.read(sector(i), &mut raw.0)?;
            let word = |at: usize| {
                u32::from_le_bytes([raw.0[at], raw.0[at + 1], raw.0[at + 2], raw.0[at + 3]])
            };
            let seq = word(0);
            if seq != u32::MAX && word(28) == crc(seq) {
                *entry = State::from_raw(word(24)).map(|state| Entry { seq, state });
            }
        }
        Ok(Self { entries })
    }

    /// The sector of the selected record: the usable one with the highest number.
    pub fn selected(&self) -> Option<usize> {
        let seq = |i: usize| self.entries[i].filter(|e| e.state.usable()).map(|e| e.seq);
        match (seq(0), seq(1)) {
            (None, None) => None,
            (a, b) => Some(usize::from(b > a)),
        }
    }

    /// Whether the image running from slot `running` awaits confirmation. An image that runs
    /// although another one is selected (the bootloader skipped a corrupt one) does not.
    pub fn is_pending(&self, running: usize) -> bool {
        self.selected()
            .and_then(|i| self.entries[i])
            .is_some_and(|e| e.slot() == running && matches!(e.state, State::Pending | State::New))
    }

    /// State of the last image selected in `slot`.
    pub fn state_of(&self, slot: usize) -> Option<State> {
        self.sector_of(slot)
            .and_then(|i| self.entries[i])
            .map(|e| e.state)
    }

    /// The sector of `slot`'s latest record.
    fn sector_of(&self, slot: usize) -> Option<usize> {
        (0..2)
            .filter(|&i| self.entries[i].is_some_and(|e| e.slot() == slot))
            .max_by_key(|&i| self.entries[i].map(|e| e.seq))
    }

    /// The first number above every record's that selects `slot`.
    fn next_seq(&self, slot: usize) -> u32 {
        let last = self.entries.iter().flatten().map(|e| e.seq).max();
        let seq = last.unwrap_or(0) + 1;
        seq + u32::from(
            Entry {
                seq,
                state: State::New,
            }
            .slot()
                != slot,
        )
    }
}

fn sector(i: usize) -> u32 {
    OTADATA + (i * SECTOR) as u32
}

/// Rewrites record `i`. Its number goes in last.
fn write<F: Flash>(flash: &mut F, i: usize, entry: Entry) -> Result<(), F::Error> {
    let mut raw = Raw([0xFF; 32]);
    raw.0[..4].copy_from_slice(&entry.seq.to_le_bytes());
    raw.0[24..28].copy_from_slice(&(entry.state as u32).to_le_bytes());
    raw.0[28..].copy_from_slice(&crc(entry.seq).to_le_bytes());
    flash.erase(sector(i))?;
    flash.write(sector(i) + 4, &raw.0[4..])?;
    flash.write(sector(i), &raw.0[..4])
}

/// Before the other slot is overwritten: makes sure that the running image has a confirmed
/// record, and erases the other slot's, whose image is about to go.
pub fn prepare<F: Flash>(flash: &mut F, running: usize) -> Result<(), Error<F::Error>> {
    let data = OtaData::read(flash)?;
    if data.is_pending(running) {
        return Err(Error::Unconfirmed);
    }
    let keep = match data.sector_of(running) {
        Some(i) if data.entries[i].is_some_and(|e| e.state.trusted()) => i,
        // Runs without a usable record of its own (records damaged, or its slot is the
        // bootloader's fallback): it gets one.
        other => {
            let i = other.unwrap_or_else(|| data.selected().map_or(0, |s| 1 - s));
            let seq = data.next_seq(running);
            write(
                flash,
                i,
                Entry {
                    seq,
                    state: State::Valid,
                },
            )?;
            i
        }
    };
    Ok(flash.erase(sector(1 - keep))?)
}

/// Selects the other slot, just written after [`prepare`], for the next start: as `New`, so it
/// has to be confirmed.
pub fn select_new<F: Flash>(flash: &mut F, running: usize) -> Result<(), Error<F::Error>> {
    select(flash, running, State::New)
}

/// Selects the previous image for the next start, if it was confirmed: at the host's request
/// (`confirmed` false: it has to be confirmed again) or because the running one keeps crashing
/// (`confirmed` true).
pub fn select_previous<F: Flash>(
    flash: &mut F,
    running: usize,
    confirmed: bool,
) -> Result<(), Error<F::Error>> {
    let data = OtaData::read(flash)?;
    if data.is_pending(running) {
        return Err(Error::Unconfirmed);
    }
    if !data.state_of(1 - running).is_some_and(State::trusted) {
        return Err(Error::NoPrevious);
    }
    select(
        flash,
        running,
        if confirmed { State::Valid } else { State::New },
    )
}

fn select<F: Flash>(flash: &mut F, running: usize, state: State) -> Result<(), Error<F::Error>> {
    let data = OtaData::read(flash)?;
    let keep = data.sector_of(running).ok_or(Error::Unconfirmed)?;
    let seq = data.next_seq(1 - running);
    Ok(write(flash, 1 - keep, Entry { seq, state })?)
}

/// Confirms the running image.
pub fn confirm<F: Flash>(flash: &mut F, running: usize) -> Result<(), Error<F::Error>> {
    settle(flash, running, State::Valid)
}

/// Gives up the running, unconfirmed image: the next start is the previous one's.
pub fn reject<F: Flash>(flash: &mut F, running: usize) -> Result<(), Error<F::Error>> {
    settle(flash, running, State::Invalid)
}

fn settle<F: Flash>(flash: &mut F, running: usize, state: State) -> Result<(), Error<F::Error>> {
    let data = OtaData::read(flash)?;
    let pending = data.selected().filter(|_| data.is_pending(running));
    let (i, seq) = pending
        .and_then(|i| data.entries[i].map(|e| (i, e.seq)))
        .ok_or(Error::NotPending)?;
    Ok(write(flash, i, Entry { seq, state })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::SLOTS;
    use crate::sim::{Nor, image};

    /// Good images in both slots, and these records.
    fn with(entries: [Option<(u32, State)>; 2]) -> Nor {
        let mut nor = Nor::new();
        for slot in SLOTS {
            nor.load(slot, &image("cam-p4", 1, 9000));
        }
        for (i, e) in entries.into_iter().enumerate() {
            if let Some((seq, state)) = e {
                write(&mut nor, i, Entry { seq, state }).unwrap();
            }
        }
        nor
    }

    /// Records written by ESP-IDF tools (esp-bootloader-esp-idf 0.6.0's test vectors).
    #[test]
    fn crc_is_the_bootloaders() {
        assert_eq!(crc(1).to_le_bytes(), [154, 152, 67, 71]);
        assert_eq!(crc(2).to_le_bytes(), [116, 55, 246, 85]);
        assert_eq!(crc(3).to_le_bytes(), [17, 80, 74, 237]);
    }

    #[test]
    fn corrupt_image_skipped_by_the_bootloader_is_not_confirmed_by_the_old_one() {
        let mut nor = with([Some((1, State::Valid)), Some((2, State::Pending))]);
        assert_eq!(confirm(&mut nor, 0), Err(Error::NotPending));
    }

    #[test]
    fn unconfirmed_image_cannot_overwrite_the_good_slot() {
        let mut nor = with([Some((1, State::Valid)), Some((2, State::Pending))]);
        assert_eq!(prepare(&mut nor, 1), Err(Error::Unconfirmed));
        assert_eq!(select_previous(&mut nor, 1, false), Err(Error::Unconfirmed));
    }

    #[test]
    fn one_damaged_record_does_not_stop_updates() {
        let mut nor = with([Some((1, State::Valid)), Some((2, State::Valid))]);
        nor.load(sector(0), &[0x12; 32]);
        prepare(&mut nor, 1).unwrap();
        select_new(&mut nor, 1).unwrap();
        assert_eq!(nor.boot_slot(), Some(0));
    }

    #[test]
    fn previous_image_needs_to_have_been_confirmed() {
        let mut nor = with([Some((1, State::Valid)), Some((2, State::Aborted))]);
        assert_eq!(select_previous(&mut nor, 0, false), Err(Error::NoPrevious));
        let mut nor = with([Some((1, State::Valid)), None]);
        assert_eq!(select_previous(&mut nor, 0, false), Err(Error::NoPrevious));
    }

    #[test]
    fn rejected_image_gives_way_to_the_previous_one() {
        let mut nor = with([Some((3, State::Valid)), Some((4, State::Pending))]);
        reject(&mut nor, 1).unwrap();
        assert_eq!(nor.boot_slot(), Some(0));
    }

    #[test]
    fn running_image_without_a_record_gets_one_before_the_other_goes() {
        // Both slots' records given up; the bootloader falls back to slot 0.
        let mut nor = with([Some((1, State::Aborted)), Some((2, State::Aborted))]);
        prepare(&mut nor, 0).unwrap();
        select_new(&mut nor, 0).unwrap();
        assert_eq!(nor.boot_slot(), Some(1));
        assert_eq!(nor.boot_slot(), Some(0), "not confirmed");
    }
}
