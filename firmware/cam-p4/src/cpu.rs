//! The core's cycle counter, for short intervals measured inside an interrupt handler.

/// The machine cycle counter of the core this runs on (CPU clock). Wraps after about 10 s at
/// 400 MHz.
#[inline(always)]
pub fn mcycle() -> u32 {
    let c: u32;
    // SAFETY: reads the machine cycle counter CSR; no side effects.
    unsafe { core::arch::asm!("csrr {0}, mcycle", out(reg) c) };
    c
}

/// `cycles` of the CPU clock in nanoseconds.
pub fn cycles_to_ns(cycles: u32) -> u64 {
    u64::from(cycles) * 1000 / u64::from(esp_hal::clock::cpu_clock().as_mhz())
}
