//! The boost converter (U10 TPS61170), which feeds the LEDs: its enable and set point on `BST_EN`.
//! [`crate::leds`] runs it; in the `boost-test` build the host does ([`test`]).
//!
//! `BST_EN` (GPIO53, CTRL) carries a 50 kHz PWM from RMT channel 2 in loop mode: one pulse
//! code of [`PERIOD`] ticks at 40 MHz, low first. V_FB = duty × 1.229 V (TI SLVS789D §8.4.2
//! p.11), so +32V = duty × Vout(duty 1). The duty changes without a gap: the loop rereads its
//! channel RAM every period, and the one code word is rewritten in place (a single 32-bit
//! store). The low phases are at most `PERIOD` / 40 MHz = 20 µs, far below EasyScale's 260 µs
//! detection time and the 2.5 ms shutdown delay (p.5), so a PWM start from shutdown stays in
//! PWM mode.
//!
//! The low phase comes first and lasts at least [`LOW_MIN`]: read back at the pad, the loop
//! stuck low for good (boost off) when the code ended on a low phase of 16 ticks or fewer, and
//! with the low phase first only at 1 tick (2026-12-23).
//!
//! Duty 1 (steady high) is not an RMT code: on the first board a loop of one code high in both
//! halves left the TPS61170 in shutdown (2026-12-12). At duty 1 the pad leaves the RMT for the
//! GPIO, driven high; below 1 it goes back to the RMT. Both moves are one write of the pad's
//! GPIO-matrix routing, in a critical section with the `PWR_SRC` interrupt's power-down.
//!
#[cfg(feature = "boost-test")]
use core::fmt;
use core::ptr;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};

use embassy_time::Instant;
use esp_hal::Blocking;
use esp_hal::gpio::Level;
use esp_hal::peripherals::GPIO53;
use esp_hal::rmt::{
    CHANNEL_RAM_SIZE, Channel, ChannelCreator, ContinuousTxTransaction, LoopMode, PulseCode, Tx,
    TxChannelConfig, TxChannelCreator,
};

use crate::power;
use crate::power::{BST_EN_GPIO, SIGNAL_GPIO};

#[cfg(feature = "boost-test")]
mod test;
#[cfg(feature = "boost-test")]
pub use test::start;

/// RMT ticks per PWM period: 40 MHz / 50 kHz (FW-8).
pub const PERIOD: u16 = 800;
/// The shortest low phase the RMT loop keeps running with, in ticks.
const LOW_MIN: u16 = 2;
/// The duty a start from off begins at: 0.15 × Vout(duty 1) ≈ 4.9 V, just above the idle
/// level, so the bank does not charge at the current limit.
pub const START_TICKS: u16 = 120;
/// Time per duty tick while ramping up.
#[cfg(feature = "boost-test")]
pub const RAMP_STEP: embassy_time::Duration =
    embassy_time::Duration::from_micros(cam_logic::lamp::RAMP_STEP_US);

/// RMT channel RAM (esp-metadata-generated 0.5.3, `rmt.ram_start` of the esp32p4):
/// [`CHANNEL_RAM_SIZE`] 32-bit pulse codes per channel.
const RMT_RAM: usize = 0x500A_2800;
/// The first code word of channel 2, the one the PWM loop repeats.
const CH2_CODE: *mut u32 = (RMT_RAM + 2 * CHANNEL_RAM_SIZE * 4) as *mut u32;

/// `BST_EN`'s GPIO-matrix routing to RMT channel 2, as esp-hal set it up ([`start`]).
static RMT_ROUTE: AtomicU32 = AtomicU32::new(0);

/// Where `BST_EN`'s pad takes its level from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pad {
    /// RMT channel 2: the PWM, or its idle level (low) when stopped.
    Rmt,
    /// The GPIO, driven high: duty 1.
    High,
    /// The GPIO, driven low.
    Low,
}

/// Routes `BST_EN`'s pad. `High` and `Rmt` are refused (false) once the power-down has run.
fn route(pad: Pad) -> bool {
    critical_section::with(|_| {
        // SAFETY: GPIO53's output register bit and routing; `LedPower::power_down`, the only
        // other writer, runs in the `PWR_SRC` interrupt, which this critical section excludes.
        let gpio = unsafe { esp32p4::GPIO::steal() };
        let bit = 1 << (BST_EN_GPIO - 32);
        let sel = gpio.func_out_sel_cfg(BST_EN_GPIO);
        if pad != Pad::Low && power::boost_locked() {
            return false;
        }
        match pad {
            Pad::High => {
                gpio.out1_w1ts().write(|w| unsafe { w.bits(bit) });
                sel.write(|w| unsafe { w.out_sel().bits(SIGNAL_GPIO) });
            }
            Pad::Low => {
                gpio.out1_w1tc().write(|w| unsafe { w.bits(bit) });
                sel.write(|w| unsafe { w.out_sel().bits(SIGNAL_GPIO) });
            }
            Pad::Rmt => {
                // The GPIO's own level low again first, for the power-down's sake.
                gpio.out1_w1tc().write(|w| unsafe { w.bits(bit) });
                sel.write(|w| unsafe { w.bits(RMT_ROUTE.load(Ordering::Relaxed)) });
            }
        }
        true
    })
}

/// The duty the status line shows (0 = off).
static DUTY: AtomicU16 = AtomicU16::new(0);

/// Whether the boost is off, its RMT channel stopped. Changes only within one poll of the service.
pub fn is_off() -> bool {
    DUTY.load(Ordering::Relaxed) == 0
}

/// The boost's state for the status line.
#[cfg(feature = "boost-test")]
pub fn status() -> Status {
    Status(DUTY.load(Ordering::Relaxed))
}

/// `boost=off` or `boost=<ticks>/800`.
#[cfg(feature = "boost-test")]
pub struct Status(u16);

#[cfg(feature = "boost-test")]
impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            0 => f.write_str("boost=off"),
            d => write!(f, "boost={d}/{PERIOD}"),
        }
    }
}

/// The pulse code of a duty of `ticks` / [`PERIOD`], below 1: low first, for at least
/// [`LOW_MIN`] (so 799 ticks run as 798).
fn code(ticks: u16) -> PulseCode {
    let ticks = ticks.min(PERIOD - LOW_MIN);
    PulseCode::new(Level::Low, PERIOD - ticks, Level::High, ticks)
}

enum Out {
    Off {
        channel: Channel<'static, Blocking, Tx>,
        since: Instant,
    },
    On {
        tx: ContinuousTxTransaction<'static>,
        #[cfg_attr(not(feature = "boost-test"), allow(dead_code))]
        since: Instant,
    },
}

/// The PWM on `BST_EN`.
pub struct Boost {
    /// Always `Some` between calls.
    out: Option<Out>,
    duty: u16,
    target: u16,
    last_step: Instant,
}

impl Boost {
    /// `BST_EN` on RMT channel 2, idle low: the pin stays low.
    pub fn new(creator: ChannelCreator<'static, Blocking, 2>) -> Option<Self> {
        let config = TxChannelConfig::default()
            .with_clk_divider(1)
            .with_idle_output_level(Level::Low)
            .with_idle_output(true)
            .with_carrier_modulation(false);
        // SAFETY: GPIO53 is `power::LedPower`'s, which only ever drives it low; the RMT takes the
        // pad's output here, and `LedPower::power_down` takes it back for the GPIO, low, from the
        // `PWR_SRC` interrupt.
        let pin = unsafe { GPIO53::steal() };
        let channel = match creator.configure_tx(&config) {
            Ok(c) => c.with_pin(pin),
            Err(e) => {
                log::error!("boost: RMT channel 2: {e:?}; no LED supply");
                return None;
            }
        };
        // SAFETY: reads GPIO53's routing, which `with_pin` has just set to RMT channel 2.
        let routing = unsafe { esp32p4::GPIO::steal() }
            .func_out_sel_cfg(BST_EN_GPIO)
            .read()
            .bits();
        RMT_ROUTE.store(routing, Ordering::Relaxed);
        Some(Self {
            out: Some(Out::Off {
                channel,
                since: Instant::now(),
            }),
            duty: 0,
            target: 0,
            last_step: Instant::now(),
        })
    }

    pub fn is_on(&self) -> bool {
        matches!(self.out, Some(Out::On { .. }))
    }

    /// Starts the loop at `ticks` from off. On an RMT error the boost stays off.
    pub fn begin(&mut self, ticks: u16) -> Result<(), &'static str> {
        let Some(Out::Off { channel, since }) = self.out.take() else {
            return Err("not off");
        };
        if ticks >= PERIOD && !route(Pad::High) {
            self.out = Some(Out::Off { channel, since });
            return Err("locked off until reset: PoE was lost, or a firmware update ran");
        }
        match channel
            .transmit_continuously(&[code(ticks), PulseCode::end_marker()], LoopMode::Infinite)
        {
            Ok(tx) => {
                self.out = Some(Out::On {
                    tx,
                    since: Instant::now(),
                });
                self.duty = ticks;
                self.last_step = Instant::now();
                DUTY.store(ticks, Ordering::Relaxed);
                Ok(())
            }
            Err((e, channel)) => {
                route(Pad::Low);
                route(Pad::Rmt);
                log::error!("boost: RMT start: {e:?}");
                self.out = Some(Out::Off { channel, since });
                Err("RMT start failed")
            }
        }
    }

    pub fn off(&mut self) {
        route(Pad::Low);
        if let Some(Out::On { tx, .. }) = self.out.take() {
            let channel = match tx.stop() {
                Ok(c) => c,
                Err((e, c)) => {
                    log::error!("boost: RMT stop: {e:?}");
                    c
                }
            };
            self.out = Some(Out::Off {
                channel,
                since: Instant::now(),
            });
        }
        route(Pad::Rmt);
        self.duty = 0;
        self.target = 0;
        DUTY.store(0, Ordering::Relaxed);
    }

    #[cfg(any(feature = "led-test", not(feature = "boost-test")))]
    pub fn duty(&self) -> u16 {
        self.duty
    }

    /// Moves a running boost to `ticks` at once, for the headroom loop's small steps.
    #[cfg(any(feature = "led-test", not(feature = "boost-test")))]
    pub fn hold(&mut self, ticks: u16) {
        if self.is_on() {
            self.target = ticks;
            if ticks != self.duty {
                self.write(ticks);
            }
        }
    }

    fn write(&mut self, ticks: u16) {
        // SAFETY: channel 2's RAM belongs to the loop `self.out` runs; one aligned 32-bit
        // store replaces its only code, which the RMT rereads every period.
        unsafe { ptr::write_volatile(CH2_CODE, code(ticks).0) };
        route(if ticks >= PERIOD { Pad::High } else { Pad::Rmt });
        self.duty = ticks;
        DUTY.store(ticks, Ordering::Relaxed);
    }
}
