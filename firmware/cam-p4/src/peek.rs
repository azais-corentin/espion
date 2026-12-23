//! Reading memory and registers for the host. Never writing: a write could turn on the LEDs.
//!
//! Only addresses that something answers at, and no register whose read changes something. A
//! peripheral whose clock is off may still hang the bus: the watchdog then restarts the board.

use core::ops::Range;

use espion_proto::mgmt::Refusal;

/// What may be read: internal RAM above the L2 cache, LP RAM, and the peripherals.
const ALLOWED: [Range<u32>; 5] = [
    0x4FF2_0000..0x4FFC_0000,
    0x5000_0000..0x500F_0000,
    0x5010_8000..0x5011_0000,
    0x5011_0000..0x5013_0000,
    // This image's constants and code, mapped from flash: at least one 64 KiB page.
    0x4000_0000..0x4001_0000,
];

/// Registers that change when read: FIFOs and counters cleared by a read.
const DENIED: [Range<u32>; 9] = [
    // USB Serial/JTAG's FIFO.
    0x500D_2000..0x500D_2004,
    // The UARTs' FIFOs.
    0x500C_A000..0x500C_A004,
    0x500C_B000..0x500C_B004,
    0x500C_C000..0x500C_C004,
    0x500C_D000..0x500C_D004,
    0x500C_E000..0x500C_E004,
    // The I2C controllers' FIFOs.
    0x500C_401C..0x500C_4020,
    0x500C_501C..0x500C_5020,
    // The EMAC's missed-frame counters.
    0x5009_9020..0x5009_9024,
];

/// Copies `words` words from `address` into `out`, little-endian; the bytes copied.
pub fn read(address: u32, words: u16, out: &mut [u8]) -> Result<usize, Refusal> {
    let len = usize::from(words) * 4;
    let out = out.get_mut(..len).ok_or(Refusal::Argument)?;
    if words == 0 || !address.is_multiple_of(4) {
        return Err(Refusal::Argument);
    }
    let end = address.checked_add(len as u32).ok_or(Refusal::Address)?;
    let inside = ALLOWED.iter().any(|r| r.start <= address && end <= r.end);
    if !inside || DENIED.iter().any(|r| address < r.end && r.start < end) {
        return Err(Refusal::Address);
    }
    for (i, word) in out.as_chunks_mut().0.iter_mut().enumerate() {
        // SAFETY: an aligned address in a range the chip answers at, without side effects.
        let value = unsafe { ((address as usize + 4 * i) as *const u32).read_volatile() };
        *word = value.to_le_bytes();
    }
    Ok(len)
}
