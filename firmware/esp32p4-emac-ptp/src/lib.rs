//! The IEEE 1588 system time of the ESP32-P4's Ethernet MAC (a Synopsys DWC GMAC): its
//! reference clock, the fine update through the addend, steps, the PPS output and the
//! timestamps the DMA writes into the 32-byte (enhanced) descriptors.
//!
//! The registers sit at the EMAC MAC base + 0x700. The `esp32p4` 0.3 PAC has no block for
//! them (only `EMAC_MAC` and `EMAC_DMA`), so [`Clock`] reaches them through raw pointers at
//! the offsets of ESP-IDF's register struct (`components/soc/esp32p4/register/hw_ver3/soc/
//! emac_ptp_struct.h`, master of 2026-12-01). The TRM (chapter 55) documents the time
//! registers but not the PPS control, the flexible-PPS interval and width or the auxiliary
//! snapshot fields; their meaning here follows the DWC GMAC's (`[INFERENCE]` where it does).
//!
//! # Time format
//!
//! The clock counts seconds (48 bits) and sub-seconds (31 bits). [`Rollover::Digital`] counts
//! the sub-seconds in nanoseconds (they roll over at 10⁹); [`Rollover::Binary`] in units of
//! 2⁻³¹ s (about 0.466 ns), rolling over at 2³¹. [`Timestamp`] is always seconds and
//! nanoseconds; [`Rollover::sub_to_nanos`] and [`Rollover::nanos_to_sub`] convert.
//!
//! # Fine update
//!
//! Every cycle of the reference clock ([`Source`]) adds the addend to a 32-bit accumulator;
//! each carry out of it adds the sub-second increment to the time. So the time advances at
//! `increment × addend / 2³² per reference period`, and the nominal addend is
//! `2³² × period / increment`. The increment must be longer than the period (the addend is
//! below 2³²), and the addend needs room above its nominal value to speed the clock up:
//! [`Config::new`] takes the shortest increment that leaves [`MIN_HEADROOM_PPM`].
//!
//! Everything that touches registers exists for `target_arch = "riscv32"` only; the
//! arithmetic builds and tests on the host.

#![no_std]

#[cfg(target_arch = "riscv32")]
mod clock;
#[cfg(all(target_arch = "riscv32", feature = "statime"))]
mod statime_clock;

#[cfg(target_arch = "riscv32")]
pub use clock::{Clock, Reader, regs};

use core::fmt;

/// Nanoseconds in a second.
pub const NANOS_PER_SEC: u32 = 1_000_000_000;

/// Room left above the nominal addend for speeding the clock up, at least, in ppm of the
/// nominal rate: 3 %, far above the crystal's tolerance and any rate statime asks for.
pub const MIN_HEADROOM_PPM: u64 = 30_000;

/// Largest nominal addend [`Config::new`] accepts: `2³² / (1 + MIN_HEADROOM_PPM × 10⁻⁶)`.
pub const MAX_NOMINAL_ADDEND: u32 =
    ((1u64 << 32) * 1_000_000 / (1_000_000 + MIN_HEADROOM_PPM)) as u32;

/// The PTP reference clock (`HP_SYS_CLKRST.PERI_CLK_CTRL01.EMAC_PTP_REF_CLK_SRC_SEL`, ESP-IDF
/// `emac_ll_clock_enable_ptp`). Both come from the 40 MHz crystal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The 40 MHz crystal: 25 ns (select 0). ESP-IDF's default.
    Xtal,
    /// PLL_F80M, 80 MHz: 12.5 ns (select 1).
    PllF80m,
}

impl Source {
    /// Period of the reference clock, ps.
    pub const fn period_ps(self) -> u64 {
        match self {
            Self::Xtal => 25_000,
            Self::PllF80m => 12_500,
        }
    }
}

/// How the sub-second counter rolls over (`TSCTRLSSR`, timestamp control bit 9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rollover {
    /// Nanoseconds, rolling over at 10⁹ (`TSCTRLSSR` = 1).
    Digital,
    /// Units of 2⁻³¹ s, rolling over at 2³¹ (`TSCTRLSSR` = 0). ESP-IDF's default.
    Binary,
}

impl Rollover {
    /// Nanoseconds of the sub-second value `sub` (rounded down: in binary, less than 0.47 ns
    /// short). `sub` is below one second in this rollover's units.
    pub const fn sub_to_nanos(self, sub: u32) -> u32 {
        match self {
            Self::Digital => sub,
            Self::Binary => ((sub as u64 * NANOS_PER_SEC as u64) >> 31) as u32,
        }
    }

    /// The sub-second value of `nanos` (below 10⁹), rounded down.
    pub const fn nanos_to_sub(self, nanos: u32) -> u32 {
        match self {
            Self::Digital => nanos,
            Self::Binary => (((nanos as u64) << 31) / NANOS_PER_SEC as u64) as u32,
        }
    }

    /// Length of `increment` sub-second units, in femtoseconds (rounded down in binary).
    pub const fn increment_fs(self, increment: u8) -> u64 {
        match self {
            Self::Digital => increment as u64 * 1_000_000,
            Self::Binary => (increment as u64 * 1_000_000_000_000_000) >> 31,
        }
    }
}

/// Which received frames get a timestamp (timestamp control bits 8 and 10 to 18).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snapshot {
    /// Every received frame (`TSENALL`).
    All,
    /// PTPv2 frames over UDP/IPv4, UDP/IPv6 and Ethernet only, as the DWC GMAC's filter selects
    /// them: `SNAPTYPSEL` (0..=3), `TSEVNTENA` (event messages only) and `TSMSTRENA` (the
    /// messages a master receives) as given. [INFERENCE: the meaning of each combination is the
    /// DWC GMAC databook's table; the TRM does not give it.]
    Filter {
        /// `SNAPTYPSEL`, 0..=3.
        snap_type: u8,
        /// `TSEVNTENA`.
        events_only: bool,
        /// `TSMSTRENA`.
        master: bool,
    },
}

/// How the clock runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Reference clock.
    pub source: Source,
    /// Sub-second format.
    pub rollover: Rollover,
    /// Sub-second increment (`SSINC`, 8 bits), in the rollover's units.
    pub increment: u8,
    /// Which received frames get a timestamp.
    pub snapshot: Snapshot,
}

impl Config {
    /// `source` and `rollover` with the shortest increment that leaves [`MIN_HEADROOM_PPM`]
    /// above the nominal addend (13 ns from PLL_F80M and 26 ns from the crystal in digital
    /// rollover; 28 and 56 units, 13.04 and 26.08 ns, in binary), timestamps on every frame.
    pub const fn new(source: Source, rollover: Rollover) -> Self {
        let mut increment = 1u8;
        while match addend_for(source, rollover, increment) {
            Some(a) => a > MAX_NOMINAL_ADDEND,
            None => true,
        } {
            increment += 1;
        }
        Self {
            source,
            rollover,
            increment,
            snapshot: Snapshot::All,
        }
    }

    /// The same with another increment (for example ESP-IDF's 40 ns from the crystal).
    pub const fn with_increment(self, increment: u8) -> Self {
        Self { increment, ..self }
    }

    /// The same with another snapshot filter.
    pub const fn with_snapshot(self, snapshot: Snapshot) -> Self {
        Self { snapshot, ..self }
    }

    /// The nominal addend: `2³² × period / increment`, rounded; `None` if the increment is not
    /// longer than the reference period (the addend would not fit 32 bits).
    pub const fn addend(&self) -> Option<u32> {
        addend_for(self.source, self.rollover, self.increment)
    }

    /// The increment in picoseconds, rounded.
    pub const fn increment_ps(&self) -> u32 {
        ((self.rollover.increment_fs(self.increment) + 500) / 1000) as u32
    }
}

/// `2³² × period / increment`, rounded; `None` when it does not fit 32 bits.
const fn addend_for(source: Source, rollover: Rollover, increment: u8) -> Option<u32> {
    if increment == 0 {
        return None;
    }
    let p = source.period_ps() as u128;
    let i = increment as u128;
    let a = match rollover {
        // 2³² × p / (i × 1000)
        Rollover::Digital => ((p << 32) + i * 500) / (i * 1000),
        // increment = i × 10¹² / 2³¹ ps, so 2³² × p / increment = p × 2⁶³ / (i × 10¹²).
        Rollover::Binary => ((p << 63) + i * 500_000_000_000) / (i * 1_000_000_000_000),
    };
    if a > u32::MAX as u128 {
        None
    } else {
        Some(a as u32)
    }
}

/// The addend that runs the clock `ppt` parts per trillion (10⁻¹²) away from the rate of
/// `nominal`: `nominal × (1 + ppt × 10⁻¹²)`, rounded; `None` outside 1..=`u32::MAX`.
pub const fn addend_at(nominal: u32, ppt: i64) -> Option<u32> {
    const T: i128 = 1_000_000_000_000;
    let num = nominal as i128 * (T + ppt as i128);
    let a = if num >= 0 {
        (num + T / 2) / T
    } else {
        (num - T / 2) / T
    };
    if a < 1 || a > u32::MAX as i128 {
        None
    } else {
        Some(a as u32)
    }
}

/// The rate of `addend` against `nominal`, in parts per trillion (rounded towards zero).
pub const fn ppt_of(nominal: u32, addend: u32) -> i64 {
    ((addend as i128 - nominal as i128) * 1_000_000_000_000 / nominal as i128) as i64
}

/// A time of the PTP clock: seconds and nanoseconds (below 10⁹).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    /// Seconds (48 bits in the clock, 32 in a descriptor).
    pub secs: u64,
    /// Nanoseconds, below 10⁹.
    pub nanos: u32,
}

impl Timestamp {
    /// The time `nanos` ns after zero.
    pub const fn from_nanos(nanos: u64) -> Self {
        Self {
            secs: nanos / NANOS_PER_SEC as u64,
            nanos: (nanos % NANOS_PER_SEC as u64) as u32,
        }
    }

    /// Nanoseconds since zero (saturating).
    pub const fn as_nanos(self) -> u64 {
        self.secs
            .saturating_mul(NANOS_PER_SEC as u64)
            .saturating_add(self.nanos as u64)
    }

    /// A descriptor's timestamp words (`TDES6`/`RDES6` the sub-seconds, `TDES7`/`RDES7` the
    /// low 32 bits of the seconds) in `rollover`.
    pub const fn from_descriptor(rollover: Rollover, low: u32, high: u32) -> Self {
        Self {
            secs: high as u64,
            nanos: rollover.sub_to_nanos(low & 0x7fff_ffff),
        }
    }

    /// `self − earlier` in nanoseconds (negative if `earlier` is later).
    pub const fn nanos_since(self, earlier: Self) -> i64 {
        (self.secs as i64 - earlier.secs as i64) * NANOS_PER_SEC as i64
            + (self.nanos as i64 - earlier.nanos as i64)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:09}", self.secs, self.nanos)
    }
}

/// Why a clock operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The configuration's increment is not longer than the reference period.
    Increment,
    /// The requested rate needs an addend outside 32 bits.
    Rate,
    /// A self-clearing command bit (`TSINIT`, `TSUPDT`, `TSADDREG`) or the target-time busy
    /// flag did not clear.
    Timeout,
    /// A value out of its range (a PPS control above 15, a zero interval or width, an offset
    /// beyond the clock's 48-bit seconds).
    Range,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Increment => "increment not longer than the reference period",
            Self::Rate => "rate outside the addend's range",
            Self::Timeout => "command bit did not clear",
            Self::Range => "value out of range",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortest_increments() {
        let c = |s, r| Config::new(s, r);
        assert_eq!(c(Source::PllF80m, Rollover::Digital).increment, 13);
        assert_eq!(c(Source::Xtal, Rollover::Digital).increment, 26);
        assert_eq!(c(Source::PllF80m, Rollover::Binary).increment, 28);
        assert_eq!(c(Source::Xtal, Rollover::Binary).increment, 56);
        for s in [Source::Xtal, Source::PllF80m] {
            for r in [Rollover::Digital, Rollover::Binary] {
                let cfg = c(s, r);
                let a = cfg.addend().unwrap();
                assert!(a <= MAX_NOMINAL_ADDEND);
                // One unit shorter would leave less headroom, or not fit.
                let shorter = cfg.with_increment(cfg.increment - 1).addend();
                assert!(shorter.is_none_or(|a| a > MAX_NOMINAL_ADDEND));
            }
        }
    }

    #[test]
    fn addend_values() {
        // ESP-IDF's default: 25 ns source, 40 ns increment -> 0.625 x 2^32.
        let idf = Config::new(Source::Xtal, Rollover::Digital).with_increment(40);
        assert_eq!(idf.addend(), Some(2_684_354_560));
        // 12.5 / 13 x 2^32 = 4 129 776 246.15...
        let pll = Config::new(Source::PllF80m, Rollover::Digital);
        assert_eq!(pll.addend(), Some(4_129_776_246));
        assert_eq!(pll.increment_ps(), 13_000);
        // Binary: 28 units = 13.0385 ns; 12.5 / 13.0385 x 2^32 = 4 117 576 802.2
        let bin = Config::new(Source::PllF80m, Rollover::Binary);
        assert_eq!(bin.increment_ps(), 13_039);
        let a = bin.addend().unwrap() as f64;
        let expect = 12.5 / (28.0 * 1e9 / 2f64.powi(31)) * 2f64.powi(32);
        assert!((a - expect).abs() <= 0.5, "{a} vs {expect}");
        // The increment equal to the period: does not fit.
        assert_eq!(pll.with_increment(12).addend(), None);
        assert_eq!(pll.with_increment(0).addend(), None);
    }

    #[test]
    fn binary_conversions() {
        let b = Rollover::Binary;
        assert_eq!(b.sub_to_nanos(0), 0);
        assert_eq!(b.sub_to_nanos((1 << 31) - 1), 999_999_999);
        assert_eq!(b.sub_to_nanos(1 << 30), 500_000_000);
        assert_eq!(b.nanos_to_sub(0), 0);
        assert_eq!(b.nanos_to_sub(500_000_000), 1 << 30);
        assert_eq!(b.nanos_to_sub(999_999_999), (1 << 31) - 3);
        // Round trip within one unit (0.47 ns).
        for ns in [1, 7, 123_456_789, 999_999_999] {
            let back = b.sub_to_nanos(b.nanos_to_sub(ns));
            assert!(ns - back <= 1, "{ns} -> {back}");
        }
        let d = Rollover::Digital;
        assert_eq!(d.sub_to_nanos(999_999_999), 999_999_999);
        assert_eq!(d.nanos_to_sub(123), 123);
    }

    #[test]
    fn rates() {
        let n = 4_129_776_246;
        assert_eq!(addend_at(n, 0), Some(n));
        // +100 ppm = +10^8 ppt.
        let fast = addend_at(n, 100_000_000).unwrap();
        assert_eq!(fast, 4_130_189_224); // n x 1.0001 = 4 130 189 223.6
        assert_eq!(ppt_of(n, fast), 100_000_090);
        let slow = addend_at(n, -100_000_000).unwrap();
        assert_eq!(slow, 4_129_363_268); // n x 0.9999 = 4 129 363 268.4
        assert_eq!(addend_at(n, 100_000_000_000), None); // +10 % does not fit
        assert_eq!(addend_at(1, -1_000_000_000_000), None); // zero
    }

    #[test]
    fn timestamps() {
        let t = Timestamp::from_nanos(3_000_000_007);
        assert_eq!(t, Timestamp { secs: 3, nanos: 7 });
        assert_eq!(t.as_nanos(), 3_000_000_007);
        let u = Timestamp {
            secs: 2,
            nanos: 999_999_990,
        };
        assert_eq!(t.nanos_since(u), 17);
        assert_eq!(u.nanos_since(t), -17);
        let d = Timestamp::from_descriptor(Rollover::Binary, 1 << 30, 5);
        assert_eq!(
            d,
            Timestamp {
                secs: 5,
                nanos: 500_000_000
            }
        );
        // Bit 31 of the low word is not part of the sub-seconds.
        let d = Timestamp::from_descriptor(Rollover::Digital, 0x8000_0001, 1);
        assert_eq!(d, Timestamp { secs: 1, nanos: 1 });
    }
}
