//! MSA3S02 driver: the MEMSensing 3-axis accelerometer over any `embedded-hal-async` I2C bus.
//!
//! [`Msa3s02`] resets the sensor, checks its part ID, sets the range (±2/4/8/16 g), the output
//! data rate and the power mode ([`Config`]), reads the 12-bit samples raw or in mg, and sets
//! up the interrupts: which sources are enabled ([`Interrupts`]), which drive INT1, the active
//! (slope) detector ([`ActiveConfig`]), the latch mode ([`LatchMode`]) and the INT1 pin.
//! `no_std`, no heap, no esp dependency: it builds and tests on the host.
//!
//! Source: MEMSensing MSA3S02 datasheet V1.0 (May 2024); every page cited is from it. The
//! sensor has one I2C address ([`ADDRESS`]), no reset pin and one interrupt pin (INT1).
//!
//! # Example
//!
//! ```
//! use msa3s02::{
//!     ActiveConfig, ActiveDuration, Axes, Config, Interrupts, LatchMode, Msa3s02, Odr,
//!     PowerMode, Range, WAKE_UP_MS,
//! };
//! # async fn run<I>(
//! #     i2c: I,
//! #     mut delay: impl embedded_hal_async::delay::DelayNs,
//! # ) -> Result<(), msa3s02::Error<I::Error>>
//! # where
//! #     I: embedded_hal_async::i2c::I2c,
//! # {
//!
//! let mut imu = Msa3s02::new(i2c);
//! imu.soft_reset(&mut delay).await?;          // waits SOFT_RESET_WAIT_MS
//! imu.verify_part_id().await?;                // 0x13
//! imu.configure(Config { range: Range::G2, odr: Odr::Hz125, power: PowerMode::Normal })
//!     .await?;
//! delay.delay_ms(WAKE_UP_MS + 8).await;      // wake-up, then one 125 Hz period
//! let [x, y, z] = imu.read_mg().await?;       // mg, sensor axes (datasheet p.32)
//!
//! // Bumps on INT1: active (slope) detection above 100 mg on any axis, 2 slopes in a row.
//! imu.set_active(ActiveConfig {
//!     threshold: Range::G2.active_threshold(100),
//!     duration: ActiveDuration::Ms2,
//! })
//! .await?;
//! imu.set_latch(LatchMode::Temporary50ms).await?;
//! imu.enable_interrupts(Interrupts::ACTIVE, Axes::ALL).await?;
//! imu.map_int1(Interrupts::ACTIVE).await?;
//! // ...INT1 goes low (push-pull, active low after reset), then:
//! if imu.int_status().await?.contains(Interrupts::ACTIVE) {
//!     let first = imu.active_source().await?;
//! }
//! # let _ = (x, y, z);
//! # Ok(())
//! # }
//! ```

#![no_std]

mod config;
mod device;
mod interrupt;
mod regs;

pub use config::{Config, Odr, PowerMode, Range};
pub use device::{Error, Msa3s02};
pub use interrupt::{
    ActiveConfig, ActiveDuration, ActiveSource, Axes, Int1Level, Int1Output, Interrupts, LatchMode,
};

/// 7-bit I2C address, fixed: 1100010b (p.28 Table 12). The package has no address pin.
pub const ADDRESS: u8 = 0x62;

/// Register 0x01 PARTID (p.19, p.20).
pub const PART_ID: u8 = 0x13;

/// Wait after the soft-reset write before the next access, in ms. `[INFERENCE]` The datasheet
/// gives no soft-reset time; this is its start-up time from power off (Tsup 3 ms typical,
/// p.7 Table 4) plus 2 ms, as no maximum is given.
pub const SOFT_RESET_WAIT_MS: u32 = 5;

/// Wake-up time from power-down (suspend) mode to normal mode, in ms (Twup 1 ms typical,
/// p.7 Table 4). The datasheet gives no maximum.
pub const WAKE_UP_MS: u32 = 1;

/// Compiles and runs the code blocks of `README.md` as doc tests, so its example stays in step
/// with the one above.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
