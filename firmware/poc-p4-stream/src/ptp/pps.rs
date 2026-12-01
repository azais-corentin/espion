//! The EMAC's PPS0 on [`GPIO`] (header pin 32), its edges captured through ETM by TG1
//! timer 0: GPIO ETM event channel 0 on the pad's own input path → ETM channel 0 → the
//! timer's capture task. A task polls the capture latch and keeps the statistics the camera
//! stream's state reports ([`state`]).

use core::cell::Cell;

use critical_section::Mutex;
use embassy_time::{Duration, Timer};
use esp_hal::gpio::{AnyPin, Flex, OutputSignal};
use esp32p4_etm::{CaptureTimer, Divider, Edge, Etm, GpioEvent, TimerClock, TimerIndex, pad_input};

/// The pad PPS0 drives: GPIO22, header pin 32 (free on this board: `poc-p4-eth`'s README,
/// "Marker pins"); the loop-back pad is GPIO23, pin 31.
pub const GPIO: u8 = 22;
/// `PPSCTRL0` in normal runs: 4, a 16 Hz square wave in binary rollover, its falling edge on
/// every 1/16 s of the PTP clock.
pub const CTRL: u8 = 4;
/// The captured edge: the falling one, on the period boundary in binary rollover.
pub const EDGE: Edge = Edge::Falling;
/// The capture timer's clock: PLL_F80M / 2, 25 ns.
pub const CLOCK: TimerClock = TimerClock::PllF80m;
/// Its divider.
pub const DIVIDER: u32 = 2;
/// How often the task looks at the latch: well inside the shortest period it must follow.
const POLL: Duration = Duration::from_millis(20);

/// PPS0's pad: input enabled (the capture's GPIO event reads it), driven by the EMAC's
/// `EMAC_PTP_PPS` output signal (243) through the GPIO matrix.
pub fn pad() -> Flex<'static> {
    // SAFETY: GPIO22 is used by nothing else in this firmware, and on the board only by the
    // 40-pin header.
    let mut pad = Flex::new(unsafe { AnyPin::steal(GPIO) });
    pad.set_input_enable(true);
    pad.set_output_enable(true);
    OutputSignal::EMAC_PTP_PPS.connect_to(&pad);
    pad
}

/// The capture set-up: ETM channel `etm_channel` from GPIO ETM event channel
/// `event_channel` (`gpio`, `edge`) to `timer`'s capture task.
///
/// # Safety
///
/// Nothing else uses those channels or the pad's GPIO ETM event selection.
pub unsafe fn capture(
    etm: Etm,
    timer: &CaptureTimer,
    etm_channel: u8,
    event_channel: u8,
    gpio: u8,
    edge: Edge,
) -> GpioEvent {
    // SAFETY: the caller owns the channels; the pad's input enable only adds a reader.
    let event = unsafe {
        pad_input(gpio);
        GpioEvent::new(event_channel, gpio, edge)
    };
    let ch = etm.channel(etm_channel);
    ch.connect(event.event(), timer.capture_task());
    ch.enable();
    event
}

#[derive(Clone, Copy)]
struct Stats {
    captures: u32,
    min: u32,
    max: u32,
}

static STATS: Mutex<Cell<Stats>> = Mutex::new(Cell::new(Stats {
    captures: 0,
    min: 0,
    max: 0,
}));

/// Captures since boot (wrapping); the statistics are not reset.
pub fn captures() -> u32 {
    critical_section::with(|cs| STATS.borrow(cs).get().captures)
}

/// The PPS part of the camera stream's state: the spacing covers the captures since the
/// previous call, each against the capture before it; 0 when there was no such pair.
pub fn state() -> espion_proto::cam::PpsState {
    let s = critical_section::with(|cs| {
        let s = STATS.borrow(cs).get();
        STATS.borrow(cs).set(Stats {
            min: 0,
            max: 0,
            ..s
        });
        s
    });
    espion_proto::cam::PpsState {
        gpio: GPIO,
        mode: espion_proto::cam::PpsMode::Fixed { ctrl: CTRL },
        tick_ps: esp32p4_etm::tick_ps(CLOCK, Divider::new(DIVIDER).unwrap()),
        captures: s.captures,
        spacing_min_ticks: s.min,
        spacing_max_ticks: s.max,
    }
}

/// Routes PPS0 to [`GPIO`], sets up the capture of its rising edges and spawns the task that
/// follows them. Call once, after the PTP clock started (with [`CTRL`] set).
pub fn start(spawner: embassy_executor::Spawner) {
    let pad = pad();
    // SAFETY: the ETM, TG1 timer 0 and GPIO ETM event channel 0 belong to this module from
    // here on (the boot checks that also use them have finished).
    let (timer, event) = unsafe {
        let etm = Etm::new();
        let timer = CaptureTimer::new(TimerIndex::T0, CLOCK, Divider::new(DIVIDER).unwrap());
        let event = capture(etm, &timer, 0, 0, GPIO, EDGE);
        (timer, event)
    };
    spawner.spawn(task(timer, pad, event).unwrap());
}

#[embassy_executor::task]
async fn task(timer: CaptureTimer, _pad: Flex<'static>, _event: GpioEvent) -> ! {
    // Nothing else updates the latch, so a new value is a capture.
    let mut last = timer.latched();
    let mut prev: Option<u64> = None;
    loop {
        Timer::after(POLL).await;
        let v = timer.latched();
        if v == last {
            continue;
        }
        last = v;
        let spacing = prev.map(|p| v.wrapping_sub(p).min(u32::MAX as u64) as u32);
        prev = Some(v);
        critical_section::with(|cs| {
            let mut s = STATS.borrow(cs).get();
            s.captures = s.captures.wrapping_add(1);
            if let Some(d) = spacing {
                s.min = if s.min == 0 { d } else { s.min.min(d) };
                s.max = s.max.max(d);
            }
            STATS.borrow(cs).set(s);
        });
    }
}
