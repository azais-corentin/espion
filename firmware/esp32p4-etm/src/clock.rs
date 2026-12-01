//! Clock rates and tick arithmetic of the capture timer and the SYSTIMER (host-testable).

/// XTAL_CLK: the 40 MHz crystal (ESP-IDF `soc/esp32p4/include/soc/clk_tree_defs.h`,
/// `SOC_XTAL_FREQ_40M`; TRM v1.0 §17.2).
pub const XTAL_HZ: u32 = 40_000_000;

/// PLL_F80M_CLK: SPLL (480 MHz) divided by 6 (`clk_tree_defs.h`: "derived from SPLL (clock
/// gating + default divider 6), its default frequency is 80MHz"; ESP-IDF
/// `esp_hal_clock/esp32p4/include/hal/clk_tree_ll.h`, `CLK_LL_PLL_80M_FREQ_MHZ`). The SPLL
/// runs from the crystal, so this clock is locked to XTAL_CLK. [INFERENCE: the divider is the
/// reset value `HP_SYS_CLKRST_REF_80M_CLK_DIV_NUM` and nothing in esp-hal 1.2.2 changes it.]
pub const PLL_F80M_HZ: u32 = 80_000_000;

/// Width of a TIMG time-base counter, its alarm and its reload value: 54 bits (TRM v1.0
/// §18.3.2; ESP-IDF `timer_ll.h`, `TIMER_LL_COUNTER_BIT_WIDTH`).
pub const TIMER_BITS: u32 = 54;

/// The values a TIMG counter takes: `0..=TIMER_MASK`.
pub const TIMER_MASK: u64 = (1 << TIMER_BITS) - 1;

/// SYSTIMER counter rate: XTAL_CLK / 2.5 = 16 MHz (TRM v1.0 §17.4: "The average clock
/// frequency of CNT_CLK is 16 MHz … incremented by 1/16 µs on each CNT_CLK cycle"; ESP-IDF
/// `systimer_ll.h`, `SYSTIMER_LL_FIXED_DIVIDER` "fixed: 2.5"; esp-hal 1.2.2
/// `SystemTimer::ticks_per_second`, `xtal * 10 / 25`).
///
/// "Average": the counter clock alternates 2 and 3 crystal cycles (TRM v1.0 Figure 17.5-1),
/// so single ticks are 50 ns or 75 ns long and a SYSTIMER count marks an instant only to
/// within 25 ns of the 62.5 ns grid. [INFERENCE: from the figure; not measured.]
pub const SYSTIMER_HZ: u32 = 16_000_000;

/// One SYSTIMER tick (on average) in picoseconds.
pub const SYSTIMER_TICK_PS: u32 = 62_500;

/// Width of the SYSTIMER counters and comparators: 52 bits (TRM v1.0 §17.2; `systimer_ll.h`,
/// `SYSTIMER_LL_BIT_WIDTH_LO` 32 + `_HI` 20).
pub const SYSTIMER_BITS: u32 = 52;

/// The values a SYSTIMER counter takes: `0..=SYSTIMER_MASK`.
pub const SYSTIMER_MASK: u64 = (1 << SYSTIMER_BITS) - 1;

/// Function clock of a TIMG timer (`HP_SYS_CLKRST_TIMERGRPn_Tx_SRC_SEL`, TRM v1.0 §18.3.1).
///
/// RC_FAST (value 1) is left out: it is not locked to the crystal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimerClock {
    /// XTAL_CLK, 40 MHz (`SRC_SEL` 0).
    Xtal,
    /// PLL_F80M_CLK, 80 MHz (`SRC_SEL` 2).
    PllF80m,
}

impl TimerClock {
    /// The clock rate in Hz.
    pub const fn hz(self) -> u32 {
        match self {
            Self::Xtal => XTAL_HZ,
            Self::PllF80m => PLL_F80M_HZ,
        }
    }

    /// One clock cycle in picoseconds (both are whole numbers).
    pub const fn period_ps(self) -> u32 {
        match self {
            Self::Xtal => 25_000,
            Self::PllF80m => 12_500,
        }
    }

    /// The `HP_SYS_CLKRST_TIMERGRPn_Tx_SRC_SEL` value (TRM v1.0 §18.3.1; ESP-IDF `timer_ll.h`,
    /// `timer_ll_set_clock_source`: XTAL 0, RC_FAST 1, PLL_F80M 2).
    pub const fn src_sel(self) -> u8 {
        match self {
            Self::Xtal => 0,
            Self::PllF80m => 2,
        }
    }
}

/// Prescaler of a TIMG timer: the function clock is divided by 2..=65536.
///
/// `TIMG_Tx_DIVIDER` is 16 bits: 0 means 65536, 1 and 2 both mean 2, 3..=65535 mean themselves
/// (TRM v1.0 §18.3.1). ESP-IDF's `timer_ll_set_clock_prescale` asserts `2..=65536` and writes
/// 65536 as 0; so does [`Divider::field`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Divider(u32);

impl Divider {
    /// Smallest divisor.
    pub const MIN: u32 = 2;
    /// Largest divisor.
    pub const MAX: u32 = 65_536;

    /// The divisor `n`, or `None` outside `2..=65536`.
    pub const fn new(n: u32) -> Option<Self> {
        if n >= Self::MIN && n <= Self::MAX {
            Some(Self(n))
        } else {
            None
        }
    }

    /// The divisor.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The `TIMG_Tx_DIVIDER` value: the divisor, 65536 written as 0.
    pub const fn field(self) -> u16 {
        // 65536 is 0x1_0000: its low 16 bits are 0.
        self.0 as u16
    }
}

/// One capture-timer tick in picoseconds: `divider` cycles of `clock`.
///
/// At most 25 000 ps x 65 536 = 1 638 400 000 ps, so it fits a `u32`.
pub const fn tick_ps(clock: TimerClock, divider: Divider) -> u32 {
    clock.period_ps() * divider.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_match_rates() {
        for c in [TimerClock::Xtal, TimerClock::PllF80m] {
            assert_eq!(c.period_ps() as u64 * c.hz() as u64, 1_000_000_000_000);
        }
        assert_eq!(
            SYSTIMER_TICK_PS as u64 * SYSTIMER_HZ as u64,
            1_000_000_000_000
        );
        assert_eq!(SYSTIMER_HZ, XTAL_HZ * 2 / 5);
    }

    #[test]
    fn tick_ps_per_clock_and_divider() {
        let d = |n| Divider::new(n).unwrap();
        assert_eq!(tick_ps(TimerClock::PllF80m, d(2)), 25_000);
        assert_eq!(tick_ps(TimerClock::Xtal, d(2)), 50_000);
        assert_eq!(tick_ps(TimerClock::PllF80m, d(3)), 37_500);
        assert_eq!(tick_ps(TimerClock::Xtal, d(40)), 1_000_000);
        assert_eq!(tick_ps(TimerClock::PllF80m, d(80)), 1_000_000);
        assert_eq!(tick_ps(TimerClock::PllF80m, d(65_536)), 819_200_000);
        assert_eq!(tick_ps(TimerClock::Xtal, d(65_536)), 1_638_400_000);
    }

    #[test]
    fn divider_range_and_encoding() {
        assert_eq!(Divider::new(0), None);
        assert_eq!(Divider::new(1), None);
        assert_eq!(Divider::new(65_537), None);
        assert_eq!(Divider::new(2).unwrap().field(), 2);
        assert_eq!(Divider::new(3).unwrap().field(), 3);
        assert_eq!(Divider::new(65_535).unwrap().field(), 65_535);
        // 0 means 65536 (TRM v1.0 §18.3.1).
        assert_eq!(Divider::new(65_536).unwrap().field(), 0);
        assert_eq!(Divider::new(65_536).unwrap().get(), 65_536);
    }

    #[test]
    fn masks() {
        assert_eq!(TIMER_MASK, 0x3F_FFFF_FFFF_FFFF);
        assert_eq!(SYSTIMER_MASK, 0xF_FFFF_FFFF_FFFF);
    }
}
