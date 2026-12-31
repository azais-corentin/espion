//! `LED_K_SENSE` (GPIO23, ADC1 channel 7): the LED sink's drain `LED_K` through the R70/R76
//! divider, read at ATTEN3 with esp-hal's curve calibration (`docs/hardware/firmware-rules.md`
//! FW-10), with the boost off here; the headroom loop (FW-22, `leds`) borrows it while the LEDs run.
//!
//! The ADC's own zero and top are checked on GPIO20 (ADC1 channel 4), which the board leaves
//! unconnected: with only the pad's internal pull-down it sits at 0 V, with the pull-up at
//! +3V3. That tells an offset of the ADC from a voltage on `LED_K`.
//!
//! ADC2 reads one pad once, at boot: `BST_EN` with nothing driving it ([`check_bst_en`]).

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::Timer;
use esp_hal::Blocking;
use esp_hal::analog::adc::{
    Adc, AdcCalCurve, AdcCalScheme, AdcChannel, AdcConfig, AdcPin, Attenuation, Error,
    RegisterAccess,
};
use esp_hal::peripherals::{ADC1, ADC2, GPIO20, GPIO23, GPIO53};

use crate::report::Verdict;
use crate::{check, power};

/// R70 (`LED_K` side) of the divider, in ohms (schematic, LED driver sheet).
const R70_OHM: u32 = 100_000;
/// R76 (GND side) of the divider, in ohms.
const R76_OHM: u32 = 10_000;
/// Conversions averaged per status reading.
const SAMPLES: u32 = 16;
/// Conversions averaged by the checks: the noise on one conversion is tens of mV.
const CHECK_SAMPLES: u32 = 32;
/// Rest before each conversion of a spaced reading: many times the pin's time constant
/// (R70 ∥ R76) × C48 (about 9 µs), so the charge one conversion leaves on C48 has drained
/// before the next.
const SPACING_US: u32 = 200;
/// The ADC's error after calibration (P4 DS Table 5-6 p.90), FW-10's figure.
const ADC_ERROR_MV: u32 = 15;
/// `LED_K_SENSE`'s channel of ADC1.
const LED_K_CHANNEL: u8 = 7;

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
    /// The pin's calibration again, for [`Self::end`]: esp-hal keeps the pin's to itself.
    curve: AdcCalCurve<ADC1<'static>>,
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
    /// Fails on a chip without calibration eFuses.
    pub fn new(
        adc1: ADC1<'static>,
        gpio23: GPIO23<'static>,
        gpio20: GPIO20<'static>,
    ) -> Result<Self, Error> {
        let mut config = AdcConfig::new();
        let pin = config.enable_pin_with_cal::<_, AdcCalCurve<ADC1>>(gpio23, Attenuation::_11dB)?;
        let reference =
            config.enable_pin_with_cal::<_, AdcCalCurve<ADC1>>(gpio20, Attenuation::_11dB)?;
        Ok(Self {
            adc: Adc::new(adc1, config)?,
            pin,
            reference,
            curve: AdcCalCurve::new_cal_with_channel(Attenuation::_11dB, LED_K_CHANNEL)?,
        })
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
            *stats = sample(CHECK_SAMPLES, || {
                convert(&mut self.adc, &mut self.reference)
            })
            .await;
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
        Reading::at_pin(
            sample(SAMPLES, || convert(&mut self.adc, &mut self.pin))
                .await
                .mean,
        )
    }

    /// One conversion, no rest before it: for a capture every few ms, where C48 has settled
    /// between conversions anyway.
    pub fn read_one(&mut self) -> Reading {
        Reading::at_pin(u32::from(convert(&mut self.adc, &mut self.pin)))
    }

    /// Starts one conversion, for [`Self::end`]. A result nobody took is dropped; a conversion
    /// still running goes on.
    ///
    /// Through the registers: esp-hal 1.3 writes the ADC's calibration code over the analog I2C bus
    /// before every conversion, three reads and three writes, and this one is due within
    /// `cam_logic::budget::SAMPLE_LEAD_NS - SAMPLE_HOLD_NS`. The code is there from the boot
    /// checks' conversions: both pins have the same attenuation, and nothing else writes it.
    #[esp_hal::ram]
    pub fn begin(&mut self) {
        let control = sar1().meas1_ctrl2();
        let now = control.read();
        if now.meas1_start_sar().bit_is_set() && now.meas1_done_sar().bit_is_clear() {
            return;
        }
        // SAFETY: one bit per channel; `LED_K_CHANNEL` is one of ADC1's eight.
        control.modify(|_, w| unsafe { w.sar1_en_pad().bits(1 << LED_K_CHANNEL) });
        control.modify(|_, w| w.meas1_start_sar().clear_bit());
        control.modify(|_, w| w.meas1_start_sar().set_bit());
    }

    /// The conversion [`Self::begin`] started, once it is over.
    pub fn end(&mut self) -> Option<Reading> {
        let control = sar1().meas1_ctrl2();
        let now = control.read();
        if now.meas1_start_sar().bit_is_clear() || now.meas1_done_sar().bit_is_clear() {
            return None;
        }
        control.modify(|_, w| w.meas1_start_sar().clear_bit());
        let mv = self.curve.adc_val(now.meas1_data_sar().bits());
        Some(Reading::at_pin(u32::from(mv)))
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
        let s = sample(CHECK_SAMPLES, || convert(&mut self.adc, &mut self.pin)).await;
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

/// ADC1's registers, for [`LedKSense::begin`] and [`LedKSense::end`].
fn sar1() -> &'static esp32p4::lp_adc::RegisterBlock {
    // SAFETY: `LedKSense` owns ADC1, and both take it by `&mut`; ADC2 has registers of its own.
    unsafe { &*esp32p4::LP_ADC::ptr() }
}

/// One conversion, in mV.
fn convert<P, A>(adc: &mut Adc<'static, A, Blocking>, pin: &mut AdcPin<P, A, AdcCalCurve<A>>) -> u16
where
    P: AdcChannel,
    A: RegisterAccess + 'static,
    AdcCalCurve<A>: AdcCalScheme<A>,
{
    adc.read_blocking(pin)
        .expect("the pin is in the ADC's configuration")
}

/// The highest level `BST_EN` may float to: the P4 pad's largest leakage, 50 nA, through U10's
/// largest pull-down on CTRL, 1600 kΩ, is 80 mV (led.md, BST_EN), plus the ADC's error. CTRL's
/// VIL is 400 mV.
const BST_EN_FLOAT_MAX_MV: u32 = 100;
/// Conversions per level in [`check_bst_en`]. With its settling time they stay under the 6.8 ms
/// of the boost's soft start, should the line float high.
const BST_EN_SAMPLES: u32 = 16;
const BST_EN_SETTLE_US: u64 = 1000;

/// Lets go of `BST_EN` for about 4 ms and reads the level it floats to on ADC2: from reset until
/// the firmware starts, U10's pull-down alone keeps the boost off, and a leak of a few µA beats it.
/// Before anything raises `BST_EN`, and `LED_EN` stays low.
pub async fn check_bst_en(adc2: ADC2<'static>) {
    let mut config = AdcConfig::new();
    // SAFETY: GPIO53 is `power::LedPower`'s output. The ADC only reads the pad, and
    // `power::drive_bst_en` lets go of it and takes it back.
    let pin = unsafe { GPIO53::steal() };
    let set_up = config
        .enable_pin_with_cal::<_, AdcCalCurve<ADC2>>(pin, Attenuation::_11dB)
        .and_then(|pin| Ok((Adc::new(adc2, config)?, pin)));
    let (mut adc, mut pin) = match set_up {
        Ok(both) => both,
        Err(e) => {
            check!(Verdict::Fail, "led.bst_en_float", "LED", "ADC2: {e}");
            return;
        }
    };
    let driven = sample(BST_EN_SAMPLES, || convert(&mut adc, &mut pin)).await;
    power::drive_bst_en(false);
    Timer::after_micros(BST_EN_SETTLE_US).await;
    let floating = sample(BST_EN_SAMPLES, || convert(&mut adc, &mut pin)).await;
    power::drive_bst_en(true);
    let level = floating.mean.saturating_sub(driven.mean);
    check!(
        Verdict::of(level <= BST_EN_FLOAT_MAX_MV),
        "led.bst_en_float",
        "LED",
        "BST_EN undriven floats to {level} mV (min {}, max {}; driven low it reads {} mV), at most {BST_EN_FLOAT_MAX_MV} mV{}",
        floating.min,
        floating.max,
        driven.mean,
        if level <= BST_EN_FLOAT_MAX_MV {
            ""
        } else {
            ": a leak into it can start the boost while the chip is in reset"
        }
    );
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

/// `n` conversions by `read`, each after [`SPACING_US`] of rest. The rest is an async timer:
/// a blocking wait here would stall the executor, and the network with it, for
/// `n × SPACING_US`. Each conversion itself is a few µs, blocking.
async fn sample(n: u32, mut read: impl FnMut() -> u16) -> Stats {
    let (mut sum, mut min, mut max) = (0u32, u32::MAX, 0u32);
    for _ in 0..n {
        Timer::after_micros(u64::from(SPACING_US)).await;
        let mv = u32::from(read());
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
