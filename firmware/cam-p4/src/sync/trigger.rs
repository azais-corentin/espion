//! The frame trigger: `XVS` rises at network time `T(k)` ([`cam_logic::servo`]), on every board at
//! the same instant.
//!
//! TG1 timer 0 does both halves, on one counter: ETM captures the PPS edges on it
//! ([`crate::pps`]), and its alarm raises `XVS` through ETM (alarm event → GPIO set task). So
//! the edge is made by hardware, to one 25 ns tick, and no other clock is involved. Software
//! only has to set the next alarm within a frame period of the last one; if it is late, that
//! frame is left out and the next one is on time.
//!
//! The same alarm reloads TG1 timer 1 with 0, and an edge of `STROBE` captures it. In a frame the
//! LEDs don't light it is the rising one: the latch then holds the sensor's latency from `XVS` to
//! the start of the exposure ([`LATENCY_READ`]). In a lit frame it is the falling one, which times
//! the LEDs' pulse (FW-9). The LEDs ([`crate::leds`]) take their part of each frame from here.
//! (At boot that timer measures `STROBE`'s width instead, [`crate::camera::time_strobe`];
//! [`Hardware::new`] takes it over.)
//!
//! One task ([`task`]) looks at the edges and the alarm every millisecond.

use core::cell::RefCell;

use cam_logic::budget::{
    ARM_AHEAD_NS, FRAME_END_MAX_NS, FRAME_END_MIN_NS, LEFT_OUT_NS, LOOK_NS, READ_FROM_NS,
    READ_TO_NS,
};
use cam_logic::servo::{Servo, TICK_NS, frame_ns};
use critical_section::Mutex;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::peripherals::GPIO7;
use esp32p4_emac_ptp::Reader;
use esp32p4_etm::ids::EventId;
use esp32p4_etm::{CaptureTimer, Etm, GpioAction, GpioTask, TimerTask};
use espion_proto::cam::FrameSync;

use crate::boost::Boost;
use crate::leds::{Gate, Leds};
use crate::{camera, power, pps::Pps, stream};

/// How often the task looks at the timers.
const TICK: Duration = Duration::from_micros(LOOK_NS as u64 / 1000);
/// An alarm is set at least this far ahead, ticks.
const MARGIN: u64 = ticks(ARM_AHEAD_NS);
/// `XVS`'s pad and the GPIO ETM task channel that sets it.
const XVS_GPIO: u8 = 7;
const XVS_TASK: u8 = 0;
/// ETM channels: the alarm to `XVS`, the alarm to timer 1's reload. (0 is the PPS's, 1 and 2
/// `STROBE`'s.)
const ETM_XVS: u8 = 3;
const ETM_LATENCY: u8 = 4;
/// Frame starts kept to be matched with their frames, which arrive less than one period later.
const STARTS: usize = 4;
/// When a frame ends, ticks after its trigger.
const FRAME_END: core::ops::Range<u64> = ticks(FRAME_END_MIN_NS)..ticks(FRAME_END_MAX_NS);
/// When the latency is read, ticks after the trigger. `STROBE` rises twice a trigger (measured:
/// 0.79 ms after it, the exposure, and again a readout later, at 4.76 ms), and the latch holds the
/// last rise.
const LATENCY_READ: core::ops::Range<u64> = ticks(READ_FROM_NS)..ticks(READ_TO_NS);
/// Triggers farther apart than this, ticks: at least one was left out.
const LEFT_OUT: u64 = ticks(LEFT_OUT_NS);

/// The timers and the way from the alarm to `XVS`.
pub struct Hardware {
    pps: Pps,
    etm: Etm,
    /// TG1 timer 1: `XVS` to `STROBE`.
    latency: CaptureTimer,
    reader: Reader,
    /// The capture timer's count at `Instant` 0, in ticks; both run from the crystal.
    tick0: i64,
    strobe_end: EventId,
}

/// One frame start.
#[derive(Clone, Copy)]
struct Start {
    k: u64,
    tick: u64,
    locked: bool,
    leds: Gate,
    /// Length of its STROBE pulse as set, ns.
    pulse_ns: u32,
    /// Timer 1 captures the edge of `STROBE` this frame wants.
    prepared: bool,
}

/// What the task keeps to itself. Its work takes up to half a millisecond, out of the flash cache:
/// too long to keep the interrupts waiting, the LEDs' above all.
struct Frames {
    servo: Servo,
    /// The alarm set, until it fires.
    armed: Option<Start>,
    last: Option<Start>,
    /// Timer 1's latch has been read for the last frame.
    read: bool,
}

/// What it shares with the camera stream; every access is one short critical section.
struct State {
    /// Frames are to be triggered.
    on: bool,
    /// Length of STROBE's pulses as set, ns.
    pulse_ns: u32,
    starts: [Option<Start>; STARTS],
    next_start: usize,
    latency_ns: Option<u32>,
    stats: Stats,
    tick0: i64,
}

/// Counts since boot, and the spread since the last [`stats`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// PPS edges captured.
    pub edges: u32,
    /// Frames triggered, and those left out because the alarm could not be set in time.
    pub triggered: u32,
    pub skipped: u32,
    /// The sensor's latency from `XVS` to `STROBE`, ns.
    pub latency_min: u32,
    pub latency_max: u32,
    /// From the trigger to the frame's end as the camera stream sees it, µs.
    pub frame_end_min: u32,
    pub frame_end_max: u32,
    /// The farthest an edge was from where it was foretold, ns.
    pub edge_error: u32,
    /// The servo is locked now.
    pub locked: bool,
}

static STATE: Mutex<RefCell<Option<State>>> = Mutex::new(RefCell::new(None));

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    critical_section::with(|cs| STATE.borrow_ref_mut(cs).as_mut().map(f))
}

/// The capture timer's count at `at`, to a microsecond (`tick0`: [`Hardware::tick0`]).
fn tick_at(tick0: i64, at: Instant) -> u64 {
    (at.as_micros() as i64 * 1000 / TICK_NS + tick0).max(0) as u64
}

/// The time, µs since boot, of the capture timer's count `tick`.
fn micros_at(tick0: i64, tick: u64) -> u64 {
    ((tick as i64 - tick0) * TICK_NS / 1000).max(0) as u64
}

impl Hardware {
    /// Takes the PPS capture over, and timer 1 from the boot's `STROBE` check. `None`: that
    /// check never set it up.
    ///
    /// # Safety
    ///
    /// ETM channels 3 and 4 and GPIO ETM task channel 0 are this module's, and the camera's boot
    /// test is over.
    pub unsafe fn new(pps: Pps, etm: Etm, reader: Reader) -> Option<Self> {
        let (latency, [strobe, strobe_end]) = camera::take_strobe_timer(etm)?;
        // Overwrites the latch once, before any edge is taken from it.
        let tick0 = critical_section::with(|_| {
            pps.timer.now() as i64 - Instant::now().as_micros() as i64 * 1000 / TICK_NS
        });
        let alarm = pps.timer.alarm_event();
        etm.channel(ETM_LATENCY)
            .connect(alarm, latency.task(TimerTask::Reload));
        etm.channel(camera::ETM_STROBE_RISE)
            .connect(strobe, latency.capture_task());
        etm.channel(camera::ETM_STROBE_FALL)
            .connect(strobe_end, latency.capture_task());
        etm.channel(ETM_LATENCY).enable();
        etm.channel(camera::ETM_STROBE_RISE).enable();
        // Now and not in the task: the camera stream, started next, asks [`available`] first.
        critical_section::with(|cs| {
            STATE.borrow_ref_mut(cs).replace(State {
                on: false,
                pulse_ns: 0,
                starts: [None; STARTS],
                next_start: 0,
                latency_ns: None,
                stats: Stats::default(),
                tick0,
            })
        });
        Some(Self {
            pps,
            etm,
            latency,
            reader,
            tick0,
            strobe_end,
        })
    }

    /// The edge of `STROBE` timer 1 captures from now on: its end, or its start.
    fn capture(&self, end: bool) {
        let (on, off) = if end {
            (camera::ETM_STROBE_FALL, camera::ETM_STROBE_RISE)
        } else {
            (camera::ETM_STROBE_RISE, camera::ETM_STROBE_FALL)
        };
        self.etm.channel(off).disable();
        self.etm.channel(on).enable();
    }
}

/// Whether frames can be triggered (there is a [`Hardware`], whose [`task`] runs or is about to).
pub fn available() -> bool {
    with(|_| ()).is_some()
}

/// Frames triggered since boot.
pub fn triggered() -> u32 {
    with(|s| s.stats.triggered).unwrap_or(0)
}

/// Starts or stops the triggers. The camera answers on SCCB and waits for them when they start
/// (FW-15). Once this returns after a stop, `XVS` stays low, but a frame may still be on its way.
pub async fn run(on: bool) {
    with(|s| s.on = on);
    if !on {
        // The task drops the alarm and `XVS` at its next look.
        Timer::after(TICK * 3).await;
    }
}

/// The sensor strobes for `ns` in each frame from now on (0: not at all).
pub fn set_pulse(ns: u32) {
    with(|s| s.pulse_ns = ns);
}

/// Where the frame that ended at `end` stands on the rig's timeline, exposed for `exposure_ns`, and
/// whether every board left it dark. `None` if no trigger started it.
pub fn frame(end: Instant, exposure_ns: u32) -> Option<(FrameSync, bool)> {
    with(|s| {
        let end = tick_at(s.tick0, end);
        let start = s
            .starts
            .iter()
            .flatten()
            .filter(|t| FRAME_END.contains(&end.saturating_sub(t.tick)))
            .max_by_key(|t| t.tick)?;
        let took = ((end - start.tick) * TICK_NS as u64 / 1000) as u32;
        spread(&mut s.stats.frame_end_min, &mut s.stats.frame_end_max, took);
        let latency = s.latency_ns?;
        let light = if start.leds.lit {
            start.pulse_ns
        } else {
            exposure_ns
        };
        let sync = FrameSync {
            k: start.k,
            capture_ns: frame_ns(start.k) + u64::from(latency) + u64::from(light / 2),
            locked: start.locked,
        };
        Some((sync, start.leds.dark))
    })?
}

/// `ns` in ticks of the capture timers.
const fn ticks(ns: u32) -> u64 {
    ns as u64 / TICK_NS as u64
}

/// `ticks` of the capture timers, ns.
fn nanos(ticks: u64) -> u32 {
    u32::try_from(ticks * TICK_NS as u64).unwrap_or(u32::MAX)
}

/// Takes `v` into the spread `min..=max` (0: none yet).
fn spread(min: &mut u32, max: &mut u32, v: u32) {
    *min = if *min == 0 { v } else { (*min).min(v) };
    *max = (*max).max(v);
}

/// PPS edges captured since boot.
pub fn edges() -> u32 {
    with(|s| s.stats.edges).unwrap_or(0)
}

/// The [`Stats`]; the spread starts again.
pub fn stats() -> Stats {
    with(|s| {
        let now = s.stats;
        s.stats = Stats {
            latency_min: 0,
            latency_max: 0,
            frame_end_min: 0,
            frame_end_max: 0,
            edge_error: 0,
            ..now
        };
        now
    })
    .unwrap_or_default()
}

/// Follows the PPS edges and sets the alarms; with `boost`, runs the LEDs.
#[allow(
    clippy::large_stack_frames,
    reason = "the task's future lives in the executor's static task storage; the lint adds up its locals"
)]
#[embassy_executor::task]
pub async fn task(hw: Hardware, boost: Option<Boost>) -> ! {
    // SAFETY: once, after the boot checks; what it takes is used nowhere else.
    let mut leds =
        boost.map(|b| unsafe { Leds::new(b, hw.etm, hw.pps.timer.alarm_event(), hw.strobe_end) });
    // SAFETY: `XVS` is held low by `CameraOff`, whose user never touches the pin while the
    // triggers run.
    let mut xvs = Output::new(
        unsafe { GPIO7::steal() },
        Level::Low,
        OutputConfig::default(),
    );
    let mut f = Frames {
        servo: Servo::new(),
        armed: None,
        last: None,
        read: true,
    };
    let mut set: Option<GpioTask> = None;
    let mut edge = hw.pps.timer.latched();
    loop {
        Timer::after(TICK).await;
        let latched = hw.pps.timer.latched();
        let new_edge = (latched != edge).then_some(latched);
        edge = latched;
        let (on, pulse_ns) = with(|s| (s.on, s.pulse_ns)).unwrap_or_default();
        match (on, set.take()) {
            (true, None) => {
                xvs = Output::new(
                    // SAFETY: as above.
                    unsafe { GPIO7::steal() },
                    Level::Low,
                    OutputConfig::default(),
                );
                // SAFETY: the pad is a low output (above) and nobody else uses its task.
                let task = unsafe { GpioTask::new(XVS_TASK, XVS_GPIO, GpioAction::Set) };
                let ch = hw.etm.channel(ETM_XVS);
                ch.connect(hw.pps.timer.alarm_event(), task.task());
                ch.enable();
                set = Some(task);
                f.last = None;
            }
            (false, Some(task)) => {
                hw.pps.timer.disable_alarm();
                hw.etm.channel(ETM_XVS).disable();
                task.release();
                xvs.set_low();
                f.armed = None;
            }
            (_, kept) => set = kept,
        }
        look(
            &hw,
            &mut f,
            new_edge,
            set.is_some(),
            pulse_ns,
            &mut xvs,
            leds.as_mut(),
        );
        if let Some(leds) = &mut leds {
            let trigger = f
                .last
                .map(|l| Instant::from_micros(micros_at(hw.tick0, l.tick)));
            let now = Instant::now();
            let (wanted, cleared) = stream::leds_wanted(now);
            leds.tick(now, wanted, cleared, set.is_some(), trigger, pulse_ns);
        }
    }
}

/// Once the last frame's pulse is over: what timer 1 timed of it, and what the frame `next` wants.
#[inline(never)]
fn frame_over(
    hw: &Hardware,
    f: &mut Frames,
    next: Start,
    now: u64,
    pulse_ns: u32,
    mut leds: Option<&mut Leds>,
) {
    let Some(l) = f
        .last
        .filter(|l| !f.read && now.saturating_sub(l.tick) >= LATENCY_READ.start)
    else {
        return;
    };
    f.read = true;
    // The latch and the pad first, then the time: however late this runs, a later pulse is never
    // believed.
    let latched = hw.latency.latched();
    let running = camera::strobe_high();
    let since = tick_at(hw.tick0, Instant::now()).saturating_sub(l.tick);
    let in_time = l.prepared && since < LATENCY_READ.end;
    // The trigger zeroes the timer, not its latch: a later count is of the frame before.
    let seen = (in_time && (1..=since).contains(&latched)).then_some(nanos(latched));
    let latency = with(|s| {
        if let Some(ns) = seen
            && !l.leds.lit
        {
            s.latency_ns = Some(ns);
            spread(&mut s.stats.latency_min, &mut s.stats.latency_max, ns);
        }
        s.latency_ns
    })
    .flatten();
    if let (true, Some(leds)) = (l.leds.lit, &mut leds) {
        let start = micros_at(hw.tick0, l.tick) + u64::from(latency.unwrap_or(0) / 1000);
        let width = latency.and_then(|latency| {
            // No end yet: as long as this so far.
            let end = seen.or((in_time && running).then_some(nanos(since)))?;
            Some(end.saturating_sub(latency))
        });
        if width.is_none() {
            // Perhaps no pulse came to lower it; the next one may be a dark frame's.
            power::drop_led_en();
        }
        leds.pulse(start, width);
    }
    // This frame's pulse is over: what the next one wants.
    hw.capture(next.leds.lit);
    f.armed = Some(Start {
        prepared: true,
        ..next
    });
    if let (true, Some(leds), Some(latency)) = (next.leds.lit, leds, latency) {
        let start = micros_at(hw.tick0, next.tick) + u64::from(latency / 1000);
        leds.read_in_pulse(start, pulse_ns);
    }
}

/// One look at the timers.
#[inline(never)]
fn look(
    hw: &Hardware,
    f: &mut Frames,
    new_edge: Option<u64>,
    on: bool,
    pulse_ns: u32,
    xvs: &mut Output<'_>,
    leds: Option<&mut Leds>,
) {
    let (ppt, steps) = (hw.reader.frequency_ppt(), hw.reader.steps());
    let settled = super::port::status().is_some_and(|s| s.settled && s.steps == steps);
    if let Some(tick) = new_edge {
        // Read together.
        let (net, now) = critical_section::with(|_| (hw.reader.now().as_nanos(), Instant::now()));
        f.servo.edge(tick, tick_at(hw.tick0, now), net, ppt, steps);
        let error = f.servo.error_ns();
        with(|s| {
            s.stats.edges = s.stats.edges.wrapping_add(1);
            if error != i64::MAX {
                let e = error.unsigned_abs().min(u64::from(u32::MAX)) as u32;
                s.stats.edge_error = s.stats.edge_error.max(e);
            }
        });
    }
    let now = tick_at(hw.tick0, Instant::now());
    let locked = settled && f.servo.locked(now, steps);
    with(|s| s.stats.locked = locked);
    if !on {
        return;
    }
    if let Some(a) = f.armed {
        if hw.pps.timer.alarm_enabled() {
            frame_over(hw, f, a, now, pulse_ns, leds);
            return;
        }
        // It fired. Locked then as well: the clock may have been stepped since it was set.
        let a = Start {
            locked: a.locked && locked,
            ..a
        };
        xvs.set_low();
        f.armed = None;
        f.last = Some(a);
        f.read = false;
        with(|s| {
            s.stats.triggered = s.stats.triggered.wrapping_add(1);
            s.starts[s.next_start] = Some(a);
            s.next_start = (s.next_start + 1) % STARTS;
        });
    }
    let now = tick_at(hw.tick0, Instant::now());
    let last = f.last.map(|l| l.tick);
    let Some((k, tick)) = f.servo.next_frame(now, MARGIN, last, ppt) else {
        return;
    };
    let leds = leds.map_or(Gate::default(), |l| l.gate(k, pulse_ns));
    let set = critical_section::with(|_| {
        // Not for a time that has passed since: the alarm would fire at once, late.
        let ahead = tick_at(hw.tick0, Instant::now()) + MARGIN / 10 < tick;
        if ahead {
            hw.pps.timer.set_alarm(tick);
            hw.pps.timer.enable_alarm();
        }
        ahead
    });
    if !set {
        return;
    }
    if last.is_some_and(|l| tick - l > LEFT_OUT) {
        with(|s| s.stats.skipped = s.stats.skipped.wrapping_add(1));
    }
    f.armed = Some(Start {
        k,
        tick,
        locked,
        leds,
        pulse_ns,
        prepared: false,
    });
}
