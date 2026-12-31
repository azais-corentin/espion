//! The chip's own temperature sensor, for `State::chip_temp_mc` and the status line. It says how
//! hot the ESP32-P4's die is, not the LEDs, Q1 or the air in the case.
//!
//! Not esp-hal's `tsens`, which has a P4 driver since 1.3: it is a module of its own on the
//! registers (`LP_TSENS`). The sequence, the range table, the formula and the calibration are ESP-IDF
//! v6.1.1's (`esp_hal_ana_conv/esp32p4/include/hal/temperature_sensor_ll.h`,
//! `temperature_sensor_periph.c`).
//!
//! The range is a field of the SAR ADC's analog registers, behind the analog I2C master that
//! esp-hal keeps to itself (`soc/esp32p4/regi2c.rs`, followed here) and uses in each of its
//! ADC conversions. [`start`] comes once, after the ADCs are set up, on the same executor as those
//! conversions, so never in the middle of one.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_time::{Duration, Timer};
use esp_hal::efuse;

use crate::check;
use crate::report::Verdict;

/// The range 20 to 100 °C, at most 2 °C off: `I2C_SARADC_TSENS_DAC`'s value and its offset in
/// the formula. (-10 to 80 °C would be within 1 °C, but reads at most about 90.)
const RANGE_DAC: u8 = 7;
const RANGE_OFFSET: i32 = -1;
/// The SAR ADC's block on the analog I2C bus, its select bit in `ANA_CONF2`, and the register whose
/// bits 3..0 are the range.
const SAR_BLOCK: u32 = 0x69;
const SAR_SELECT: u32 = 1 << 7;
const TSENS_DAC: u32 = 6;
/// After the sensor's start (ESP-IDF waits 300 µs).
const SETTLE: Duration = Duration::from_millis(1);

/// [`start`] found the sensor working.
static WORKS: AtomicBool = AtomicBool::new(false);

/// Starts the sensor and logs `chip.temp`.
pub async fn start() {
    critical_section::with(|_| {
        // SAFETY: LP_PERI's clock and reset bits of this sensor only, inside a critical section
        // as esp-hal's own changes; the sensor's registers are used nowhere else.
        let (peri, sensor) = unsafe { (&*esp32p4::LP_PERI::ptr(), &*esp32p4::LP_TSENS::ptr()) };
        peri.clk_en().modify(|_, w| w.ck_en_lp_tsens().set_bit());
        peri.reset_en().modify(|_, w| w.rst_en_lp_tsens().set_bit());
        peri.reset_en()
            .modify(|_, w| w.rst_en_lp_tsens().clear_bit());
        sensor.ctrl().modify(|_, w| w.power_up().set_bit());
        let was = analog(TSENS_DAC, None);
        analog(TSENS_DAC, Some(was & 0xf0 | RANGE_DAC));
        sensor.ctrl().modify(|_, w| w.sample_en().set_bit());
    });
    Timer::after(SETTLE).await;
    let range = critical_section::with(|_| analog(TSENS_DAC, None)) & 0x0f;
    let t = convert(raw(), calibration());
    let works = raw() != 0 && range == RANGE_DAC && (-20_000..=110_000).contains(&t);
    WORKS.store(works, Ordering::Relaxed);
    check!(
        Verdict::of(works),
        "chip.temp",
        "-",
        "chip at {}.{} C (raw {}, calibration {} x 0.1 C, range {})",
        t / 1000,
        (t % 1000).abs() / 100,
        raw(),
        calibration(),
        range
    );
}

/// The chip's temperature now, m°C, in steps of 0.44 °C. `None`: the sensor does not work (it
/// failed its check, or gives nothing).
pub fn milli_celsius() -> Option<i32> {
    let raw = raw();
    (WORKS.load(Ordering::Relaxed) && raw != 0).then(|| convert(raw, calibration()))
}

fn raw() -> u8 {
    // SAFETY: a read of the sensor's output.
    unsafe { &*esp32p4::LP_TSENS::ptr() }
        .ctrl()
        .read()
        .out()
        .bits()
}

/// The factory calibration, 0.1 °C: bit 8 is its sign.
fn calibration() -> i32 {
    let cal: u16 = efuse::read_field_le(efuse::TEMPERATURE_SENSOR);
    let size = i32::from(cal & 0xff);
    if cal & 0x100 != 0 { -size } else { size }
}

/// T = 0.4386 raw - 27.88 offset - 20.52 - calibration, in °C.
const fn convert(raw: u8, calibration: i32) -> i32 {
    (4_386 * raw as i32 - 278_800 * RANGE_OFFSET - 205_200) / 10 - 100 * calibration
}

const _: () = assert!(convert(100, 28) == 48_420);

/// Writes (or reads) a register of the SAR ADC's analog block, as esp-hal's `regi2c_write` and
/// `regi2c_read`.
fn analog(register: u32, write: Option<u8>) -> u8 {
    // SAFETY: the analog I2C master, which esp-hal uses only while a clock or an ADC is set up; in
    // `start`'s critical section, after both.
    let (peri, master) = unsafe { (&*esp32p4::LP_PERI::ptr(), &*esp32p4::LP_I2C_ANA_MST::ptr()) };
    peri.clk_en().modify(|_, w| w.ck_en_lp_i2cmst().set_bit());
    master
        .clk160m()
        .modify(|_, w| w.clk_i2c_mst_sel_160m().set_bit());
    // SAFETY: the block's select bit and a whole command, as esp-hal writes them.
    unsafe {
        master.ana_conf1().modify(|_, w| w.ana_conf1().bits(0));
        master
            .ana_conf2()
            .modify(|_, w| w.ana_conf2().bits(SAR_SELECT));
    }
    let idle = || while master.i2c0_ctrl().read().i2c0_busy().bit_is_set() {};
    idle();
    let command = SAR_BLOCK | register << 8 | write.map_or(0, |v| 1 << 24 | u32::from(v) << 16);
    // SAFETY: as above.
    master
        .i2c0_ctrl()
        .write(|w| unsafe { w.i2c0_ctrl().bits(command) });
    idle();
    (master.i2c0_ctrl().read().i2c0_ctrl().bits() >> 16) as u8
}
