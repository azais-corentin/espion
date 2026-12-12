//! Register addresses and fixed values (datasheet V1.0, register map p.19, descriptions
//! pp.20–27). I2C: 8-bit register address, 8-bit value (p.29 Fig. 7).
//!
//! The driver reads the six sample registers, and the two status registers 0x09/0x0A, each in
//! one read that continues at the next address. `[INFERENCE]` The datasheet does not describe
//! multi-byte reads or say whether the MSB part is held until it is read; the driver assumes
//! both, as on other I2C accelerometers with this register layout. A gravity reading on the
//! board checks the first.

/// Soft reset, write only (p.20).
pub const SOFT_RESET: u8 = 0x00;
/// Bits 5 and 2, "SOFT RESET" (p.19): both set to reset.
pub const SOFT_RESET_VALUE: u8 = 0x24;
/// Part ID, read only (p.20).
pub const PART_ID: u8 = 0x01;
/// First of the six sample registers: X LSB, X MSB, Y LSB, Y MSB, Z LSB, Z MSB (p.20).
pub const ACC_X_LSB: u8 = 0x02;
/// Motion interrupt status (p.20).
pub const MOTION_INT: u8 = 0x09;
/// Tap and active interrupt source (p.21).
pub const TAP_ACTIVE_STATUS: u8 = 0x0B;
/// Full-scale range (p.21).
pub const RANGE: u8 = 0x0F;
/// Axis disables and output data rate (p.22).
pub const ODR: u8 = 0x10;
/// Power mode and low-power bandwidth (p.22).
pub const POWER_MODE: u8 = 0x11;
/// Interrupt enables: orientation, taps, active per axis (p.23).
pub const INT_SET_0: u8 = 0x16;
/// Interrupt enables: new data, freefall (p.23).
pub const INT_SET_1: u8 = 0x17;
/// INT1 mapping of the motion interrupts (p.23).
pub const INT_MAP_0: u8 = 0x19;
/// INT1 mapping of the new-data interrupt (p.24).
pub const INT_MAP_1: u8 = 0x1A;
/// INT1 output type and active level (p.24).
pub const INT_CONFIG: u8 = 0x20;
/// Interrupt latch mode and latch reset (p.24).
pub const INT_LATCH: u8 = 0x21;
/// Active duration (p.25).
pub const ACTIVE_DUR: u8 = 0x27;
/// Active threshold (p.25).
pub const ACTIVE_TH: u8 = 0x28;

/// 0x11 `LOW_POWER_BW[3:0]` (bits 4:1) at its reset value 1111 (p.19, default 0xDE). Only used
/// in low-power mode, which the driver does not offer; kept as reset left it.
pub const LOW_POWER_BW_RESET: u8 = 0b1111 << 1;
/// 0x21 RESET_INT (bit 7): clears every latched interrupt (p.24).
pub const RESET_INT: u8 = 1 << 7;
/// 0x21 `LATCH_INT[3:0]` (p.24).
pub const LATCH_INT_MASK: u8 = 0x0F;
