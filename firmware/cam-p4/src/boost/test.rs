//! The boost under host control, for its first-board checks with the LEDs off (feature
//! `boost-test`): on USB power alone it suspends FW-6 for `BST_EN` (user decision 2026-12-12);
//! `LED_EN` stays low, but in the `led-test` build's pulses.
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

#[cfg(feature = "led-test")]
use cam_logic::headroom;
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
use esp_hal::rmt::ChannelCreator;
use static_cell::ConstStaticCell;

use super::{Boost, Out, PERIOD, RAMP_STEP, START_TICKS};
use crate::{adc, event, power};

/// The command port (a bring-up port, not the camera stream's).
pub const PORT: u16 = 5010;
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

impl Boost {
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

    /// One ramp tick up, when due.
    fn step(&mut self) {
        if self.is_on() && self.duty < self.target && self.last_step.elapsed() >= RAMP_STEP {
            self.last_step = Instant::now();
            self.write(self.duty + 1);
        }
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

/// Spawns the command service on RMT channel 2.
pub fn start(
    spawner: Spawner,
    stack: Stack<'static>,
    creator: ChannelCreator<'static, Blocking, 2>,
) {
    if let Some(boost) = Boost::new(creator) {
        spawner.spawn(service(stack, boost).unwrap());
    }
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
