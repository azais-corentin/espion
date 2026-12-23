//! The flash layout: `firmware/cam-p4/partitions.csv` as constants, and the check that the
//! board's partition table is that one.

use crate::Flash;

/// Where the bootloader starts.
pub const BOOTLOADER: u32 = 0x2000;
/// Where the partition table lies.
pub const TABLE: u32 = 0x8000;
/// The OTA data: two sectors ([`crate::otadata`]).
pub const OTADATA: u32 = 0x9000;
/// The two application slots.
pub const SLOTS: [u32; 2] = [0x1_0000, 0x41_0000];
/// Bytes of a slot.
pub const SLOT_SIZE: u32 = 0x40_0000;

/// Type, subtype, offset and size of each partition, in the table's order.
const PARTITIONS: [(u8, u8, u32, u32); 3] = [
    (0x01, 0x00, OTADATA, 0x2000),
    (0x00, 0x10, SLOTS[0], SLOT_SIZE),
    (0x00, 0x11, SLOTS[1], SLOT_SIZE),
];

/// The slot whose partition holds the flash address `at`.
pub fn slot_at(at: u32) -> Option<usize> {
    SLOTS.iter().position(|&s| (s..s + SLOT_SIZE).contains(&at))
}

/// Whether the board's partition table is the one updates need.
pub fn table_matches<F: Flash>(flash: &mut F) -> Result<bool, F::Error> {
    #[repr(align(4))]
    struct Raw([u8; 32 * (PARTITIONS.len() + 1)]);
    let mut raw = Raw([0; _]);
    flash.read(TABLE, &mut raw.0)?;
    let (entries, _) = raw.0.as_chunks::<32>();
    let word =
        |e: &[u8; 32], at: usize| u32::from_le_bytes([e[at], e[at + 1], e[at + 2], e[at + 3]]);
    let same = PARTITIONS
        .iter()
        .zip(entries)
        .all(|(p, e)| e[..2] == [0xAA, 0x50] && *p == (e[2], e[3], word(e, 4), word(e, 8)));
    // The table's checksum entry follows: no further partition.
    Ok(same && entries[PARTITIONS.len()][..2] == [0xEB, 0xEB])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Nor;
    use std::vec::Vec;

    /// The table espflash builds from partitions.csv, without its checksum.
    fn table() -> Vec<u8> {
        let csv = include_str!("../../cam-p4/partitions.csv");
        let mut out = Vec::new();
        for line in csv.lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<_> = line.split(',').map(str::trim).collect();
            let hex = |s: &str| u32::from_str_radix(s.strip_prefix("0x").unwrap(), 16).unwrap();
            let (kind, sub) = match (f[1], f[2]) {
                ("data", "ota") => (1, 0),
                ("app", "ota_0") => (0, 0x10),
                ("app", "ota_1") => (0, 0x11),
                other => panic!("{other:?}"),
            };
            out.extend([0xAA, 0x50, kind, sub]);
            out.extend(hex(f[3]).to_le_bytes());
            out.extend(hex(f[4]).to_le_bytes());
            let mut label = [0u8; 20];
            label[..f[0].len()].copy_from_slice(f[0].as_bytes());
            out.extend(label);
        }
        out.extend([0xEB, 0xEB]);
        out.resize(crate::SECTOR, 0xFF);
        out
    }

    #[test]
    fn partitions_csv_is_the_expected_layout() {
        let mut nor = Nor::new();
        nor.load(TABLE, &table());
        assert_eq!(table_matches(&mut nor), Ok(true));
    }

    #[test]
    fn espflash_default_table_is_refused() {
        let mut nor = Nor::new();
        let mut t = table();
        t[3] = 0x02; // nvs where otadata is expected
        nor.load(TABLE, &t);
        assert_eq!(table_matches(&mut nor), Ok(false));
    }

    #[test]
    fn an_extra_partition_is_refused() {
        let mut nor = Nor::new();
        let mut t = table();
        t[96..98].copy_from_slice(&[0xAA, 0x50]);
        nor.load(TABLE, &t);
        assert_eq!(table_matches(&mut nor), Ok(false));
    }

    #[test]
    fn slot_at_covers_both_slots_and_nothing_else() {
        assert_eq!(slot_at(0x1_0000), Some(0));
        assert_eq!(slot_at(0x40_FFFF), Some(0));
        assert_eq!(slot_at(0x41_0000), Some(1));
        assert_eq!(slot_at(0x81_0000), None);
        assert_eq!(slot_at(0x9000), None);
    }
}
