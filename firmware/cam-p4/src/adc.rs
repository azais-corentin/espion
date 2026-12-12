//! `LED_K_SENSE` (GPIO23, ADC1 channel 7): the LED sink's drain `LED_K` through the R70/R76
//! divider, read at ATTEN3 with esp-hal's curve calibration (`docs/hardware/firmware-rules.md`
//! FW-10). Bring-up mode reads it with the boost off; the headroom loop (FW-22) uses the same
//! input later.
//!
//! The ADC's own zero and top are checked on GPIO20 (ADC1 channel 4), which the board leaves
//! unconnected: with only the pad's internal pull-down it sits at 0 V, with the pull-up at
//! +3V3. That tells an offset of the ADC from a voltage on `LED_K`.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::Timer;
use esp_hal::Blocking;
use esp_hal::analog::adc::{Adc, AdcCalCurve, AdcChannel, AdcConfig, AdcPin, Attenuation};
use esp_hal::peripherals::{ADC1, GPIO20, GPIO23};

use crate::check;
use crate::report::Verdict;

/// R70 (`LED_K` side) of the divider, in ohms (schematic, LED driver sheet).
const R70_OHM: u32 = 100_000;
/// R76 (GND side) of the divider, in ohms.
const R76_OHM: u32 = 10_000;
/// Conversions averaged per status reading.
const SAMPLES: u32 = 16;
/// Conversions averaged by the checks: the noise on one conversion is tens of mV.
const CHECK_SAMPLES: u32 = 256;
/// Rest before each conversion of a spaced reading: many times the pin's time constant
/// (R70 ∥ R76) × C48 (about 9 µs), so the charge one conversion leaves on C48 has drained
/// before the next.
const SPACING_US: u32 = 200;
/// The ADC's error after calibration (P4 DS Table 5-6 p.90), FW-10's figure.
const ADC_ERROR_MV: u32 = 15;

type Pin = AdcPin<GPIO23<'static>, ADC1<'static>, AdcCalCurve<ADC1<'static>>>;
type RefPin = AdcPin<GPIO20<'static>, ADC1<'static>, AdcCalCurve<ADC1<'static>>>;

/// The unconnected pad the ADC reference check uses.
const REF_GPIO: usize = 20;
/// Settling time after a pull change on the reference pad (an open pad: only its own
/// capacitance against the ~45 kΩ pull).
const REF_SETTLE_US: u32 = 1000;

/// The sensor once the boot checks are done: the status line and the boost test share it.
pub static LED_K: Mutex<CriticalSectionRawMutex, Option<LedKSense>> = Mutex::new(None);

/// The ADC with the `LED_K_SENSE` channel and the reference pad.
pub struct LedKSense {
    adc: Adc<'static, ADC1<'static>, Blocking>,
    pin: Pin,
    reference: RefPin,
}

/// One averaged reading.
#[derive(Clone, Copy)]
pub struct Reading {
    /// At the pin, calibrated, in mV.
    pub pin_mv: u32,
    /// At `LED_K`, through the divider, in mV.
    pub led_k_mv: u32,
}

impl LedKSense {
    pub fn new(adc1: ADC1<'static>, gpio23: GPIO23<'static>, gpio20: GPIO20<'static>) -> Self {
        let mut config = AdcConfig::new();
        let pin = config.enable_pin_with_cal::<_, AdcCalCurve<ADC1>>(gpio23, Attenuation::_11dB);
        let reference =
            config.enable_pin_with_cal::<_, AdcCalCurve<ADC1>>(gpio20, Attenuation::_11dB);
        Self {
            adc: Adc::new(adc1, config),
            pin,
            reference,
        }
    }

    /// Reads the reference pad with its internal pull-down, then its pull-up, and leaves it
    /// with neither. Returns (low, high) in mV.
    async fn read_reference(&mut self) -> (Stats, Stats) {
        // SAFETY: GPIO20 is unconnected on the board and owned by `self.reference`; only its
        // pull bits change.
        let io_mux = unsafe { esp32p4::IO_MUX::steal() };
        let pad = io_mux.gpio(REF_GPIO);
        let mut out = [Stats::EMPTY; 2];
        for (up, stats) in [false, true].into_iter().zip(&mut out) {
            pad.modify(|_, w| w.fun_wpu().bit(up).fun_wpd().bit(!up));
            Timer::after_micros(u64::from(REF_SETTLE_US)).await;
            *stats = sample(&mut self.adc, &mut self.reference, CHECK_SAMPLES).await;
        }
        pad.modify(|_, w| w.fun_wpu().clear_bit().fun_wpd().clear_bit());
        (out[0], out[1])
    }

    /// The ADC's zero and top on the reference pad, logged against FW-10's ±15 mV. Returns
    /// the zero reading, the offset [`Self::check_idle`] judges `LED_K` against. An INFO: it
    /// characterises the ADC and its calibration, not the board.
    pub async fn check_reference(&mut self) -> u32 {
        let (low, high) = self.read_reference().await;
        let in_spec = low.mean <= ADC_ERROR_MV && high.mean + ADC_ERROR_MV >= 3135;
        check!(
            Verdict::Info,
            "adc.reference",
            "board 11 (ADC path)",
            "GPIO20 (ADC1 ch4, unconnected): pull-down (0 V) reads {} mV (min {}, max {}), pull-up (+3V3) reads {} mV (min {}, max {}): {}",
            low.mean,
            low.min,
            low.max,
            high.mean,
            high.min,
            high.max,
            if in_spec {
                "within FW-10's +-15 mV"
            } else {
                "outside FW-10's +-15 mV (esp-hal's curve calibration); FW-7 and FW-22 thresholds need this offset"
            }
        );
        low.mean
    }

    /// The mean of [`SAMPLES`] conversions, each after [`SPACING_US`] of rest: the way the
    /// headroom loop samples (one conversion per pulse), with C48 settled between them.
    pub async fn read(&mut self) -> Reading {
        Reading::at_pin(sample(&mut self.adc, &mut self.pin, SAMPLES).await.mean)
    }

    /// One conversion, no rest before it: for a capture every few ms, where C48 has settled
    /// between conversions anyway.
    #[cfg_attr(not(feature = "boost-test"), allow(dead_code))]
    pub fn read_one(&mut self) -> Reading {
        Reading::at_pin(u32::from(self.adc.read_blocking(&mut self.pin)))
    }

    /// The idle reading: with `BST_EN` low the boost is off, +32V idles near `+5V` minus D3's
    /// drop, far below the string's forward voltage, so `LED_K` sits near 0 V and the pin
    /// should read the ADC's zero (`zero_mv`, from [`Self::check_reference`]) within the ADC's
    /// error.
    ///
    /// An INFO, not a verdict: on the first board (2026-12-12) a meter showed `LED_K_SENSE`
    /// about 8.5 mV above `LED_K`, both near 50 mV, which the divider alone can't do. Some
    /// 5 µA flow into the sense node from the P4 side, so near 0 V the pin reads that current
    /// through R76, not `LED_K` / 11. Open until the LED round finds where it comes from.
    pub async fn check_idle(&mut self, zero_mv: u32) -> Reading {
        let s = sample(&mut self.adc, &mut self.pin, CHECK_SAMPLES).await;
        let r = Reading::at_pin(s.mean);
        let off = r.pin_mv.abs_diff(zero_mv);
        check!(
            Verdict::Info,
            "led.k_sense_idle",
            "board 11 (ADC path)",
            "boost off: {} mV at the pin (min {}, max {}), {off} mV from the ADC's zero {zero_mv} mV{}; LED_K {} mV if the divider alone set it (x{}/{})",
            s.mean,
            s.min,
            s.max,
            if off > ADC_ERROR_MV {
                " (above the +-15 mV error: the sense-node current, see adc.rs)"
            } else {
                ""
            },
            r.led_k_mv,
            R70_OHM + R76_OHM,
            R76_OHM
        );
        r
    }
}

/// Mean, minimum and maximum of a run of conversions, in mV.
#[derive(Clone, Copy)]
struct Stats {
    mean: u32,
    min: u32,
    max: u32,
}

impl Stats {
    const EMPTY: Self = Self {
        mean: 0,
        min: 0,
        max: 0,
    };
}

/// `n` conversions of `pin`, each after [`SPACING_US`] of rest. The rest is an async timer:
/// a blocking wait here would stall the executor, and the network with it, for
/// `n × SPACING_US`. Each conversion itself is a few µs, blocking.
async fn sample<PIN: AdcChannel>(
    adc: &mut Adc<'static, ADC1<'static>, Blocking>,
    pin: &mut AdcPin<PIN, ADC1<'static>, AdcCalCurve<ADC1<'static>>>,
    n: u32,
) -> Stats {
    let (mut sum, mut min, mut max) = (0u32, u32::MAX, 0u32);
    for _ in 0..n {
        Timer::after_micros(u64::from(SPACING_US)).await;
        let mv = u32::from(adc.read_blocking(pin));
        sum += mv;
        min = min.min(mv);
        max = max.max(mv);
    }
    Stats {
        mean: sum / n,
        min,
        max,
    }
}

impl Reading {
    fn at_pin(pin_mv: u32) -> Self {
        Self {
            pin_mv,
            led_k_mv: pin_mv * (R70_OHM + R76_OHM) / R76_OHM,
        }
    }
}
