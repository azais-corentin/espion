//! Images that fail on purpose, to test the updates' rollback on the board. Built with
//! `CAM_P4_FAULT` set; every other build has none of it. The LED and boost pins are driven low
//! before any of them acts.
//!
//! - `panic`: panics at boot.
//! - `hang`: stops at boot with interrupts masked.
//! - `mute`: runs without the management service, so it can't be confirmed.
//! - `late-panic`: panics 5 s after each boot, once confirmed.
//! - `wrong-table`: takes the board's partition table for another one than it needs.

/// The fault built in.
const FAULT: Option<&str> = option_env!("CAM_P4_FAULT");

fn is(name: &str) -> bool {
    FAULT == Some(name)
}

/// The faults at boot.
pub fn at_boot() {
    if is("panic") {
        panic!("CAM_P4_FAULT=panic");
    }
    if is("hang") {
        log::error!("CAM_P4_FAULT=hang");
        critical_section::with(|_| {
            loop {
                core::hint::spin_loop();
            }
        });
    }
}

/// Whether the management service stays off.
pub fn is_mute() -> bool {
    is("mute")
}

/// Whether the partition table counts as another one.
pub fn wrong_table() -> bool {
    is("wrong-table")
}

/// The faults after the boot sequence.
pub fn start(spawner: embassy_executor::Spawner) {
    if is("late-panic") {
        spawner.spawn(late_panic().unwrap());
    }
}

#[embassy_executor::task]
async fn late_panic() {
    embassy_time::Timer::after_secs(5).await;
    while crate::watchdog::trial_left().is_some() {
        embassy_time::Timer::after_millis(100).await;
    }
    embassy_time::Timer::after_secs(1).await;
    panic!("CAM_P4_FAULT=late-panic");
}
