//! Core 0's side: the hand-over of a strip reader, and the watch over core 1 (its trap record
//! and heartbeat). Core 0 only: everything here may log, wait and use embassy-time; none of it
//! is reachable from core 1's entry.

use embassy_time::{Duration, Instant, Timer};
use esp32p4_csi::{CsiStrips, StripControl};
use log::{error, warn};

use crate::runner::{Core1, Trap, heartbeat, trap};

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

/// Logs that core 1 stopped: `what`, its heartbeat.
#[inline(never)]
pub fn report_dead(what: &str) {
    warn!(
        "core 1 stalled: {what} (heartbeat {}, no trap recorded)",
        heartbeat()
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
/// about once a second.
#[inline(never)]
pub fn health(last: &mut u32) -> Health {
    if let Some(t) = trap() {
        report_trap(&t);
        return Health::Trapped;
    }
    let now = heartbeat();
    if now == *last {
        report_dead("heartbeat stopped for 1 s");
        return Health::Stalled;
    }
    *last = now;
    Health::Alive
}
