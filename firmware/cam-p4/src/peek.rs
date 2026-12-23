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

/// What changes when read: FIFOs, counters and status bits cleared by a read. Whole blocks where
/// such registers are spread over them.
const DENIED: [Range<u32>; 16] = [
    // USB Serial/JTAG's FIFO.
    0x500D_2000..0x500D_2004,
    // The UARTs' FIFOs, the LP UART's too.
    0x500C_A000..0x500C_A004,
    0x500C_B000..0x500C_B004,
    0x500C_C000..0x500C_C004,
    0x500C_D000..0x500C_D004,
    0x500C_E000..0x500C_E004,
    0x5012_1000..0x5012_1004,
    // The I2C controllers' FIFOs, the LP one's too.
    0x500C_401C..0x500C_4020,
    0x500C_501C..0x500C_5020,
    0x5012_201C..0x5012_2020,
    // The SD host's FIFO.
    0x5008_3200..0x5008_4000,
    // The EMAC's MAC block (interrupt, timestamp and power status), and its missed-frame counters.
    0x5009_8000..0x5009_9000,
    0x5009_9020..0x5009_9024,
    // The MIPI CSI and DSI hosts (error status).
    0x5009_F000..0x500A_1000,
    // TWAI (interrupt status).
    0x500D_7000..0x500D_A000,
    // I3C (FIFOs).
    0x500D_A000..0x500D_C000,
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
