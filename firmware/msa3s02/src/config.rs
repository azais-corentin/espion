//! Measurement settings: full-scale range, output data rate, power mode.

/// Full-scale range, register 0x0F `FS[1:0]` (p.21, p.10 Table 6). The samples are 12-bit
/// two's complement at every range; the sensitivity halves with each step (p.6 Table 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Range {
    /// ±2 g, 1024 LSB/g (FS = 00). The reset value.
    G2,
    /// ±4 g, 512 LSB/g (FS = 01).
    G4,
    /// ±8 g, 256 LSB/g (FS = 10).
    G8,
    /// ±16 g, 128 LSB/g (FS = 11).
    G16,
}

impl Range {
    /// `FS[1:0]`: also log2 of the range in units of ±2 g.
    pub const fn bits(self) -> u8 {
        match self {
            Self::G2 => 0b00,
            Self::G4 => 0b01,
            Self::G8 => 0b10,
            Self::G16 => 0b11,
        }
    }

    /// Typical sensitivity at 25 °C in LSB/g (p.6 Table 3).
    pub const fn lsb_per_g(self) -> u16 {
        1024 >> self.bits()
    }

    /// A 12-bit sample in mg at the typical sensitivity, `raw x 1000 / lsb_per_g` truncated
    /// toward zero (less than 1 mg lost). The datasheet's sensitivity is typical only, with a
    /// zero-g offset of ±80 mg at ±2 g (p.6 Table 3).
    pub const fn mg(self, raw: i16) -> i32 {
        raw as i32 * (1000 << self.bits()) / 1024
    }

    /// The active threshold (register 0x28) nearest `mg`, saturating at 255. One step is
    /// 4 sample LSB (§4.5.5 p.13): 3.91 mg at ±2 g, 7.81 mg at ±4 g, 15.625 mg at ±8 g,
    /// 31.25 mg at ±16 g (p.25).
    pub const fn active_threshold(self, mg: u32) -> u8 {
        // One step is 125 / 32 mg x 2^FS.
        let step_x32 = 125u64 << self.bits();
        let steps = (mg as u64 * 32 + step_x32 / 2) / step_x32;
        if steps > u8::MAX as u64 {
            u8::MAX
        } else {
            steps as u8
        }
    }

    /// An active threshold (register 0x28) in mg, truncated toward zero.
    pub const fn active_threshold_mg(self, threshold: u8) -> u32 {
        (threshold as u32 * (125 << self.bits())) / 32
    }
}

/// Output data rate in normal mode, register 0x10 `ODR[3:0]` (p.22). The bandwidth is half the
/// rate (p.10 Table 5). 1 Hz and 1.95 Hz exist only in low-power mode, which the driver does
/// not offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Odr {
    /// 3.9 Hz (0010).
    Hz3_9,
    /// 7.81 Hz (0011).
    Hz7_81,
    /// 15.63 Hz (0100).
    Hz15_63,
    /// 31.25 Hz (0101).
    Hz31_25,
    /// 62.5 Hz (0110).
    Hz62_5,
    /// 125 Hz (0111).
    Hz125,
    /// 250 Hz (1000).
    Hz250,
    /// 500 Hz (1001).
    Hz500,
    /// 1000 Hz (1010; 1011..1111 are the same rate). The reset value is 1111.
    Hz1000,
}

impl Odr {
    /// `ODR[3:0]`.
    pub const fn bits(self) -> u8 {
        match self {
            Self::Hz3_9 => 0b0010,
            Self::Hz7_81 => 0b0011,
            Self::Hz15_63 => 0b0100,
            Self::Hz31_25 => 0b0101,
            Self::Hz62_5 => 0b0110,
            Self::Hz125 => 0b0111,
            Self::Hz250 => 0b1000,
            Self::Hz500 => 0b1001,
            Self::Hz1000 => 0b1010,
        }
    }

    /// The rate in mHz as the datasheet states it (p.22, to its 3 or 4 significant digits).
    /// The datasheet gives no tolerance of the internal oscillator.
    pub const fn millihertz(self) -> u32 {
        match self {
            Self::Hz3_9 => 3_900,
            Self::Hz7_81 => 7_810,
            Self::Hz15_63 => 15_630,
            Self::Hz31_25 => 31_250,
            Self::Hz62_5 => 62_500,
            Self::Hz125 => 125_000,
            Self::Hz250 => 250_000,
            Self::Hz500 => 500_000,
            Self::Hz1000 => 1_000_000,
        }
    }
}

/// Power mode, register 0x11 PWR_MODE (bits 7:6, p.22; §4.2 p.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PowerMode {
    /// Continuous acquisition (00), 110 µA typical (p.7 Table 4).
    Normal,
    /// No acquisition, the last samples kept, registers readable (11), 1 µA (p.7). The reset
    /// value: the sensor measures nothing until [`crate::Msa3s02::configure`] selects normal
    /// mode.
    Suspend,
}

impl PowerMode {
    /// `PWR_MODE[1:0]`.
    pub const fn bits(self) -> u8 {
        match self {
            Self::Normal => 0b00,
            Self::Suspend => 0b11,
        }
    }
}

/// What [`crate::Msa3s02::configure`] writes. The resolution is fixed: 12 bits at every
/// range (p.10 §4.3); all three axes are enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Config {
    /// Full-scale range.
    pub range: Range,
    /// Output data rate.
    pub odr: Odr,
    /// Power mode.
    pub power: PowerMode,
}
