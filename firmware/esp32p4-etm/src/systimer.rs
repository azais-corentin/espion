//! A SYSTIMER comparator as an ETM event source, and unit 0's count (TRM v1.0 chapter 17;
//! ESP-IDF `components/esp_hal_systimer/esp32p4/include/hal/systimer_ll.h` and
//! `components/esp_hal_systimer/systimer_hal.c`).
//!
//! # Who uses the SYSTIMER
//!
//! - esp-hal 1.2.2's `Instant::now` (so `embassy-time` through esp-rtos, and `Delay`) reads
//!   **unit 0** (`time::implem::raw_counter` → `SystemTimer::unit_value(Unit::Unit0)`). esp-hal
//!   keeps the SYSTIMER clocked (`KEEP_ENABLED`) and never resets it.
//! - **No comparator** is used by esp-hal 1.2.2 or esp-rtos 0.4.0 in this firmware: esp-rtos
//!   takes its alarm from the timer it is started with, TIMG0 timer 0 here
//!   (`esp_rtos::start(timg0.timer0, …)` in `poc-p4-stream` and `cam-p4`); esp-hal's
//!   comparators belong to its `SystemTimer` driver (`alarm0..2`), which no firmware crate of
//!   this repo creates.
//!
//! So any comparator is free; [`Comparator::C2`] is the suggested one: esp-hal's
//! `SystemTimer::new` hands out `alarm0` first, so a later user of that driver most likely
//! takes 0. A firmware that creates esp-hal's `SystemTimer` must not use the comparator it
//! gives to its `Alarm`s here.
//!
//! The unit's configuration (`SYSTIMER_CONF_REG.TIMER_UNIT0_WORK_EN` and the stall bits) is
//! not changed.

use crate::ids::{self, EventId};
use crate::regs::systimer;
use crate::{Comparator, SYSTIMER_MASK};

/// SYSTIMER unit 0's count now, in 16 MHz ticks ([`SYSTIMER_HZ`](crate::SYSTIMER_HZ)), the
/// counter esp-hal's `Instant` reads.
///
/// As esp-hal 1.2.2's `Unit::read_count` and TRM v1.0 §17.7.1: `SYSTIMER_UNIT0_OP_REG.UPDATE`
/// = 1, poll `VALUE_VALID`, then read `UNIT0_VALUE_LO`, `_HI`, `_LO` again until the two low
/// reads agree (another context's update between the reads changes the latch). Safe to call
/// from any context and either core, like `Instant::now`: the update only refreshes the read
/// latch.
pub fn systimer_now() -> u64 {
    let st = systimer();
    st.unit_op(0).write(|w| w.update().set_bit());
    while !st.unit_op(0).read().value_valid().bit_is_set() {}
    let value = st.unit_value(0);
    let mut lo = value.lo().read().bits();
    loop {
        let hi = value.hi().read().bits();
        let lo2 = value.lo().read().bits();
        if lo2 == lo {
            return ((hi as u64) << 32 | lo as u64) & SYSTIMER_MASK;
        }
        lo = lo2;
    }
}

/// One SYSTIMER comparator in target mode on unit 0: one alarm, and its ETM event
/// `SYSTIMER_EVT_CNT_CMPx`, when unit 0 reaches the target.
///
/// TRM v1.0 §17.5.2: in target mode "only one alarm interrupt is generated"; a target the
/// counter has already passed (by less than 2^51) fires at once (Table 17.5-2; ESP-IDF
/// `SYSTIMER_LL_ALARM_MISS_COMPENSATE`). The ETM event follows the alarm when
/// `SYSTIMER_CONF_REG.ETM_EN` is set (§17.5.3). The comparator's interrupt is off until
/// [`SystimerCompare::listen`].
/// [INFERENCE: the ETM event fires once per target as the interrupt does; not seen on the
/// board yet.]
#[derive(Debug)]
pub struct SystimerCompare {
    comparator: Comparator,
}

impl SystimerCompare {
    /// Sets comparator `comparator` up, disabled:
    /// - `SYSTIMER_CONF_REG`: `ETM_EN` (bit 1) = 1 (ESP-IDF `systimer_hal_init` →
    ///   `systimer_ll_enable_etm`; esp-hal's `SystemTimer::new` sets it too), `TARGETx_WORK_EN`
    ///   (bit 24 - x) = 0. The unit bits are kept.
    /// - `SYSTIMER_TARGETx_CONF_REG`: `TIMER_UNIT_SEL` = 0 (unit 0), `PERIOD_MODE` = 0
    ///   (target mode), `PERIOD` = 0; written whole.
    /// - `SYSTIMER_INT_ENA_REG.TARGETx_INT_ENA` = 0.
    ///
    /// No clock or reset is touched: esp-hal keeps the SYSTIMER clocked
    /// (`SOC_CLK_CTRL2_REG.SYSTIMER_APB_CLK_EN`, `PERI_CLK_CTRL21_REG.SYSTIMER_CLK_EN`) for
    /// `Instant`, on XTAL_CLK (`SYSTIMER_CLK_SRC_SEL` = 0, ESP-IDF's default).
    ///
    /// # Safety
    ///
    /// - The caller owns comparator `comparator` (no esp-hal `Alarm` on it).
    /// - `SYSTIMER_CONF_REG` and `SYSTIMER_INT_ENA_REG` are read-modify-written without a lock;
    ///   esp-hal changes `CONF` only inside its `SystemTimer` driver (comparator enables,
    ///   `configure_unit`), which must not run at the same time.
    pub unsafe fn new(comparator: Comparator) -> Self {
        let st = systimer();
        let x = comparator as usize;
        st.conf().modify(|_, w| {
            w.etm_en().set_bit();
            match comparator {
                Comparator::C0 => w.target0_work_en().clear_bit(),
                Comparator::C1 => w.target1_work_en().clear_bit(),
                Comparator::C2 => w.target2_work_en().clear_bit(),
            }
        });
        st.target_conf(x).write(|w| {
            w.timer_unit_sel().clear_bit();
            w.period_mode().clear_bit();
            // SAFETY: 0 is a value of the 26-bit period field.
            unsafe { w.period().bits(0) }
        });
        st.int_ena().modify(|_, w| w.target(x as u8).clear_bit());
        Self { comparator }
    }

    /// The comparator.
    pub const fn comparator(&self) -> Comparator {
        self.comparator
    }

    /// The ETM event: `SYSTIMER_EVT_CNT_CMPx`.
    pub const fn event(&self) -> EventId {
        ids::systimer_compare_event(self.comparator)
    }

    /// Disables the comparator (`TARGETx_WORK_EN` = 0) and loads `at` (unit 0 ticks, taken
    /// modulo 2^52) as its target: `SYSTIMER_TARGETx_HI` / `_LO`, then
    /// `SYSTIMER_COMPx_LOAD_REG` = 1 to move the value into the comparator (TRM v1.0 §17.7.2
    /// steps 4 and 5). [`SystimerCompare::enable`] starts the comparison.
    pub fn set_target(&self, at: u64) {
        let st = systimer();
        let x = self.comparator as usize;
        let at = at & SYSTIMER_MASK;
        self.set_work(false);
        st.trgt(x).hi().write(|w| w.hi().set((at >> 32) as u32));
        st.trgt(x).lo().write(|w| w.lo().set(at as u32));
        st.comp_load(x).write(|w| w.load().set_bit());
    }

    /// Enables the comparator (`TARGETx_WORK_EN` = 1, TRM v1.0 §17.7.2 step 6): it fires when
    /// unit 0 reaches the target, or at once if the target has passed.
    pub fn enable(&self) {
        self.set_work(true);
    }

    /// Disables the comparator (`TARGETx_WORK_EN` = 0).
    pub fn disable(&self) {
        self.set_work(false);
    }

    /// [`SystimerCompare::set_target`] then [`SystimerCompare::enable`]: ESP-IDF's
    /// `systimer_hal_set_alarm_target` for chips with `SYSTIMER_LL_ALARM_MISS_COMPENSATE`
    /// (disable, target, load, enable).
    pub fn arm(&self, at: u64) {
        self.set_target(at);
        self.enable();
    }

    /// Enables or disables the comparator's interrupt (`SYSTIMER_INT_ENA_REG.TARGETx_INT_ENA`): an
    /// unlocked read-modify-write (see `new`). The caller binds the handler.
    pub fn listen(&self, on: bool) {
        systimer()
            .int_ena()
            .modify(|_, w| w.target(self.comparator as u8).bit(on));
    }

    /// Clears the comparator's interrupt (`SYSTIMER_INT_CLR_REG.TARGETx_INT_CLR`).
    pub fn clear_interrupt(&self) {
        systimer()
            .int_clr()
            .write(|w| w.target(self.comparator as u8).clear_bit_by_one());
    }

    /// `SYSTIMER_CONF_REG.TARGETx_WORK_EN`: an unlocked read-modify-write (see `new`).
    fn set_work(&self, on: bool) {
        systimer().conf().modify(|_, w| match self.comparator {
            Comparator::C0 => w.target0_work_en().bit(on),
            Comparator::C1 => w.target1_work_en().bit(on),
            Comparator::C2 => w.target2_work_en().bit(on),
        });
    }
}
