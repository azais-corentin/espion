//! D1, the Yongyu YY-0807BRGK26 status LED (WS2812-type, one LED, no chain) on GPIO13, driven by
//! an RMT TX channel (`docs/hardware/firmware-rules.md` FW-21).
//!
//! - RMT counter at 40 MHz (25 ns ticks). Bits of 0.95 µs: a 0 is 0.325 µs high then 0.625 µs
//!   low, a 1 is 0.625 µs high then 0.325 µs low, each time 25 ns inside the datasheet's
//!   ± 0.05 µs window; at least 80 µs low between frames latches the colour.
//! - 24 bits MSB first in the order [`ORDER`]: G, R, B by the datasheet (p.7), against the
//!   part's name; first-board check MCU 7 confirms it.
//!
//! At boot D1 shows red, green, blue and white at full scale for [`CYCLE_STEP`] each, logging
//! each colour as it is sent. Then it shows the board's state: white (dim) while the boot
//! sequence runs, then green = every check passed, red = a check failed, amber = running on
//! USB only and nothing failed; a blue blink once a second while the Ethernet link is up.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embassy_time::{Duration, Instant, Timer};
use esp_hal::Blocking;
use esp_hal::gpio::Level;
use esp_hal::peripherals::GPIO13;
use esp_hal::rmt::{Channel, ChannelCreator, PulseCode, Tx, TxChannelConfig, TxChannelCreator};

use crate::report::{self, Verdict};
use crate::{check, power};

/// The RMT counter clock `main` sets up: 25 ns per tick.
pub const RMT_MHZ: u32 = 40;
/// 0.325 µs in ticks.
const T_SHORT: u16 = 13;
/// 0.625 µs in ticks.
const T_LONG: u16 = 25;
/// Latch time between frames (≥ 80 µs, p.6).
const LATCH: Duration = Duration::from_micros(100);
/// How long each colour of the boot cycle shows.
const CYCLE_STEP: Duration = Duration::from_millis(80);
/// The level of the status colours (of 255): readable, not glaring (lowered on the first board, 2026-12-12).
const STATUS_LEVEL: u8 = 16;

/// Whether the Ethernet link is up (set by the network task).
pub static LINK_UP: AtomicBool = AtomicBool::new(false);

/// How long [`identify`] flashes D1.
const IDENTIFY: Duration = Duration::from_secs(10);
/// Until when D1 flashes, ms since boot.
static IDENTIFY_UNTIL: AtomicU32 = AtomicU32::new(0);

/// Flashes D1 white and blue at full level for [`IDENTIFY`], so that the board can be told apart.
pub fn identify() {
    let until = (Instant::now() + IDENTIFY).as_millis() as u32;
    IDENTIFY_UNTIL.store(until, Ordering::Relaxed);
}

/// One of D1's three channels.
#[derive(Clone, Copy)]
enum Ch {
    R,
    G,
    B,
}

/// The order D1 takes its three bytes in.
const ORDER: [Ch; 3] = [Ch::G, Ch::R, Ch::B];

/// A colour, one byte per channel (PWM level, 0 off .. 255 full).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    fn channel(self, ch: Ch) -> u8 {
        match ch {
            Ch::R => self.0,
            Ch::G => self.1,
            Ch::B => self.2,
        }
    }

    fn scaled(self, level: u8) -> Self {
        let s = |c: u8| ((u16::from(c) * u16::from(level)) / 255) as u8;
        Self(s(self.0), s(self.1), s(self.2))
    }
}

const RED: Rgb = Rgb(255, 0, 0);
const GREEN: Rgb = Rgb(0, 255, 0);
const BLUE: Rgb = Rgb(0, 0, 255);
const WHITE: Rgb = Rgb(255, 255, 255);
const AMBER: Rgb = Rgb(255, 120, 0);

/// D1 on its RMT channel.
pub struct StatusLed {
    /// `None` only if a transmission failed and the driver kept the channel.
    channel: Option<Channel<'static, Blocking, Tx>>,
    shown: Option<Rgb>,
}

impl StatusLed {
    /// Sets up RMT channel 0 on GPIO13, idle low.
    pub fn new(
        creator: ChannelCreator<'static, Blocking, 0>,
        pin: GPIO13<'static>,
    ) -> Result<Self, esp_hal::rmt::ConfigError> {
        let config = TxChannelConfig::default()
            .with_clk_divider(1)
            .with_idle_output_level(Level::Low)
            .with_idle_output(true)
            .with_carrier_modulation(false);
        let channel = creator.configure_tx(&config)?.with_pin(pin);
        Ok(Self {
            channel: Some(channel),
            shown: None,
        })
    }

    /// Sends `rgb` (24 bits, 23 µs, sent blocking) and waits the latch time. Does nothing if
    /// D1 already shows it.
    pub async fn show(&mut self, rgb: Rgb) -> Result<(), esp_hal::rmt::Error> {
        if self.shown == Some(rgb) {
            return Ok(());
        }
        let mut codes = [PulseCode::end_marker(); 25];
        let mut i = 0;
        for ch in ORDER {
            let byte = rgb.channel(ch);
            for bit in (0..8).rev() {
                codes[i] = if byte & (1 << bit) != 0 {
                    PulseCode::new(Level::High, T_LONG, Level::Low, T_SHORT)
                } else {
                    PulseCode::new(Level::High, T_SHORT, Level::Low, T_LONG)
                };
                i += 1;
            }
        }
        let channel = self
            .channel
            .take()
            .ok_or(esp_hal::rmt::Error::InvalidArgument)?;
        let result = match channel.transmit(&codes) {
            Ok(tx) => tx.wait(),
            Err((e, ch)) => Err((e, ch)),
        };
        let (channel, result) = match result {
            Ok(ch) => (ch, Ok(())),
            Err((e, ch)) => (ch, Err(e)),
        };
        self.channel = Some(channel);
        result?;
        Timer::after(LATCH).await;
        self.shown = Some(rgb);
        Ok(())
    }
}

/// Starts the D1 task, or reports why it could not.
pub fn start(
    spawner: embassy_executor::Spawner,
    creator: ChannelCreator<'static, Blocking, 0>,
    pin: GPIO13<'static>,
) {
    match StatusLed::new(creator, pin) {
        Ok(led) => spawner.spawn(run(led).unwrap()),
        Err(e) => check!(
            Verdict::Fail,
            "d1.rmt",
            "board 17",
            "RMT set-up failed: {e:?}"
        ),
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "the D1 task's one poll function; its locals are never live together"
)]
#[embassy_executor::task]
async fn run(mut led: StatusLed) -> ! {
    let mut sent = 0u32;
    let mut failed = 0u32;
    for (name, rgb) in [
        ("red", RED),
        ("green", GREEN),
        ("blue", BLUE),
        ("white", WHITE),
    ] {
        match led.show(rgb).await {
            Ok(()) => sent += 1,
            Err(e) => {
                failed += 1;
                log::error!("d1: {name} not sent: {e:?}");
            }
        }
        log::info!(
            "d1 colour={name} bytes(G R B)={:02x} {:02x} {:02x}",
            rgb.1,
            rgb.0,
            rgb.2
        );
        Timer::after(CYCLE_STEP).await;
    }
    check!(
        if failed == 0 {
            Verdict::Info
        } else {
            Verdict::Fail
        },
        "d1.cycle",
        "board 17, MCU 7",
        "{sent} of 4 colours sent (red, green, blue, white): confirm on the board"
    );

    loop {
        let base = if !report::sequence_done() {
            WHITE
        } else if report::any_failed() {
            RED
        } else if !power::on_poe() {
            AMBER
        } else {
            GREEN
        };
        let blink = LINK_UP.load(Ordering::Relaxed) && Instant::now().as_millis() % 1000 < 100;
        let now = Instant::now().as_millis() as u32;
        let rgb = if now < IDENTIFY_UNTIL.load(Ordering::Relaxed) {
            if now % 300 < 150 { WHITE } else { BLUE }
        } else {
            if blink { BLUE } else { base }.scaled(STATUS_LEVEL)
        };
        if led.show(rgb).await.is_err() {
            led.shown = None;
        }
        Timer::after(Duration::from_millis(50)).await;
    }
}
