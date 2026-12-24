//! `PWR_SRC` and the LED supply controls (`docs/hardware/firmware-rules.md` FW-5 to FW-8).
//!
//! - `PWR_SRC` (GPIO2) is the TPS2121's open-drain ST through R29: high = PoE, low = USB. An
//!   input with the internal pull-up off, never driven (FW-5).
//! - `LED_EN` (GPIO11) and `BST_EN` (GPIO53) are owned by [`LedPower`]. The boot checks only
//!   drive them low, and let go of `BST_EN` once for a few ms to check its float level. `BST_EN` carries the boost's PWM
//!   ([`crate::boost`]) through the RMT, which the power-down takes the pad back from. `LED_EN` goes high through ETM only,
//!   for one pulse at a time (`crate::leds`, [`gate`]), or in the `led-test` build ([`crate::led`], [`set_led_en`]).
//! - Every `PWR_SRC` edge interrupts. On a falling edge (PoE lost) the interrupt handler runs
//!   FW-7's PoE-loss power-down at once, `LED_EN` low then `BST_EN` low, before anything else;
//!   [`monitor`] then logs the edge.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use esp_hal::gpio::{Event, Input, InputConfig, Io, Level, Output, OutputConfig, Pull};
use esp_hal::handler;
use esp_hal::interrupt::Priority;
use esp_hal::peripherals::{GPIO2, GPIO11, GPIO53};
use esp_hal::ram;
use esp_hal::time::Instant;

use crate::report::Verdict;
use crate::{check, cpu, event};

/// The LED supply controls, low from the start.
pub struct LedPower {
    led_en: Output<'static>,
    bst_en: Output<'static>,
}

/// GPIO matrix output signal 256: the pad follows the GPIO's own output register
/// (esp-metadata-generated 0.5.3, esp32p4 `OutputSignal::GPIO`).
pub(crate) const SIGNAL_GPIO: u16 = 256;
/// `PWR_SRC`'s GPIO.
#[cfg(not(feature = "boost-test"))]
const PWR_SRC_GPIO: u8 = 2;
/// `LED_EN`'s GPIO.
pub(crate) const LED_EN_GPIO: u8 = 11;
/// `BST_EN`'s GPIO.
pub(crate) const BST_EN_GPIO: usize = 53;

/// The ETM channel that raises `LED_EN` with `XVS` (`crate::leds`), and whether it is set up.
pub(crate) const ETM_LED_ON: u8 = 5;
static GATE_READY: AtomicBool = AtomicBool::new(false);

/// Set by the power-down and by [`force_off`]: the boost stays off until reset.
static BOOST_LOCKOUT: AtomicBool = AtomicBool::new(false);

/// Whether a power-down or an update has run since reset ([`crate::boost`] then keeps `BST_EN` low).
pub fn boost_locked() -> bool {
    BOOST_LOCKOUT.load(Ordering::Relaxed)
}

impl LedPower {
    /// Takes both pins and drives them low (`LED_EN` first).
    pub fn new(led_en: GPIO11<'static>, bst_en: GPIO53<'static>) -> Self {
        let led_en = Output::new(led_en, Level::Low, OutputConfig::default());
        let bst_en = Output::new(bst_en, Level::Low, OutputConfig::default());
        Self { led_en, bst_en }
    }

    /// FW-7's power-down: `LED_EN` low, then `BST_EN` low, back to back. `BST_EN` goes back to
    /// the GPIO (low) even while the RMT drives it with the boost's PWM; the boost then stays
    /// off until reset.
    pub fn power_down(&mut self) {
        close_gate();
        self.led_en.set_low();
        self.bst_en.set_low();
        // SAFETY: GPIO53's output routing belongs to this type; the RMT only borrows it
        // (`crate::boost`) and checks `boost_locked` before driving it again.
        let gpio = unsafe { esp32p4::GPIO::steal() };
        gpio.func_out_sel_cfg(BST_EN_GPIO)
            .write(|w| unsafe { w.out_sel().bits(SIGNAL_GPIO) });
        BOOST_LOCKOUT.store(true, Ordering::Relaxed);
    }
}

/// `LED_EN` low, then `BST_EN` low, and the boost locked off until reset, as on PoE loss: before a
/// flash write (FW-23), a restart, and in a panic. Register writes alone, so it works whoever
/// holds the pins.
pub fn force_off() {
    // SAFETY: the write-1-to-clear registers change no other pin; `BST_EN`'s routing goes back to
    // the GPIO as in [`LedPower::power_down`].
    let gpio = unsafe { esp32p4::GPIO::steal() };
    critical_section::with(|_| {
        BOOST_LOCKOUT.store(true, Ordering::Relaxed);
        close_gate();
        gpio.out_w1tc()
            .write(|w| unsafe { w.bits(1 << LED_EN_GPIO) });
        gpio.out1_w1tc()
            .write(|w| unsafe { w.bits(1 << (BST_EN_GPIO - 32)) });
        gpio.func_out_sel_cfg(BST_EN_GPIO)
            .write(|w| unsafe { w.out_sel().bits(SIGNAL_GPIO) });
    });
}

/// `LED_EN`'s ETM channel exists from now on, off.
#[cfg(not(feature = "boost-test"))]
pub fn gate_ready() {
    GATE_READY.store(true, Ordering::Relaxed);
}

/// Lets the next `XVS` raise `LED_EN`, or not: on PoE only, and with no power-down since reset
/// (FW-6, FW-7). Returns whether it will. A pulse going on keeps its `LED_EN`.
#[cfg(not(feature = "boost-test"))]
pub fn gate(open: bool) -> bool {
    critical_section::with(|_| {
        // SAFETY: a read of the pads' levels; write-1 registers of one channel, this module's.
        let (gpio, etm) = unsafe { (esp32p4::GPIO::steal(), esp32p4::SOC_ETM::steal()) };
        let poe = on_poe() && gpio.in_().read().bits() & (1 << PWR_SRC_GPIO) != 0;
        let open = open && poe && !boost_locked();
        if open {
            etm.ch_ena_ad0_set()
                .write(|w| unsafe { w.bits(1 << ETM_LED_ON) });
        } else {
            etm.ch_ena_ad0_clr()
                .write(|w| unsafe { w.bits(1 << ETM_LED_ON) });
        }
        open
    })
}

/// `LED_EN` low now; the next `XVS` may raise it as [`gate`] said.
#[cfg(not(feature = "boost-test"))]
pub fn drop_led_en() {
    // SAFETY: a write-1 register, and only this module's pad.
    unsafe { esp32p4::GPIO::steal() }
        .out_w1tc()
        .write(|w| unsafe { w.bits(1 << LED_EN_GPIO) });
}

/// `LED_EN` low at once, and no `XVS` raises it again before the next [`gate`].
pub fn close_gate() {
    // Before that the ETM may have no clock.
    if !GATE_READY.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: write-1 registers of one channel and one pad, this module's.
    unsafe {
        esp32p4::SOC_ETM::steal()
            .ch_ena_ad0_clr()
            .write(|w| w.bits(1 << ETM_LED_ON));
        esp32p4::GPIO::steal()
            .out_w1tc()
            .write(|w| w.bits(1 << LED_EN_GPIO));
    }
}

/// Whether `LED_EN` and `BST_EN` are both off: a flash write then needs no [`force_off`]. The
/// boost leaves `BST_EN` routed to its RMT channel, which idles low.
pub fn is_off() -> bool {
    // SAFETY: reads only.
    let gpio = unsafe { esp32p4::GPIO::steal() };
    let idle = gpio.func_out_sel_cfg(BST_EN_GPIO).read().out_sel().bits() == SIGNAL_GPIO;
    let idle = idle || crate::boost::is_off();
    idle && gpio.out().read().bits() & (1 << LED_EN_GPIO) == 0
        && gpio.out1().read().bits() & (1 << (BST_EN_GPIO - 32)) == 0
}

/// Drives `LED_EN` for [`crate::led`]. High only on PoE and with no power-down since reset
/// (FW-6, FW-7); returns whether the pin took the level.
#[cfg(feature = "led-test")]
#[ram]
pub fn set_led_en(cs: critical_section::CriticalSection<'_>, high: bool) -> bool {
    if high && (boost_locked() || !on_poe()) {
        return false;
    }
    match LED_POWER.borrow_ref_mut(cs).as_mut() {
        Some(led) => {
            led.led_en.set_level(high.into());
            true
        }
        None => false,
    }
}

/// One `PWR_SRC` edge as the interrupt handler saw it.
#[derive(Clone, Copy)]
struct Edge {
    /// The level after the edge: high = PoE.
    poe: bool,
    /// When the handler ran.
    at: Instant,
    /// Cycles from the handler's entry to both LED controls low (falling edges).
    power_down_cycles: u32,
}

static PWR_SRC: Mutex<RefCell<Option<Input<'static>>>> = Mutex::new(RefCell::new(None));
static LED_POWER: Mutex<RefCell<Option<LedPower>>> = Mutex::new(RefCell::new(None));
static EDGES: Channel<CriticalSectionRawMutex, Edge, 8> = Channel::new();
static EDGES_LOST: AtomicBool = AtomicBool::new(false);
static ON_POE: AtomicBool = AtomicBool::new(false);
/// `PWR_SRC` edges since reset.
static EDGE_COUNT: AtomicU32 = AtomicU32::new(0);
/// Most `PWR_SRC` edges of a self-test: a cable plugged in or pulled out meanwhile gives one.
const EDGES_MAX: u32 = 2;

/// Whether the board runs on PoE (the last `PWR_SRC` level seen).
pub fn on_poe() -> bool {
    ON_POE.load(Ordering::Relaxed)
}

/// Reads `PWR_SRC`, logs it, arms the edge interrupt with the PoE-loss power-down and spawns
/// [`monitor`]. `led_power` moves into the interrupt handler's keeping.
pub fn start(
    spawner: embassy_executor::Spawner,
    io: &mut Io<'static>,
    pwr_src: GPIO2<'static>,
    led_power: LedPower,
) {
    // `Input::new` selects the pad's GPIO function (IO MUX function 0 is MTCK) and turns the
    // pull-up the pad has after reset off.
    let mut pin = Input::new(pwr_src, InputConfig::default().with_pull(Pull::None));
    io.set_interrupt_handler(gpio_handler);
    let poe = critical_section::with(|cs| {
        // Armed before the reading: an edge after it interrupts.
        pin.listen(Event::AnyEdge);
        let poe = pin.is_high();
        ON_POE.store(poe, Ordering::Relaxed);
        PWR_SRC.borrow_ref_mut(cs).replace(pin);
        LED_POWER.borrow_ref_mut(cs).replace(led_power);
        poe
    });
    check!(
        Verdict::Info,
        "pwr.src",
        "board 3, 4",
        "PWR_SRC={} ({})",
        u8::from(poe),
        if poe { "PoE" } else { "USB" }
    );
    spawner.spawn(monitor().unwrap());
}

/// Judges `PWR_SRC`'s edges since reset: a mux that goes back and forth between PoE and USB has a
/// weak `+5V_POE` or a bad threshold divider. Before each summary, so the second one also covers
/// the time the link takes.
pub fn check_stable() {
    let edges = EDGE_COUNT.load(Ordering::Relaxed);
    check!(
        Verdict::of(edges <= EDGES_MAX),
        "pwr.stable",
        "board 3, 4",
        "PWR_SRC changed {edges} times since reset (at most {EDGES_MAX}), now {}",
        if on_poe() { "PoE" } else { "USB" }
    );
}

/// Drives `BST_EN`'s pad at its output level (low), or lets go of it, for [`crate::adc`]'s check
/// of its float level. Its level and routing stay the GPIO's, so a power-down in between holds.
pub fn drive_bst_en(drive: bool) {
    let bit = 1 << (BST_EN_GPIO - 32);
    // SAFETY: write-1 registers, and only GPIO53's output enable changes, which `LedPower` sets
    // once, at boot.
    let gpio = unsafe { esp32p4::GPIO::steal() };
    if drive {
        gpio.enable1_w1ts().write(|w| unsafe { w.bits(bit) });
    } else {
        gpio.enable1_w1tc().write(|w| unsafe { w.bits(bit) });
    }
}

/// The GPIO interrupt (shared by every pin; esp-hal's own handler wakes the async waits after
/// this one). `PWR_SRC` first, for the power-down's latency, then the camera's STROBE edges.
/// In RAM: neither waits for flash. Above Ethernet, JPEG and the strip receiver, so that a
/// power-down waits for critical sections only (FW-7).
#[handler(priority = Priority::Priority3)]
#[ram]
fn gpio_handler() {
    let entry = cpu::mcycle();
    critical_section::with(|cs| {
        let mut slot = PWR_SRC.borrow_ref_mut(cs);
        let Some(pin) = slot.as_mut() else { return };
        if !pin.is_interrupt_set() {
            return;
        }
        // Before the level: an edge after the reading then interrupts again.
        pin.clear_interrupt();
        let poe = pin.is_high();
        let power_down_cycles = if poe {
            0
        } else {
            if let Some(led) = LED_POWER.borrow_ref_mut(cs).as_mut() {
                led.power_down();
            }
            cpu::mcycle().wrapping_sub(entry)
        };
        EDGE_COUNT.fetch_add(1, Ordering::Relaxed);
        ON_POE.store(poe, Ordering::Relaxed);
        let edge = Edge {
            poe,
            at: Instant::now(),
            power_down_cycles,
        };
        if EDGES.try_send(edge).is_err() {
            EDGES_LOST.store(true, Ordering::Relaxed);
        }
    });
    critical_section::with(crate::camera::on_gpio);
}

/// Logs every `PWR_SRC` edge.
#[embassy_executor::task]
async fn monitor() -> ! {
    loop {
        let e = EDGES.receive().await;
        let t_us = e.at.duration_since_epoch().as_micros();
        if e.poe {
            event!("pwr.src", "USB -> PoE at t={t_us} us");
        } else {
            event!(
                "pwr.src",
                "PoE -> USB at t={t_us} us; LED_EN, BST_EN low {} ns after the handler's entry",
                cpu::cycles_to_ns(e.power_down_cycles)
            );
        }
        if EDGES_LOST.swap(false, Ordering::Relaxed) {
            event!("pwr.src", "edges lost (more than 8 between two logs)");
        }
    }
}
