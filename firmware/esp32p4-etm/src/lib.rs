//! The ESP32-P4's Event Task Matrix (ETM) for timing measurements: SOC_ETM channels, GPIO ETM
//! events and tasks, a TIMG1 timer as capture timer and a SYSTIMER comparator as event source.
//!
//! esp-hal 1.2.2 has no ETM support for the P4 (`etm_driver_supported` is off for it), so this
//! crate drives the registers through the `esp32p4` 0.3 PAC, following the TRM v1.0 (chapters
//! 11.17, 15, 17, 18) and ESP-IDF master `c5e77756` (2026-11-30): `etm_ll.h`,
//! `gpio_etm_ll.h`, `timer_ll.h`, `timg_ll.h`, `systimer_ll.h`, `soc_etm_source.h` and the
//! hw_ver3 register structs (Apache-2.0). No esp-hal, no esp-rtos, no critical section, no
//! heap.
//!
//! # Pieces
//!
//! - [`ids`]: the event and task IDs (from `soc_etm_source.h`) and the functions that compute
//!   them per channel, timer or comparator.
//! - [`Etm`]: clocks and resets the SOC_ETM; its [`Channel`]s (50) map one event to one task;
//!   the event and task status bits show what fired.
//! - [`GpioEvent`]: GPIO ETM event channel (8) on a pad and edge; [`GpioTask`]: a pad under a
//!   GPIO ETM task channel (8) for set, clear or toggle; [`pad_input`]: the pad's input enable
//!   the event needs.
//! - [`CaptureTimer`]: TIMG1 timer 0 or 1 on XTAL (40 MHz) or PLL_F80M (80 MHz) with a
//!   divider of 2..=65536, free-running from 0; capture task, alarm event, alarm.
//! - [`SystimerCompare`]: a SYSTIMER comparator on unit 0 in target mode, for its ETM event;
//!   [`systimer_now`] reads unit 0 as esp-hal's `Instant` does.
//!
//! Everything that touches a register exists for `target_arch = "riscv32"` only; the IDs and
//! the tick arithmetic ([`tick_ps`], [`Divider`]) build and test on the host.
//!
//! # Example: an ETM loop on one pad
//!
//! ```ignore
//! use esp32p4_etm::*;
//!
//! // SAFETY: at start-up, nothing else uses these blocks or changes HP_SYS_CLKRST now.
//! let (etm, timer, toggle, edge) = unsafe {
//!     let etm = Etm::new();
//!     let timer = CaptureTimer::new(TimerIndex::T0, TimerClock::PllF80m, Divider::new(2).unwrap());
//!     // GPIO22 is an esp-hal output (Flex with output enabled).
//!     pad_input(22);
//!     let toggle = GpioTask::new(0, 22, GpioAction::Toggle);
//!     let edge = GpioEvent::new(0, 22, Edge::Any);
//!     (etm, timer, toggle, edge)
//! };
//! etm.channel(0).connect(timer.alarm_event(), toggle.task());
//! etm.channel(1).connect(edge.event(), timer.capture_task());
//! etm.channel(0).enable();
//! etm.channel(1).enable();
//! let alarm = timer.now() + 40_000; // 1 ms at 25 ns
//! timer.set_alarm(alarm);
//! timer.enable_alarm();
//! // ... after the alarm: the capture − alarm is the alarm → toggle → pad → event → capture
//! // path, in 25 ns ticks.
//! let path = timer.latched() - alarm;
//! ```
//!
//! # Ownership and concurrency
//!
//! There are no peripheral singletons (esp-hal owns the PAC's). The constructors are `unsafe`
//! and state what the caller must own and which shared registers they read-modify-write
//! without a lock (`HP_SYS_CLKRST`, `SYSTIMER_CONF`, the GPIO ETM task registers, `IO_MUX`).
//! esp-hal changes the same `HP_SYS_CLKRST` registers inside its critical section; call the
//! constructors where nothing else can change them at the same time on either core (at
//! start-up, before the other tasks and core 1 run). After set-up, the methods only touch
//! registers of the unit they belong to.
//!
//! # Not verified on the board
//!
//! GPIO events, the alarm event, the GPIO toggle task, and the timers' capture and reload tasks
//! have run on a chip (`poc-p4-stream`, `cam-p4`). The points that rest on documentation only are
//! marked `[INFERENCE]` where they are described, and listed in the README.

#![no_std]

mod clock;
pub mod ids;

#[cfg(target_arch = "riscv32")]
mod etm;
#[cfg(target_arch = "riscv32")]
mod gpio;
#[cfg(target_arch = "riscv32")]
mod regs;
#[cfg(target_arch = "riscv32")]
mod systimer;
#[cfg(target_arch = "riscv32")]
mod timg;

pub use clock::{
    Divider, PLL_F80M_HZ, SYSTIMER_BITS, SYSTIMER_HZ, SYSTIMER_MASK, SYSTIMER_TICK_PS, TIMER_BITS,
    TIMER_MASK, TimerClock, XTAL_HZ, tick_ps,
};
#[cfg(target_arch = "riscv32")]
pub use etm::{Channel, Etm};
#[cfg(target_arch = "riscv32")]
pub use gpio::{GpioEvent, GpioTask, pad_input};
#[cfg(target_arch = "riscv32")]
pub use systimer::{SystimerCompare, systimer_now};
#[cfg(target_arch = "riscv32")]
pub use timg::CaptureTimer;

/// SOC_ETM channels: 0..=49 (TRM v1.0 §15.5, `SOC_ETM_CHn_EVT_ID` n: 0-49; ESP-IDF
/// `etm_ll.h`, `ETM_LL_CHANS_PER_INST`).
pub const ETM_CHANNELS: u8 = 50;

/// GPIO ETM event channels and task channels: 8 of each (TRM v1.0 §11.17).
pub const GPIO_ETM_CHANNELS: u8 = 8;

/// HP GPIO pads: GPIO0..=GPIO54 (TRM v1.0 §11.17, `GPIO_EXT_ETM_CHx_EVENT_SEL` 0 ~ 54; the
/// PAC's `IO_MUX` has 55 pad registers).
pub const GPIO_PADS: u8 = 55;

/// Edge of a GPIO ETM event (TRM v1.0 §11.17).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edge {
    /// `GPIO_EVT_CHx_RISE_EDGE`.
    Rising,
    /// `GPIO_EVT_CHx_FALL_EDGE`.
    Falling,
    /// `GPIO_EVT_CHx_ANY_EDGE`.
    Any,
}

/// Action of a GPIO ETM task (TRM v1.0 §11.17). When several arrive at once: set, then clear,
/// then toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GpioAction {
    /// `GPIO_TASK_CHx_SET`: the pad goes high.
    Set,
    /// `GPIO_TASK_CHx_CLEAR`: the pad goes low.
    Clear,
    /// `GPIO_TASK_CHx_TOGGLE`: the pad changes level.
    Toggle,
}

/// A timer group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimerGroup {
    /// TIMG0 (esp-rtos's timer 0 in this firmware: leave it alone).
    Tg0 = 0,
    /// TIMG1.
    Tg1 = 1,
}

/// A timer of a timer group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimerIndex {
    /// Timer 0.
    T0 = 0,
    /// Timer 1.
    T1 = 1,
}

/// The ETM tasks of a TIMG timer (TRM v1.0 §18.3.5; ESP-IDF `timer_ll.h`,
/// `TIMER_LL_ETM_TASK_TABLE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimerTask {
    /// `TGn_TASK_CNT_START_TIMERx`: sets `EN`.
    Start,
    /// `TGn_TASK_ALARM_START_TIMERx`: sets `ALARM_EN` (re-arms the alarm).
    AlarmStart,
    /// `TGn_TASK_CNT_STOP_TIMERx`: clears `EN`.
    Stop,
    /// `TGn_TASK_CNT_RELOAD_TIMERx`: loads the reload value into the counter.
    Reload,
    /// `TGn_TASK_CNT_CAP_TIMERx`: latches the counter into `LO` / `HI`.
    Capture,
}

/// A SYSTIMER comparator (COMP0..=COMP2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Comparator {
    /// COMP0.
    C0 = 0,
    /// COMP1.
    C1 = 1,
    /// COMP2: the one suggested for ETM use (see [`SystimerCompare`]).
    C2 = 2,
}
