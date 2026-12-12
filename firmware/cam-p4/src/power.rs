//! `PWR_SRC` and the LED supply controls (`docs/hardware/firmware-rules.md` FW-5 to FW-8).
//!
//! - `PWR_SRC` (GPIO2) is the TPS2121's open-drain ST through R29: high = PoE, low = USB. An
//!   input with the internal pull-up off, never driven (FW-5).
//! - `LED_EN` (GPIO11) and `BST_EN` (GPIO53) are owned by [`LedPower`], whose only operations
//!   drive them low. Bring-up mode never raises them; the boost and LED tests come later.
//! - Every `PWR_SRC` edge interrupts. On a falling edge (PoE lost) the interrupt handler runs
//!   FW-7's PoE-loss power-down at once, `LED_EN` low then `BST_EN` low, before anything else;
//!   [`monitor`] then logs the edge.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use esp_hal::gpio::{Event, Input, InputConfig, Io, Level, Output, OutputConfig, Pull};
use esp_hal::handler;
use esp_hal::peripherals::{GPIO2, GPIO11, GPIO53};
use esp_hal::time::Instant;

use crate::report::Verdict;
use crate::{check, cpu, event};

/// The LED supply controls, held low. The type has no way to raise either pin.
pub struct LedPower {
    led_en: Output<'static>,
    bst_en: Output<'static>,
}

impl LedPower {
    /// Takes both pins and drives them low (`LED_EN` first).
    pub fn new(led_en: GPIO11<'static>, bst_en: GPIO53<'static>) -> Self {
        let led_en = Output::new(led_en, Level::Low, OutputConfig::default());
        let bst_en = Output::new(bst_en, Level::Low, OutputConfig::default());
        Self { led_en, bst_en }
    }

    /// FW-7's power-down: `LED_EN` low, then `BST_EN` low, back to back.
    pub fn power_down(&mut self) {
        self.led_en.set_low();
        self.bst_en.set_low();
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
    let poe = pin.is_high();
    ON_POE.store(poe, Ordering::Relaxed);
    check!(
        Verdict::Info,
        "pwr.src",
        "board 3, 4",
        "PWR_SRC={} ({})",
        u8::from(poe),
        if poe { "PoE" } else { "USB" }
    );
    io.set_interrupt_handler(gpio_handler);
    critical_section::with(|cs| {
        pin.listen(Event::AnyEdge);
        PWR_SRC.borrow_ref_mut(cs).replace(pin);
        LED_POWER.borrow_ref_mut(cs).replace(led_power);
    });
    spawner.spawn(monitor().unwrap());
}

/// The GPIO interrupt (shared by every pin; esp-hal's own handler wakes the async waits after
/// this one). `PWR_SRC` first, for the power-down's latency, then the camera's STROBE edges.
#[handler]
fn gpio_handler() {
    let entry = cpu::mcycle();
    critical_section::with(|cs| {
        let mut slot = PWR_SRC.borrow_ref_mut(cs);
        let Some(pin) = slot.as_mut() else { return };
        if !pin.is_interrupt_set() {
            return;
        }
        let poe = pin.is_high();
        let power_down_cycles = if poe {
            0
        } else {
            if let Some(led) = LED_POWER.borrow_ref_mut(cs).as_mut() {
                led.power_down();
            }
            cpu::mcycle().wrapping_sub(entry)
        };
        pin.clear_interrupt();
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
