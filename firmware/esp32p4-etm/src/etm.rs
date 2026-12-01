//! The SOC_ETM: its clocks and reset, its 50 channels and the event and task status bits.

use crate::ETM_CHANNELS;
use crate::ids::{EventId, TaskId, status_slot};
use crate::regs::{clkrst, soc_etm};

/// The SOC_ETM block, clocked and out of reset. Hands out its [`Channel`]s.
///
/// Zero-sized and `Copy`: every copy addresses the same hardware. Which part of the firmware
/// uses which channel is the caller's bookkeeping.
#[derive(Clone, Copy, Debug)]
pub struct Etm(());

impl Etm {
    /// Turns the SOC_ETM's clocks on and resets it, which disables and clears all 50 channels.
    ///
    /// Clocks: `HP_SYS_CLKRST_SOC_CLK_CTRL1_REG.ETM_SYS_CLK_EN` (bit 24) and
    /// `HP_SYS_CLKRST_SOC_CLK_CTRL3_REG.ETM_APB_CLK_EN` (bit 2); reset:
    /// `HP_SYS_CLKRST_HP_RST_EN1_REG.RST_EN_ETM` (bit 31) set, then cleared. As ESP-IDF's
    /// `etm_ll.h` (`_etm_ll_enable_bus_clock`, `etm_ll_reset_register`), called by
    /// `esp_hw_support/etm/esp_etm.c` when it acquires the group, and TRM v1.0 §15.3.6 steps 1
    /// and 6. The ETM has no function clock or clock source of its own (`etm_ll.h`); it runs
    /// in the SYS_CLK domain (TRM v1.0 §15.3.5).
    ///
    /// esp-hal 1.2.2 has no ETM driver for the P4 and its `PeripheralClockControl` has no ETM
    /// entry, so nothing in esp-hal turns these clocks off again.
    ///
    /// # Safety
    ///
    /// - Nothing else in the firmware uses the SOC_ETM: the reset drops every channel.
    /// - The three `HP_SYS_CLKRST` registers are read-modify-written without a lock. They hold
    ///   other peripherals' gates and resets (esp-hal changes them inside its critical section
    ///   when a driver is created or dropped, the other crates of this repo inside theirs).
    ///   Call this where no such change can run at the same time on either core: at start-up
    ///   before the other tasks and core 1 start, or with interrupts masked on a core whose
    ///   peer is not creating drivers.
    pub unsafe fn new() -> Self {
        let c = clkrst();
        c.soc_clk_ctrl1()
            .modify(|_, w| w.etm_sys_clk_en().set_bit());
        c.soc_clk_ctrl3()
            .modify(|_, w| w.etm_apb_clk_en().set_bit());
        c.hp_rst_en1().modify(|_, w| w.rst_en_etm().set_bit());
        c.hp_rst_en1().modify(|_, w| w.rst_en_etm().clear_bit());
        Self(())
    }

    /// ETM channel `n` (0..=49).
    ///
    /// # Panics
    ///
    /// If `n` > 49.
    pub fn channel(self, n: u8) -> Channel {
        assert!(n < ETM_CHANNELS, "ETM channel {n} out of range");
        Channel(n)
    }

    /// Whether the ETM has received `event` since its status bit was last cleared
    /// (`SOC_ETM_EVT_STk_REG`, TRM v1.0 §15.3.4). Set whether or not a channel takes the event.
    pub fn event_seen(self, event: EventId) -> bool {
        let (k, mask) = status_slot(event.raw());
        // SAFETY: `k` < 8 for every 8-bit ID; register `k` is in the block (see `evt_st`).
        unsafe { evt_st(k).read_volatile() & mask != 0 }
    }

    /// Clears the status bit of `event` (`SOC_ETM_EVT_STk_CLR_REG`, write 1 to clear).
    pub fn clear_event(self, event: EventId) {
        let (k, mask) = status_slot(event.raw());
        // SAFETY: as in `event_seen`; the clear register is the word after the status one.
        unsafe { evt_st(k).add(1).write_volatile(mask) }
    }

    /// Whether the ETM has generated `task` since its status bit was last cleared
    /// (`SOC_ETM_TASK_STk_REG`, TRM v1.0 §15.3.4).
    ///
    /// # Panics
    ///
    /// If `task` is above 224 (there are 7 task status registers; ESP-IDF's highest task ID
    /// is 207).
    pub fn task_seen(self, task: TaskId) -> bool {
        let (k, mask) = status_slot(task.raw());
        // SAFETY: `task_st` checks `k` < 7; the register is in the block.
        unsafe { task_st(k).read_volatile() & mask != 0 }
    }

    /// Clears the status bit of `task` (`SOC_ETM_TASK_STk_CLR_REG`, write 1 to clear).
    ///
    /// # Panics
    ///
    /// As [`Etm::task_seen`].
    pub fn clear_task(self, task: TaskId) {
        let (k, mask) = status_slot(task.raw());
        // SAFETY: as in `task_seen`; the clear register is the word after the status one.
        unsafe { task_st(k).add(1).write_volatile(mask) }
    }
}

/// `SOC_ETM_EVT_STk_REG`: 0x1A8 + 8k, each followed by its clear register (k = 0..=7; TRM v1.0
/// §15.4, PAC `evt_st0` .. `evt_st7_clr`). An 8-bit ID never gives k > 7.
fn evt_st(k: usize) -> *mut u32 {
    debug_assert!(k < 8);
    soc_etm().evt_st0().as_ptr().wrapping_add(2 * k)
}

/// `SOC_ETM_TASK_STk_REG`: 0x1E8 + 8k, each followed by its clear register (k = 0..=6; TRM
/// v1.0 §15.4, PAC `task_st0` .. `task_st6_clr`).
fn task_st(k: usize) -> *mut u32 {
    assert!(k < 7, "task ID above 224 has no status bit");
    soc_etm().task_st0().as_ptr().wrapping_add(2 * k)
}

/// One SOC_ETM channel: maps one event to one task while enabled (TRM v1.0 §15.3.6).
#[derive(Debug)]
pub struct Channel(u8);

impl Channel {
    /// The channel number.
    pub const fn index(&self) -> u8 {
        self.0
    }

    /// Sets the channel's event and task (`SOC_ETM_CHn_EVT_ID`, `SOC_ETM_CHn_TASK_ID`, 8 bits
    /// each; ESP-IDF `etm_ll_channel_set_event` / `_set_task`). Does not enable the channel.
    ///
    /// Re-mapping an enabled channel: [`Channel::disable`] it first (TRM v1.0 §15.3.6 step 5).
    pub fn connect(&self, event: EventId, task: TaskId) {
        let ch = soc_etm().ch(self.0 as usize);
        // SAFETY: the fields are 8 bits wide and every u8 is an allowed value (0 = none).
        ch.evt_id()
            .write(|w| unsafe { w.evt_id().bits(event.raw()) });
        // SAFETY: as above.
        ch.task_id()
            .write(|w| unsafe { w.task_id().bits(task.raw()) });
    }

    /// Enables the channel: `SOC_ETM_CH_ENA_AD0_SET` / `_AD1_SET`, one bit per channel, write 1
    /// (ESP-IDF `etm_ll_enable_channel`). Other channels are not touched.
    pub fn enable(&self) {
        let e = soc_etm();
        let n = self.0;
        if n < 32 {
            e.ch_ena_ad0_set().write(|w| w.ch_set(n).set_bit());
        } else {
            e.ch_ena_ad1_set().write(|w| w.ch_set(n - 32).set_bit());
        }
    }

    /// Disables the channel: `SOC_ETM_CH_ENA_AD0_CLR` / `_AD1_CLR`, write 1 (ESP-IDF
    /// `etm_ll_disable_channel`).
    pub fn disable(&self) {
        let e = soc_etm();
        let n = self.0;
        if n < 32 {
            e.ch_ena_ad0_clr().write(|w| w.ch_clr(n).set_bit());
        } else {
            e.ch_ena_ad1_clr().write(|w| w.ch_clr(n - 32).set_bit());
        }
    }

    /// Whether the channel is enabled (`SOC_ETM_CH_ENA_AD0` / `_AD1`).
    pub fn is_enabled(&self) -> bool {
        let e = soc_etm();
        let n = self.0;
        let bits = if n < 32 {
            e.ch_ena_ad0().read().bits() >> n
        } else {
            e.ch_ena_ad1().read().bits() >> (n - 32)
        };
        bits & 1 != 0
    }
}
