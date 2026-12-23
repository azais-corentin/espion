//! The RTC watchdog, on from the first line of `main`: it restarts a firmware that hangs. One
//! task feeds it, so a blocked executor or interrupts left masked starve it.
//!
//! That task also ends the trial of an image not confirmed yet ([`crate::update`]): at the
//! deadline it restarts the board, and it stops feeding in any case, so the hardware does it if
//! the task can't. `esp_hal::init` turns off the watchdog the bootloader started, so a hang in
//! there is not covered.

use core::sync::atomic::{AtomicU32, Ordering};

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::rtc_cntl::{Rwdt, RwdtStage, RwdtStageAction};
use espion_ota::crash::Loop;

use crate::keep;

/// The longest the executor may be blocked. A flash sector takes 50 ms, a boost test's RMT
/// set-up less.
const TIMEOUT: esp_hal::time::Duration = esp_hal::time::Duration::from_secs(5);
const FEED: Duration = Duration::from_millis(500);
/// An image has to be confirmed within this long after its start (user decision 2026-12-23).
pub const TRIAL: Duration = Duration::from_secs(60);

/// When the trial ends, ms since boot; 0: no trial.
static TRIAL_ENDS: AtomicU32 = AtomicU32::new(0);

/// Starts the watchdog. A second stage resets the RTC domain too, should the first not do.
pub fn start(rwdt: &mut Rwdt) {
    rwdt.set_timeout(RwdtStage::Stage0, TIMEOUT);
    rwdt.set_timeout(RwdtStage::Stage1, TIMEOUT);
    rwdt.enable();
    rwdt.set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetCore);
    rwdt.set_stage_action(RwdtStage::Stage1, RwdtStageAction::ResetSystem);
    rwdt.feed();
}

/// The running image is on trial until [`TRIAL`] after boot.
pub fn begin_trial() {
    TRIAL_ENDS.store(TRIAL.as_millis() as u32, Ordering::Relaxed);
}

/// The image was confirmed.
pub fn end_trial() {
    TRIAL_ENDS.store(0, Ordering::Relaxed);
}

/// Time left of the trial, ms; `None` without one.
pub fn trial_left() -> Option<u32> {
    match TRIAL_ENDS.load(Ordering::Relaxed) {
        0 => None,
        ends => Some(ends.saturating_sub(Instant::now().as_millis() as u32)),
    }
}

/// Starts feeding.
pub fn feed(spawner: Spawner, rwdt: Rwdt) {
    spawner.spawn(task(rwdt).unwrap());
}

#[embassy_executor::task]
async fn task(mut rwdt: Rwdt) -> ! {
    let mut counting = true;
    while trial_left() != Some(0) {
        rwdt.feed();
        if counting && Instant::now().as_millis() >= u64::from(Loop::WINDOW_MS) {
            counting = false;
            keep::clear_crashes();
        }
        Timer::after(FEED).await;
    }
    crate::power::force_off();
    keep::gave_up("not confirmed by the host within 60 s of its start");
    log::error!(
        "ota: not confirmed within {} s, back to the previous image",
        TRIAL.as_secs()
    );
    Timer::after_millis(200).await;
    esp_hal::system::software_reset()
}
