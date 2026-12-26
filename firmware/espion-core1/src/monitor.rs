//! Core 0's side: the hand-over of a strip reader, the interrupt that core 1 raises with each result,
//! and the watch over core 1 (its trap record and heartbeat). Core 0 only: everything here may log,
//! wait and use embassy-time; none of it is reachable from core 1's entry.

use core::future::poll_fn;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::Poll;

use embassy_time::{Duration, Instant, Timer};
use esp_hal::asynch::AtomicWaker;
use esp_hal::interrupt::Priority;
use esp_hal::interrupt::software::SoftwareInterrupt;
use esp_hal::peripherals::FROM_CPU_INTR2;
use esp32p4_csi::{CsiStrips, StripControl};
use log::{error, warn};

use crate::runner::{Core1, RESULT_INTERRUPT, Trap, heartbeat, step, trap};

/// Core 1 published a result since [`result_ready`] returned last, and who waits for it.
static READY: AtomicBool = AtomicBool::new(false);
static WAKER: AtomicWaker = AtomicWaker::new();

/// Lets core 1's results wake [`result_ready`] on this core. Once.
pub fn watch_results(interrupt: FROM_CPU_INTR2<'static>) {
    SoftwareInterrupt::<{ RESULT_INTERRUPT as u8 }>::new(interrupt)
        .set_interrupt_handler(result_published);
}

#[esp_hal::ram]
#[esp_hal::handler(priority = Priority::Priority1)]
fn result_published() {
    // SAFETY: the register of this crate's own interrupt; cleared before the flag is set, so that a
    // result published meanwhile raises it again.
    unsafe { &*esp32p4::HP_SYS::ptr() }
        .cpu_intr_from_cpu(RESULT_INTERRUPT)
        .write(|w| w.cpu_intr().clear_bit());
    READY.store(true, Ordering::Release);
    WAKER.wake();
}

/// Waits until core 1 publishes a result ([`Core1::pop_with`]; one or more, and maybe taken
/// already). One task at a time, after [`watch_results`].
pub async fn result_ready() {
    poll_fn(|cx| {
        WAKER.register(cx.waker());
        if READY.swap(false, Ordering::Acquire) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Longer than any turn of core 1's loop, its bounded waits included.
const TURN_MAX: Duration = Duration::from_millis(20);

impl Core1 {
    /// Waits up to `timeout` for core 1 to have taken the last reader posted, checking every
    /// millisecond. `false` (logged) if it did not.
    pub async fn wait_mailbox(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while !self.can_post() {
            if Instant::now() >= end {
                report_dead("did not take the last reader");
                return false;
            }
            Timer::after_millis(1).await;
        }
        true
    }

    /// Whether core 1 still turns its loop, within [`TURN_MAX`]. `false` (logged) if it trapped or
    /// stopped.
    pub async fn turns(&self) -> bool {
        let mut before = heartbeat();
        Timer::after(TURN_MAX).await;
        health(&mut before) == Health::Alive
    }

    /// Splits `cs` and hands the reader to core 1 (the mailbox must be free:
    /// [`Core1::wait_mailbox`]); returns the control half. `None` (logged) if the split or the
    /// post failed.
    #[inline(never)]
    pub fn hand_over<'d>(&mut self, cs: CsiStrips<'d>) -> Option<StripControl<'d>> {
        match cs.split() {
            // The reader is copied into the mailbox and dropped here unused (`Core1::post`).
            Ok((control, ref reader)) => {
                if self.post(reader) {
                    Some(control)
                } else {
                    error!("core 1: the mailbox is not free");
                    None
                }
            }
            Err((_, e)) => {
                error!("core 1: split: {e:?}");
                None
            }
        }
    }
}

/// Logs core 1's trap record.
#[inline(never)]
pub fn report_trap(t: &Trap) {
    error!(
        "core 1 trapped: mcause {:#x} mepc {:#010x} mtval {:#010x}; it waits for ever",
        t.mcause, t.mepc, t.mtval
    );
}

/// Logs that core 1 stopped: `what`, its heartbeat and what it was doing.
#[inline(never)]
pub fn report_dead(what: &str) {
    warn!(
        "core 1 stalled: {what} (heartbeat {}, in {:?}, no trap recorded)",
        heartbeat(),
        step()
    );
}

/// What [`health`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Alive,
    /// Core 1 trapped ([`trap`]): it waits for ever in its trap vector and reads nothing.
    Trapped,
    /// Its heartbeat did not move: it may still be inside a frame.
    Stalled,
}

/// Core 1's trap record, then whether its heartbeat moved since `last` (which becomes the
/// heartbeat now). A trap or a stall is logged ([`report_trap`], [`report_dead`]). Core 0,
/// with [`TURN_MAX`] or more between two looks.
#[inline(never)]
pub fn health(last: &mut u32) -> Health {
    if let Some(t) = trap() {
        report_trap(&t);
        return Health::Trapped;
    }
    let now = heartbeat();
    if now == *last {
        report_dead("its loop stands still");
        return Health::Stalled;
    }
    *last = now;
    Health::Alive
}
