//! A TIMG1 timer as a free-running capture timer (TRM v1.0 chapter 18; ESP-IDF
//! `components/esp_hal_timg/esp32p4/include/hal/timer_ll.h` and `timg_ll.h`).
//!
//! TIMG0 is left alone: esp-rtos 0.4.0 runs on TIMG0 timer 0 (`esp_rtos::start(timg0.timer0,
//! …)` in the firmware) and esp-hal 1.2.2 keeps TIMG0 clocked. Nothing in esp-hal or esp-rtos
//! uses TIMG1's timers; esp-hal 1.2.2 turns TIMG1's bus clock off at start-up
//! (`system::disable_peripherals`, TIMG1 is not in `KEEP_ENABLED`) after nothing else has used
//! it, and disables its watchdog in `esp_hal::init`.

use crate::ids::{self, EventId, TaskId};
use crate::regs::{clkrst, timg1};
use crate::{Divider, TIMER_MASK, TimerClock, TimerGroup, TimerIndex, TimerTask, tick_ps};

/// TIMG1 timer 0 or 1, counting up from 0 on its own clock, for ETM captures and alarms.
///
/// Set up by [`CaptureTimer::new`]: no auto-reload, no interrupt, alarm off. The counter is 54
/// bits wide ([`TIMER_MASK`]) and wraps to 0; at 25 ns per tick that is 14 years.
///
/// The ETM capture task (`TG1_TASK_CNT_CAP_TIMERx`, [`CaptureTimer::capture_task`]) latches
/// the counter into `TIMG_TxLO_REG` / `TIMG_TxHI_REG`, the same latch a software update fills
/// (TRM v1.0 §18.3.5: "it will update the current counter value to the TIMG_T0LO_REG and
/// TIMG_T0HI_REG registers"; ESP-IDF's `gptimer_get_captured_count` reads them without an
/// update). There is one latch per timer: [`CaptureTimer::now`] overwrites the last capture,
/// and a capture landing between `now`'s update and its read replaces the value `now` returns.
#[derive(Debug)]
pub struct CaptureTimer {
    timer: TimerIndex,
    clock: TimerClock,
    divider: Divider,
}

impl CaptureTimer {
    /// Clocks TIMG1, sets timer `timer` up and starts it from 0.
    ///
    /// `HP_SYS_CLKRST`:
    /// 1. `SOC_CLK_CTRL2_REG.TIMERGRP1_APB_CLK_EN` (bit 22) = 1: TIMG1's register (bus) clock
    ///    (ESP-IDF `_timg_ll_enable_bus_clock`).
    /// 2. `HP_RST_EN1_REG.RST_EN_TIMERGRP1` (bit 7) = 0: out of reset, **without a reset
    ///    pulse**. A reset of TIMG1 would reset its other timer and its watchdog and turn the
    ///    watchdog's flash-boot protection back on (ESP-IDF `_timg_ll_reset_register` notes it
    ///    and clears `WDT_FLASHBOOT_MOD_EN` after the pulse); this crate never touches the
    ///    watchdog. Every timer register this timer uses is written below instead.
    /// 3. For [`TimerClock::PllF80m`]: `REF_CLK_CTRL2_REG.REF_80M_CLK_EN` (bit 4) = 1, the
    ///    PLL_F80M gate (reset value 1; ESP-IDF's `esp_clk_tree.c` gates it at start-up and
    ///    ungates it per user; esp-hal 1.2.2 never gates it).
    /// 4. `PERI_CLK_CTRL21_REG.TIMERGRP1_Tx_SRC_SEL` (timer 0: bits 20..=21, timer 1: bits
    ///    23..=24) = [`TimerClock::src_sel`] and `TIMERGRP1_Tx_CLK_EN` (bit 22 / bit 25) = 1:
    ///    the timer's function clock (TRM v1.0 §18.3.1; ESP-IDF `timer_ll_set_clock_source`,
    ///    `_timer_ll_enable_clock`). TIMG0's fields are in `PERI_CLK_CTRL20_REG`, not touched.
    ///
    /// TIMG1:
    /// 5. `TIMG_REGCLK_REG.ETM_EN` (bit 28) = 1: the group's ETM events and tasks (TRM v1.0
    ///    §18.3.5: none takes effect until it is set; reset value 1).
    /// 6. `TIMG_TxCONFIG_REG`: `EN` and `ALARM_EN` cleared; then `INCREASE` = 1,
    ///    `AUTORELOAD` = 0, `DIVIDER` = [`Divider::field`]; then `DIVCNT_RST` = 1 (TRM v1.0
    ///    §18.3.1: the divider is changed with the timer disabled, followed by `DIVCNT_RST`;
    ///    ESP-IDF `timer_ll_set_clock_prescale`).
    /// 7. `TIMG_INT_ENA_TIMERS_REG.Tx_INT_ENA` = 0, `TIMG_INT_CLR_TIMERS_REG.Tx_INT_CLR` = 1.
    /// 8. Reload value 0 (`TIMG_TxLOADLO_REG`, `_LOADHI_REG`) loaded (`TIMG_TxLOAD_REG`), then
    ///    `EN` = 1. The alarm value is not set: set it before enabling the alarm.
    ///
    /// The PAC's `TIMG_TxCONFIG_REG.USE_XTAL` (bit 9) is reserved in ESP-IDF's hw_ver3
    /// `timer_group_struct.h` and stays at its reset value 0.
    ///
    /// # Safety
    ///
    /// - The caller owns TIMG1 timer `timer` (nothing else configures it or its interrupt).
    /// - The `HP_SYS_CLKRST` registers above and TIMG1's `REGCLK` and interrupt registers are
    ///   read-modify-written without a lock; they hold other peripherals' gates and sources (and
    ///   TIMG1's other timer). Call this where no other change to them can run at the same
    ///   time, on either core (see [`Etm::new`](crate::Etm::new)).
    pub unsafe fn new(timer: TimerIndex, clock: TimerClock, divider: Divider) -> Self {
        let c = clkrst();
        c.soc_clk_ctrl2()
            .modify(|_, w| w.timergrp1_apb_clk_en().set_bit());
        c.hp_rst_en1()
            .modify(|_, w| w.rst_en_timergrp1().clear_bit());
        if clock == TimerClock::PllF80m {
            c.ref_clk_ctrl2()
                .modify(|_, w| w.ref_80m_clk_en().set_bit());
        }
        let sel = clock.src_sel();
        c.peri_clk_ctrl21().modify(|_, w| match timer {
            // SAFETY: `sel` is 0 or 2, values of the 2-bit field (TRM v1.0 §18.3.1).
            TimerIndex::T0 => unsafe { w.timergrp1_t0_src_sel().bits(sel) }
                .timergrp1_t0_clk_en()
                .set_bit(),
            // SAFETY: as above.
            TimerIndex::T1 => unsafe { w.timergrp1_t1_src_sel().bits(sel) }
                .timergrp1_t1_clk_en()
                .set_bit(),
        });

        let tg = timg1();
        let n = timer as u8;
        tg.regclk().modify(|_, w| w.etm_en().set_bit());
        let t = tg.t(n as usize);
        t.config()
            .modify(|_, w| w.en().clear_bit().alarm_en().clear_bit());
        t.config().modify(|_, w| {
            w.increase().set_bit();
            w.autoreload().clear_bit();
            // SAFETY: the 16-bit divider field takes every u16 (TRM v1.0 §18.3.1).
            unsafe { w.divider().bits(divider.field()) }
        });
        t.config().modify(|_, w| w.divcnt_rst().set_bit());
        tg.int_ena().modify(|_, w| w.t(n).clear_bit());
        tg.int_clr().write(|w| w.t(n).clear_bit_by_one());
        // SAFETY: 0 is a value of the 32-bit and 22-bit reload fields.
        t.loadlo().write(|w| unsafe { w.load_lo().bits(0) });
        // SAFETY: as above.
        t.loadhi().write(|w| unsafe { w.load_hi().bits(0) });
        // SAFETY: any value written triggers the reload (TRM v1.0 §18.3.4).
        t.load().write(|w| unsafe { w.load().bits(1) });
        t.config().modify(|_, w| w.en().set_bit());
        Self {
            timer,
            clock,
            divider,
        }
    }

    /// Which TIMG1 timer.
    pub const fn timer(&self) -> TimerIndex {
        self.timer
    }

    /// The function clock.
    pub const fn clock(&self) -> TimerClock {
        self.clock
    }

    /// The prescaler.
    pub const fn divider(&self) -> Divider {
        self.divider
    }

    /// One counter tick in picoseconds ([`tick_ps`]): 25 000 at PLL_F80M / 2, 50 000 at
    /// XTAL / 2.
    pub const fn tick_ps(&self) -> u32 {
        tick_ps(self.clock, self.divider)
    }

    /// The counter now: a software update of the latch (`TIMG_TxUPDATE_REG` written, then
    /// polled until the hardware clears it: TRM v1.0 §18.3.2, ESP-IDF
    /// `timer_ll_trigger_soft_capture`), then [`CaptureTimer::latched`].
    ///
    /// **Overwrites the last ETM capture**: the update and the capture task fill the same
    /// latch. Read a capture with `latched` before calling this.
    pub fn now(&self) -> u64 {
        let t = timg1().t(self.timer as usize);
        t.update().write(|w| w.update().set_bit());
        while t.update().read().update().bit_is_set() {}
        self.latched()
    }

    /// The latch as it is: the last ETM capture or software update, whichever came last
    /// (`TIMG_TxLO_REG`, `TIMG_TxHI_REG`, without an update).
    ///
    /// Reads low, high, low and retries if the low word changed, so a capture landing during
    /// the read does not tear the value.
    pub fn latched(&self) -> u64 {
        let t = timg1().t(self.timer as usize);
        let mut lo = t.lo().read().bits();
        loop {
            let hi = t.hi().read().bits();
            let lo2 = t.lo().read().bits();
            if lo2 == lo {
                return ((hi as u64) << 32 | lo as u64) & TIMER_MASK;
            }
            lo = lo2;
        }
    }

    /// Sets the alarm value (`TIMG_TxALARMHI_REG` then `_ALARMLO_REG`, as ESP-IDF's
    /// `timer_ll_set_alarm_value`); `at` is taken modulo 2^54. Does not enable the alarm.
    ///
    /// Only an `at` ahead of the counter by 1..=2^53 ticks waits for the counter: with the
    /// counter already past `at` by less than 2^53, or behind it by more than 2^53, the alarm
    /// fires as soon as it is enabled (TRM v1.0 §18.3.3, Table 18.3-1, counting up).
    pub fn set_alarm(&self, at: u64) {
        let t = timg1().t(self.timer as usize);
        let at = at & TIMER_MASK;
        // SAFETY: `at >> 32` < 2^22 fits the 22-bit field.
        t.alarmhi()
            .write(|w| unsafe { w.alarm_hi().bits((at >> 32) as u32) });
        // SAFETY: the low field takes every u32.
        t.alarmlo()
            .write(|w| unsafe { w.alarm_lo().bits(at as u32) });
    }

    /// Enables the alarm (`TIMG_TxCONFIG_REG.ALARM_EN` = 1).
    ///
    /// At the match the timer raises its ETM event ([`CaptureTimer::alarm_event`]) and the
    /// hardware **clears `ALARM_EN`**: one alarm per enable. TRM v1.0 §18.3.3: "When an alarm
    /// occurs, the TIMG_Tx_ALARM_EN field is automatically cleared and no alarm will occur
    /// again until the TIMG_Tx_ALARM_EN is set next time"; ESP-IDF's hw_ver3
    /// `timer_group_struct.h` marks the field R/W/SC. The ETM task
    /// `TG1_TASK_ALARM_START_TIMERx` ([`TimerTask::AlarmStart`]) sets it again from hardware
    /// (TRM v1.0 §18.3.5, which suggests the alarm event → alarm start loop for periodic
    /// alarms; with no auto-reload the alarm value must move on, which only software does).
    ///
    /// A read-modify-write of `TIMG_TxCONFIG_REG`: an ETM start or stop task (`EN`) landing
    /// during it can be undone. This crate's users do not route those tasks to this timer.
    pub fn enable_alarm(&self) {
        timg1()
            .t(self.timer as usize)
            .config()
            .modify(|_, w| w.alarm_en().set_bit());
    }

    /// Disables the alarm (`ALARM_EN` = 0).
    pub fn disable_alarm(&self) {
        timg1()
            .t(self.timer as usize)
            .config()
            .modify(|_, w| w.alarm_en().clear_bit());
    }

    /// Whether the alarm is enabled: `false` once it has fired (see
    /// [`CaptureTimer::enable_alarm`]).
    pub fn alarm_enabled(&self) -> bool {
        timg1()
            .t(self.timer as usize)
            .config()
            .read()
            .alarm_en()
            .bit_is_set()
    }

    /// The alarm event: `TG1_EVT_CNT_CMP_TIMERx`.
    pub const fn alarm_event(&self) -> EventId {
        ids::timg_alarm_event(TimerGroup::Tg1, self.timer)
    }

    /// The capture task: `TG1_TASK_CNT_CAP_TIMERx`.
    pub const fn capture_task(&self) -> TaskId {
        self.task(TimerTask::Capture)
    }

    /// One of this timer's ETM tasks.
    pub const fn task(&self, task: TimerTask) -> TaskId {
        ids::timg_task(TimerGroup::Tg1, self.timer, task)
    }
}
