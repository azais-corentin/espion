//! The boost converter (U10 TPS61170) under host control, for its first-board checks with the
//! LEDs off. Feature `boost-test` only: on USB power alone it suspends FW-6 for `BST_EN`
//! (user decision 2026-12-12); `LED_EN` stays low throughout.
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
//! Commands, one ASCII datagram each on UDP [`PORT`] (`host/espion-bringup boost`):
//! - `duty <ticks>` (1..=800): from off, the PWM starts at [`START_TICKS`] (or the target if
//!   lower), the duty that targets the idle level (`+5V` minus D3), so the bank does not charge
//!   at the current limit; it then moves one tick per [`RAMP_STEP`] towards the target. A
//!   tick is 0.125 % of the duty, about 41 mV on +32V, so the bank charges at about 10 V/s,
//!   a few mA. Going down, the duty steps at once: only the feedback divider and the string
//!   bleed the bank (minutes).
//! - `start`: FW-8's production start from shutdown, `BST_EN` steady high (duty 1) at once,
//!   with `LED_K_SENSE` sampled every [`CAPTURE_EVERY`] for [`CAPTURE_FOR`]. Refused unless
//!   the boost has been off for [`OFF_MIN`] (the TPS61170 is in shutdown).
//! - `off`: the pad to the GPIO, low, at once; then the PWM stopped and the pad back on the
//!   RMT, at its idle level (low).
//! - `ping`: nothing but the reply.
//!
//! Every datagram is answered: `ok state=<off|ramp|on> duty=<ticks> target=<ticks>
//! ledk=<mV> pin=<mV> ms=<ms in this state>`, or `err <reason>` and the same fields.
//! Without a datagram for [`WATCHDOG`] the boost goes off, also in the middle of a long burst of
//! the `led-test` build ([`attended`]). After a `PWR_SRC` falling edge
//! (FW-6, FW-7) the interrupt handler has already forced `BST_EN` low; the boost then stays
//! off until reset.

use core::fmt::{self, Write as _};
#[cfg(feature = "led-test")]
use core::pin::pin;
use core::ptr;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};

use embassy_executor::Spawner;
#[cfg(feature = "led-test")]
use embassy_futures::{
    poll_once,
    select::{Either, select},
};
use embassy_net::Stack;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_hal::Blocking;
use esp_hal::gpio::Level;
use esp_hal::peripherals::GPIO53;
use esp_hal::rmt::{
    CHANNEL_RAM_SIZE, Channel, ChannelCreator, ContinuousTxTransaction, LoopMode, PulseCode, Tx,
    TxChannelConfig, TxChannelCreator,
};
use static_cell::ConstStaticCell;

#[cfg(feature = "led-test")]
use crate::headroom;
use crate::power::{BST_EN_GPIO, SIGNAL_GPIO};
use crate::{adc, event, power};

/// The command port (a bring-up port, not the camera stream's).
pub const PORT: u16 = 5010;
/// RMT ticks per PWM period: 40 MHz / 50 kHz (FW-8).
pub const PERIOD: u16 = 800;
/// The shortest low phase the RMT loop keeps running with, in ticks.
const LOW_MIN: u16 = 2;
/// The duty a start from off begins at: 0.15 × Vout(duty 1) ≈ 4.9 V, just above the idle
/// level, so the bank does not charge at the current limit.
const START_TICKS: u16 = 120;
/// Time per duty tick while ramping up.
const RAMP_STEP: Duration = Duration::from_millis(4);
/// Off without a command for this long.
const WATCHDOG: Duration = Duration::from_secs(3);
/// Off time before `start`: the TPS61170 shuts down after CTRL low for > 2.5 ms (p.5).
const OFF_MIN: Duration = Duration::from_millis(3);
/// The start-up capture of `start`.
const CAPTURE_EVERY: Duration = Duration::from_millis(2);
const CAPTURE_FOR: Duration = Duration::from_millis(400);
const CAPTURE_SAMPLES: usize = 200;
/// `LED_K` reading counted as "stopped rising": within twice the ADC error (2 × 15 mV at the
/// pin, FW-7) times the divider ratio of the final value.
const SETTLED_MV: u32 = 2 * 15 * 11;
/// FW-22's between-pulse floor, V(`LED_K`) = 1 V.
const FLOOR_MV: u32 = 1000;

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
pub fn status() -> Status {
    Status(DUTY.load(Ordering::Relaxed))
}

/// `boost=off` or `boost=<ticks>/800`.
pub struct Status(u16);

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
    fn is_on(&self) -> bool {
        matches!(self.out, Some(Out::On { .. }))
    }

    fn since(&self) -> Instant {
        match &self.out {
            Some(Out::Off { since, .. } | Out::On { since, .. }) => *since,
            None => Instant::now(),
        }
    }

    fn state(&self) -> &'static str {
        match (&self.out, self.duty == self.target) {
            (Some(Out::On { .. }), true) => "on",
            (Some(Out::On { .. }), false) => "ramp",
            _ => "off",
        }
    }

    /// Starts the loop at `ticks` from off. On an RMT error the boost stays off.
    fn begin(&mut self, ticks: u16) -> Result<(), &'static str> {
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

    /// `duty <ticks>`.
    fn set(&mut self, ticks: u16) -> Result<(), &'static str> {
        if !(1..=PERIOD).contains(&ticks) {
            return Err("duty out of 1..=800");
        }
        self.target = ticks;
        if self.is_on() {
            if ticks < self.duty {
                self.write(ticks);
            }
            Ok(())
        } else {
            self.begin(ticks.min(START_TICKS))
        }
    }

    /// `start`: steady high from shutdown.
    fn start(&mut self) -> Result<(), &'static str> {
        match &self.out {
            Some(Out::Off { since, .. }) if since.elapsed() >= OFF_MIN => {}
            Some(Out::Off { .. }) => return Err("off for less than 3 ms"),
            _ => return Err("not off"),
        }
        self.target = PERIOD;
        self.begin(PERIOD)
    }

    fn off(&mut self) {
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

    /// One ramp tick up, when due.
    fn step(&mut self) {
        if self.is_on() && self.duty < self.target && self.last_step.elapsed() >= RAMP_STEP {
            self.last_step = Instant::now();
            self.write(self.duty + 1);
        }
    }

    #[cfg(feature = "led-test")]
    pub fn duty(&self) -> u16 {
        self.duty
    }

    /// Moves a running boost to `ticks` at once, for the headroom loop's small steps.
    #[cfg(feature = "led-test")]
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

/// Room for a reply: the text, or a chunk of a frame in the `led-test` build.
const REPLY_LEN: usize = if cfg!(feature = "led-test") { 968 } else { 192 };

/// A reply datagram.
struct Reply {
    buf: [u8; REPLY_LEN],
    len: usize,
}

impl Reply {
    const EMPTY: Self = Self {
        buf: [0; REPLY_LEN],
        len: 0,
    };
}

impl fmt::Write for Reply {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        let dst = self.buf.get_mut(self.len..end).ok_or(fmt::Error)?;
        dst.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Sets up RMT channel 2 on GPIO53 (idle low, so the pin stays low) and spawns the command
/// service.
pub fn start(
    spawner: Spawner,
    stack: Stack<'static>,
    creator: ChannelCreator<'static, Blocking, 2>,
) {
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
            log::error!("boost: RMT channel 2: {e:?}; boost test not started");
            return;
        }
    };
    // SAFETY: reads GPIO53's routing, which `with_pin` has just set to RMT channel 2.
    let routing = unsafe { esp32p4::GPIO::steal() }
        .func_out_sel_cfg(BST_EN_GPIO)
        .read()
        .bits();
    RMT_ROUTE.store(routing, Ordering::Relaxed);
    let boost = Boost {
        out: Some(Out::Off {
            channel,
            since: Instant::now(),
        }),
        duty: 0,
        target: 0,
        last_step: Instant::now(),
    };
    spawner.spawn(service(stack, boost).unwrap());
}

static RX_META: ConstStaticCell<[PacketMetadata; 4]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; 4]);
static TX_META: ConstStaticCell<[PacketMetadata; 4]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; 4]);
static RX_BUF: ConstStaticCell<[u8; 512]> = ConstStaticCell::new([0; 512]);
static TX_BUF: ConstStaticCell<[u8; 1024]> = ConstStaticCell::new([0; 1024]);

#[allow(
    clippy::large_stack_frames,
    reason = "the task's future lives in the executor's static task storage; the lint adds up its locals"
)]
#[embassy_executor::task]
async fn service(stack: Stack<'static>, mut boost: Boost) -> ! {
    let mut socket = UdpSocket::new(
        stack,
        RX_META.take(),
        RX_BUF.take(),
        TX_META.take(),
        TX_BUF.take(),
    );
    if let Err(e) = socket.bind(PORT) {
        log::error!("boost: bind UDP {PORT}: {e:?}");
    }
    event!(
        "boost",
        "boost-test build: BST_EN under host control on UDP {PORT} (FW-6 suspended on USB), LED_EN {}; watchdog {} s",
        if cfg!(feature = "led-test") {
            "high only in a `flash` (led-test)"
        } else {
            "low"
        },
        WATCHDOG.as_secs()
    );
    let mut last_cmd = Instant::now();
    let mut datagram = [0u8; 64];
    loop {
        let wait = if boost.is_on() && boost.duty < boost.target {
            RAMP_STEP
        } else {
            Duration::from_millis(100)
        };
        if let Ok(Ok((n, meta))) = with_timeout(wait, socket.recv_from(&mut datagram)).await {
            last_cmd = Instant::now();
            let cmd = core::str::from_utf8(&datagram[..n]).unwrap_or("").trim();
            let mut reply = Reply::EMPTY;
            #[cfg(feature = "led-test")]
            let chunk = crate::led::frame_chunk(cmd, &mut reply.buf).await;
            #[cfg(not(feature = "led-test"))]
            let chunk = None;
            if let Some(len) = chunk {
                reply.len = len;
            } else {
                #[cfg(feature = "led-test")]
                let (result, off) = attended(run(&mut boost, cmd), &socket).await;
                #[cfg(not(feature = "led-test"))]
                let (result, off) = (run(&mut boost, cmd).await, false);
                if off && boost.is_on() {
                    boost.off();
                    event!("boost", "off (host)");
                }
                // A long command must not count as the host's silence.
                last_cmd = Instant::now();
                let reading = read_led_k().await;
                let _ = match result {
                    Ok(()) => reply.write_str("ok"),
                    Err(why) => write!(reply, "err {why}"),
                };
                let _ = write!(
                    reply,
                    " state={} duty={} target={} ledk={} pin={} ms={}",
                    boost.state(),
                    boost.duty,
                    boost.target,
                    reading.led_k_mv,
                    reading.pin_mv,
                    boost.since().elapsed().as_millis()
                );
                #[cfg(feature = "led-test")]
                let _ = write!(reply, "{}", crate::led::status());
            }
            if let Err(e) = socket.send_to(&reply.buf[..reply.len], meta.endpoint).await {
                log::warn!("boost: reply: {e:?}");
            }
        }
        if boost.is_on() && power::boost_locked() {
            boost.off();
            event!(
                "boost",
                "off: PoE lost (FW-7) or a firmware update, locked off until reset"
            );
        }
        if boost.is_on() && last_cmd.elapsed() >= WATCHDOG {
            boost.off();
            event!(
                "boost",
                "off: no command for {} s (watchdog)",
                WATCHDOG.as_secs()
            );
        }
        boost.step();
    }
}

/// Runs a command to its end while answering the host with the progress of its burst. On `off`,
/// or after [`WATCHDOG`] without a datagram, the LEDs go off at once and the second value is
/// true: the boost is to go off too.
#[cfg(feature = "led-test")]
#[allow(
    clippy::large_stack_frames,
    reason = "awaited inside the service task's future, in static storage; the lint adds up its locals"
)]
async fn attended<R>(work: impl Future<Output = R>, socket: &UdpSocket<'_>) -> (R, bool) {
    let mut work = pin!(work);
    let mut off = false;
    let mut datagram = [0u8; 64];
    loop {
        let host = with_timeout(WATCHDOG, socket.recv_from(&mut datagram));
        match select(work.as_mut(), host).await {
            Either::First(result) => return (result, off),
            Either::Second(Ok(Ok((n, meta)))) => {
                if datagram[..n].trim_ascii() == b"off" {
                    crate::led::stop("stopped by the host");
                    off = true;
                }
                let mut reply = Reply::EMPTY;
                let _ = crate::led::progress(&mut reply);
                // Polled once: a full transmit buffer must not hold up `work`.
                let _ = poll_once(socket.send_to(&reply.buf[..reply.len], meta.endpoint));
            }
            Either::Second(Ok(Err(_))) => {}
            Either::Second(Err(_)) => {
                crate::led::stop("the host is silent");
                off = true;
            }
        }
    }
}

/// Runs one command.
#[allow(
    clippy::large_stack_frames,
    reason = "awaited inside the service task's future, in static storage; the lint adds up its locals"
)]
async fn run(boost: &mut Boost, cmd: &str) -> Result<(), &'static str> {
    let mut words = cmd.split_ascii_whitespace();
    match (words.next(), words.next()) {
        (Some("ping"), None) => Ok(()),
        (Some("off"), None) => {
            if boost.is_on() {
                boost.off();
                event!("boost", "off (host)");
            }
            Ok(())
        }
        _ if power::boost_locked() => {
            Err("locked off until reset: PoE was lost, or a firmware update ran")
        }
        (Some("duty"), Some(t)) => {
            let ticks = t.parse::<u16>().map_err(|_| "duty: not a number")?;
            let was_on = boost.is_on();
            boost.set(ticks)?;
            event!(
                "boost",
                "duty target {ticks}/{PERIOD}{}",
                if was_on {
                    ""
                } else {
                    " (PWM started at the idle-level duty)"
                }
            );
            Ok(())
        }
        (Some("start"), None) => {
            boost.start()?;
            capture_start().await;
            Ok(())
        }
        #[cfg(feature = "led-test")]
        (Some("up"), None) => {
            power_up(boost).await?;
            event!(
                "boost",
                "up for the headroom loop at duty {}/{PERIOD}",
                boost.duty
            );
            Ok(())
        }
        #[cfg(feature = "led-test")]
        (Some(word @ ("flash" | "dark" | "loop")), Some(us)) => {
            let number = |w: Option<&str>| {
                w.and_then(|w| w.parse::<u32>().ok())
                    .ok_or("flash, loop or dark <us> <count> <fps>")
            };
            let (us, count, fps) = (
                number(Some(us))?,
                number(words.next())?,
                number(words.next())?,
            );
            let steady = boost.is_on() && boost.duty == boost.target;
            let regulated = (word == "loop").then_some(boost);
            crate::led::flash(us, count, fps, word == "dark", steady, regulated).await
        }
        _ => Err("unknown command"),
    }
}

/// `up`: the low start of the headroom loop (FW-7, FW-22). Ramps one tick per [`RAMP_STEP`]
/// from the idle level until `LED_K` reaches [`headroom::START_MV`], at
/// [`headroom::DUTY_MIN`] or above. A bank still charged from before may read that at once.
#[cfg(feature = "led-test")]
async fn power_up(boost: &mut Boost) -> Result<(), &'static str> {
    let mut slot = adc::LED_K.lock().await;
    let k = slot.as_mut().ok_or("up: no ADC")?;
    if !boost.is_on() {
        boost.target = START_TICKS;
        boost.begin(START_TICKS)?;
    }
    boost.hold(boost.duty);
    loop {
        if power::boost_locked() {
            return Err("locked off until reset: PoE was lost, or a firmware update ran");
        }
        if boost.duty >= headroom::DUTY_MIN && k.read_one().led_k_mv >= headroom::START_MV {
            return Ok(());
        }
        if boost.duty >= headroom::DUTY_MAX {
            boost.off();
            return Err("up: LED_K under 3 V at duty 1: boost dead or string open (FW-7)");
        }
        Timer::after(RAMP_STEP).await;
        boost.hold(boost.duty + 1);
    }
}

/// `LED_K_SENSE` averaged, or zeros without the ADC.
async fn read_led_k() -> adc::Reading {
    match adc::LED_K.lock().await.as_mut() {
        Some(k) => k.read().await,
        None => adc::Reading {
            pin_mv: 0,
            led_k_mv: 0,
        },
    }
}

/// Samples `LED_K` through a `start`, then logs the time to FW-22's floor, the time it
/// stopped rising and the curve every 20 ms.
#[allow(
    clippy::large_stack_frames,
    reason = "awaited inside the service task's future, in static storage; the lint adds up its locals"
)]
async fn capture_start() {
    let mut samples = [0u16; CAPTURE_SAMPLES];
    let mut n = 0;
    {
        let mut slot = adc::LED_K.lock().await;
        let Some(k) = slot.as_mut() else { return };
        let t0 = Instant::now();
        while n < CAPTURE_SAMPLES && t0.elapsed() < CAPTURE_FOR {
            samples[n] = u16::try_from(k.read_one().led_k_mv).unwrap_or(u16::MAX);
            n += 1;
            Timer::after(CAPTURE_EVERY).await;
        }
    }
    let samples = &samples[..n];
    let tail = &samples[n.saturating_sub(10)..];
    let last = tail.iter().map(|&v| u32::from(v)).sum::<u32>() / tail.len().max(1) as u32;
    let every = CAPTURE_EVERY.as_millis() as usize;
    let floor_ms = samples
        .iter()
        .position(|&v| u32::from(v) >= FLOOR_MV)
        .map(|i| i * every);
    let settled_ms = (0..n)
        .find(|&i| {
            samples[i..]
                .iter()
                .all(|&v| u32::from(v).abs_diff(last) <= SETTLED_MV)
        })
        .map(|i| i * every);
    let mut curve = Reply::EMPTY;
    for v in samples.iter().step_by(10) {
        let _ = write!(curve, " {}", v / 100);
    }
    event!(
        "boost.start",
        "steady high from shutdown: LED_K reached the 1 V floor at {floor_ms:?} ms, settled (within {SETTLED_MV} mV) at {settled_ms:?} ms, {last} mV after {} ms; LED_K every 20 ms in 0.1 V:{}",
        n * every,
        core::str::from_utf8(&curve.buf[..curve.len]).unwrap_or("")
    );
}
