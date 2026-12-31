//! The permit to write the flash.
//!
//! Erasing or writing a sector masks interrupts for up to 40 ms, which would hold up the power-down
//! on PoE loss (FW-7), and core 1 is stalled meanwhile (`crate::update`), which must not hold the
//! cache lock then. So the LEDs, the boost, the camera and core 1's work go off first, until the restart
//! (`docs/hardware/firmware-rules.md`, FW-23).

use crate::power;

/// They are off, and stay off until the restart. Only [`quiet`] makes one.
pub struct Quiet(());

/// Switches them off, and returns once they are (3 s at most, for a camera that is starting).
pub async fn quiet() -> Quiet {
    crate::stream::stop().await;
    power::force_off();
    Quiet(())
}
