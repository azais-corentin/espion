//! Interrupt sources, their INT1 mapping, the active (slope) detector, the latch mode and the
//! INT1 pin (datasheet §4.5 pp.11–13, registers pp.20–25).

use core::ops::{BitAnd, BitOr, BitOrAssign};

/// A set of interrupt sources. One type for enabling ([`crate::Msa3s02::enable_interrupts`]),
/// mapping to INT1 ([`crate::Msa3s02::map_int1`]) and status
/// ([`crate::Msa3s02::int_status`]); the bit values are the crate's own, not a register's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Interrupts(u8);

impl Interrupts {
    /// No source.
    pub const NONE: Self = Self(0);
    /// New data: set when the Z sample is ready, cleared before the next one (§4.3 p.10,
    /// §4.5.4 p.13). Enable 0x17 bit 4, INT1 0x1A bit 0, status 0x0A bit 0.
    pub const NEW_DATA: Self = Self(1 << 0);
    /// Active (slope) detection (§4.5.5 p.13), configured by [`ActiveConfig`]. Enable 0x16
    /// bits 2:0 (per axis), INT1 0x19 bit 2, status 0x09 bit 2.
    pub const ACTIVE: Self = Self(1 << 1);
    /// Single tap (§4.5.6 p.14), at its reset thresholds. Enable 0x16 bit 5, INT1 0x19 bit 5,
    /// status 0x09 bit 5.
    pub const SINGLE_TAP: Self = Self(1 << 2);
    /// Double tap (§4.5.6 p.14), at its reset thresholds. Enable 0x16 bit 4, INT1 0x19 bit 4,
    /// status 0x09 bit 4.
    pub const DOUBLE_TAP: Self = Self(1 << 3);
    /// Orientation change, at its reset settings. Enable 0x16 bit 6, INT1 0x19 bit 6, status
    /// 0x09 bit 6.
    pub const ORIENT: Self = Self(1 << 4);
    /// Freefall, at its reset settings. Enable 0x17 bit 3, INT1 0x19 bit 0, status 0x09 bit 0.
    pub const FREEFALL: Self = Self(1 << 5);
    /// Every source.
    pub const ALL: Self = Self(0x3F);

    /// Whether every source of `other` is in `self`.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether `self` holds no source.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    const fn bit(self, source: Self, at: u8) -> u8 {
        if self.contains(source) { 1 << at } else { 0 }
    }

    /// Register 0x16 without the active axis bits (p.23).
    pub(crate) const fn int_set_0(self) -> u8 {
        self.bit(Self::ORIENT, 6) | self.bit(Self::SINGLE_TAP, 5) | self.bit(Self::DOUBLE_TAP, 4)
    }

    /// Register 0x17 (p.23).
    pub(crate) const fn int_set_1(self) -> u8 {
        self.bit(Self::NEW_DATA, 4) | self.bit(Self::FREEFALL, 3)
    }

    /// Register 0x19 (p.23).
    pub(crate) const fn int_map_0(self) -> u8 {
        self.bit(Self::ORIENT, 6)
            | self.bit(Self::SINGLE_TAP, 5)
            | self.bit(Self::DOUBLE_TAP, 4)
            | self.bit(Self::ACTIVE, 2)
            | self.bit(Self::FREEFALL, 0)
    }

    /// Register 0x1A (p.24).
    pub(crate) const fn int_map_1(self) -> u8 {
        self.bit(Self::NEW_DATA, 0)
    }

    /// From registers 0x09 (motion, p.20) and 0x0A (data, p.21).
    pub(crate) const fn from_status(motion: u8, data: u8) -> Self {
        let mut bits = 0;
        if data & 1 != 0 {
            bits |= Self::NEW_DATA.0;
        }
        if motion & (1 << 2) != 0 {
            bits |= Self::ACTIVE.0;
        }
        if motion & (1 << 5) != 0 {
            bits |= Self::SINGLE_TAP.0;
        }
        if motion & (1 << 4) != 0 {
            bits |= Self::DOUBLE_TAP.0;
        }
        if motion & (1 << 6) != 0 {
            bits |= Self::ORIENT.0;
        }
        if motion & 1 != 0 {
            bits |= Self::FREEFALL.0;
        }
        Self(bits)
    }
}

impl BitOr for Interrupts {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Interrupts {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Interrupts {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

/// A set of sensor axes (§8.2 p.32: X and Y in the package plane, Z out of its top).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Axes(u8);

impl Axes {
    /// No axis.
    pub const NONE: Self = Self(0);
    /// X.
    pub const X: Self = Self(1 << 0);
    /// Y.
    pub const Y: Self = Self(1 << 1);
    /// Z.
    pub const Z: Self = Self(1 << 2);
    /// X, Y and Z.
    pub const ALL: Self = Self(0b111);

    /// Whether every axis of `other` is in `self`.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether `self` holds no axis.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Register 0x16 ACTIVE_INT_EN_Z/Y/X, bits 2/1/0 (p.23): the same order as `self`.
    pub(crate) const fn active_enable(self) -> u8 {
        self.0
    }
}

impl BitOr for Axes {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// How many consecutive slopes above the threshold raise the active interrupt, and below it
/// clear it: register 0x27 `ACTIVE_DUR[1:0]` + 1 (§4.5.5 p.13). Successive samples of the slope
/// are 1 ms apart, so this is also the time in ms (p.25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActiveDuration {
    /// 1 slope, 1 ms (00). The reset value.
    Ms1,
    /// 2 slopes, 2 ms (01).
    Ms2,
    /// 3 slopes, 3 ms (10).
    Ms3,
    /// 4 slopes, 4 ms (11).
    Ms4,
}

impl ActiveDuration {
    /// `ACTIVE_DUR[1:0]`.
    pub const fn bits(self) -> u8 {
        match self {
            Self::Ms1 => 0b00,
            Self::Ms2 => 0b01,
            Self::Ms3 => 0b10,
            Self::Ms4 => 0b11,
        }
    }
}

/// The active (slope) detector (§4.5.5 p.13): the interrupt is raised when the slope, the
/// absolute difference between successive samples, exceeds `threshold` on any enabled axis
/// `duration` times in a row. The axes are chosen when the interrupt is enabled
/// ([`crate::Msa3s02::enable_interrupts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActiveConfig {
    /// Register 0x28, in steps of 4 sample LSB (3.91 mg at ±2 g; [`crate::Range::active_threshold`]
    /// converts from mg). The step scales with the range. Reset value 0x0A.
    pub threshold: u8,
    /// Register 0x27.
    pub duration: ActiveDuration,
}

/// The axis and sign that raised the active interrupt first: register 0x0B bits 3:0 (p.21).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActiveSource {
    /// ACTIVE_FIRST_X/Y/Z (bits 2/1/0). `[INFERENCE]` A set bit names the axis: the datasheet
    /// describes each bit as "active interrupt triggered by x axis, 1: positive, 0: negative",
    /// apparently copied from the sign bit, while §4.5.5 p.13 says these bits record which
    /// axis triggered first.
    pub axes: Axes,
    /// ACTIVE_SIGN (bit 3): the slope that triggered was negative.
    pub negative: bool,
}

impl ActiveSource {
    pub(crate) const fn from_register(value: u8) -> Self {
        let mut axes = 0;
        if value & (1 << 2) != 0 {
            axes |= Axes::X.0;
        }
        if value & (1 << 1) != 0 {
            axes |= Axes::Y.0;
        }
        if value & 1 != 0 {
            axes |= Axes::Z.0;
        }
        Self {
            axes: Axes(axes),
            negative: value & (1 << 3) != 0,
        }
    }
}

/// When an interrupt clears, common to every source: register 0x21 `LATCH_INT[3:0]` (p.24,
/// §4.5.1 p.11 Table 7). Codes 1000 (non-latched) and 1111 (latched) repeat 0000 and 0111;
/// the driver writes the lower code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LatchMode {
    /// Status and pin follow the condition (0000). The reset value. New data and orientation
    /// clear after a fixed time instead (p.12).
    NonLatched,
    /// Held 250 µs (1001).
    Temporary250us,
    /// Held 500 µs (1010).
    Temporary500us,
    /// Held 1 ms (1011).
    Temporary1ms,
    /// Held 12.5 ms (1100).
    Temporary12_5ms,
    /// Held 25 ms (1101).
    Temporary25ms,
    /// Held 50 ms (1110).
    Temporary50ms,
    /// Held 250 ms (0001).
    Temporary250ms,
    /// Held 500 ms (0010).
    Temporary500ms,
    /// Held 1 s (0011).
    Temporary1s,
    /// Held 2 s (0100).
    Temporary2s,
    /// Held 4 s (0101).
    Temporary4s,
    /// Held 8 s (0110).
    Temporary8s,
    /// Held until [`crate::Msa3s02::reset_latched`] (0111).
    Latched,
}

impl LatchMode {
    /// `LATCH_INT[3:0]`.
    pub const fn bits(self) -> u8 {
        match self {
            Self::NonLatched => 0b0000,
            Self::Temporary250ms => 0b0001,
            Self::Temporary500ms => 0b0010,
            Self::Temporary1s => 0b0011,
            Self::Temporary2s => 0b0100,
            Self::Temporary4s => 0b0101,
            Self::Temporary8s => 0b0110,
            Self::Latched => 0b0111,
            Self::Temporary250us => 0b1001,
            Self::Temporary500us => 0b1010,
            Self::Temporary1ms => 0b1011,
            Self::Temporary12_5ms => 0b1100,
            Self::Temporary25ms => 0b1101,
            Self::Temporary50ms => 0b1110,
        }
    }
}

/// Active level of INT1: register 0x20 INT1_LVL, bit 0 (p.24).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Int1Level {
    /// Active low (0). The reset value.
    ActiveLow,
    /// Active high (1).
    ActiveHigh,
}

/// Output stage of INT1: register 0x20 INT1_OD, bit 1 (p.24).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Int1Output {
    /// Push-pull (0). The reset value.
    PushPull,
    /// Open drain (1): needs a pull-up.
    OpenDrain,
}
