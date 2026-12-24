//! The frame trigger: `XVS` rises at network time `T(k)` ([`super::servo`]), on every board at
//! the same instant.
//!
//! TG1 timer 0 does both halves, on one counter: ETM captures the PPS edges on it
//! ([`crate::pps`]), and its alarm raises `XVS` through ETM (alarm event → GPIO set task). So
//! the edge is made by hardware, to one 25 ns tick, and no other clock is involved. Software
//! only has to set the next alarm within a frame period of the last one; if it is late, that
//! frame is left out and the next one is on time.
//!
//! The same alarm reloads TG1 timer 1 with 0, and `STROBE`'s rising edge captures it: the latch
//! then holds the sensor's latency from `XVS` to the start of the exposure ([`LATENCY_READ`]).
//! (At boot that timer measures `STROBE`'s width instead, [`crate::camera::time_strobe`];
//! [`Hardware::new`] takes it over.)
//!
//! One task ([`task`]) looks at the edges and the alarm every millisecond.

use core::cell::RefCell;

use critical_section::Mutex;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::peripherals::GPIO7;
use esp32p4_emac_ptp::Reader;
use esp32p4_etm::{CaptureTimer, Etm, GpioAction, GpioTask, TimerTask};
use espion_proto::cam::FrameSync;

use super::servo::{Servo, TICK_NS, frame_ns};
use crate::{camera, pps::Pps};

/// How often the task looks at the timers: often enough to find each PPS edge and to set each
/// alarm in time.
const TICK: Duration = Duration::from_millis(1);
/// An alarm is set at least this far ahead, ticks (100 µs): longer than setting it takes.
const MARGIN: u64 = 4_000;
/// `XVS`'s pad and the GPIO ETM task channel that sets it.
const XVS_GPIO: u8 = 7;
const XVS_TASK: u8 = 0;
/// ETM channels: the alarm to `XVS`, the alarm to timer 1's reload. (0 is the PPS's, 1 and 2
/// `STROBE`'s.)
const ETM_XVS: u8 = 3;
const ETM_LATENCY: u8 = 4;
/// Frame starts kept to be matched with their frames, which arrive less than one period later.
const STARTS: usize = 4;
/// A frame ends at least this long after its trigger (2 ms: the wake-up and the readout), and at
/// most this long after the next one.
const FRAME_END_MIN: u64 = 80_000;
/// Longest time from a trigger to its frame's end that is believed, ticks (15 ms).
const FRAME_END_MAX: u64 = 600_000;
/// When the latency is read, ticks after the trigger (1.5 to 4 ms). `STROBE` rises twice a
/// trigger (measured: 0.79 ms after it, the exposure, and again a readout later, at 4.76 ms), and
/// the latch holds the last rise.
const LATENCY_READ: core::ops::Range<u64> = 60_000..160_000;

/// The timers and the way from the alarm to `XVS`.
pub struct Hardware {
    pps: Pps,
    etm: Etm,
    /// TG1 timer 1: `XVS` to `STROBE`.
    latency: CaptureTimer,
    reader: Reader,
    /// The capture timer's count at `Instant` 0, in ticks; both run from the crystal.
    tick0: i64,
}

/// One frame start.
#[derive(Clone, Copy)]
struct Start {
    k: u64,
    tick: u64,
    locked: bool,
}

struct State {
    servo: Servo,
    /// Frames are to be triggered.
    on: bool,
    /// The alarm set, until it fires.
    armed: Option<Start>,
    last: Option<u64>,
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

impl State {
    /// The capture timer's count at `at`, to a microsecond.
    fn tick_at(&self, at: Instant) -> u64 {
        (at.as_micros() as i64 * 1000 / TICK_NS + self.tick0).max(0) as u64
    }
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
        let (latency, strobe) = camera::take_strobe_timer(etm)?;
        // Overwrites the latch once, before any edge is taken from it.
        let tick0 = critical_section::with(|_| {
            pps.timer.now() as i64 - Instant::now().as_micros() as i64 * 1000 / TICK_NS
        });
        let alarm = pps.timer.alarm_event();
        etm.channel(ETM_LATENCY)
            .connect(alarm, latency.task(TimerTask::Reload));
        etm.channel(camera::ETM_STROBE_RISE)
            .connect(strobe, latency.capture_task());
        etm.channel(ETM_LATENCY).enable();
        etm.channel(camera::ETM_STROBE_RISE).enable();
        Some(Self {
            pps,
            etm,
            latency,
            reader,
            tick0,
        })
    }
}

/// Whether frames can be triggered ([`task`] runs).
pub fn available() -> bool {
    with(|_| ()).is_some()
}

/// Starts or stops the triggers. The camera answers on SCCB and waits for them when they start
/// (FW-15). Once this returns after a stop, `XVS` stays low, but a frame may still be on its way.
pub async fn run(on: bool) {
    with(|s| {
        s.on = on;
        s.last = None;
    });
    if !on {
        // The task drops the alarm and `XVS` at its next look.
        Timer::after(TICK * 3).await;
    }
}

/// Where the frame that ended at `end` stands on the rig's timeline, exposed for `exposure_ns`.
/// `None` if no trigger started it.
pub fn frame(end: Instant, exposure_ns: u32) -> Option<FrameSync> {
    with(|s| {
        let end = s.tick_at(end);
        let start = s
            .starts
            .iter()
            .flatten()
            .filter(|t| (FRAME_END_MIN..FRAME_END_MAX).contains(&end.saturating_sub(t.tick)))
            .max_by_key(|t| t.tick)?;
        let took = ((end - start.tick) * TICK_NS as u64 / 1000) as u32;
        spread(&mut s.stats.frame_end_min, &mut s.stats.frame_end_max, took);
        let latency = s.latency_ns?;
        Some(FrameSync {
            k: start.k,
            capture_ns: frame_ns(start.k) + u64::from(latency) + u64::from(exposure_ns / 2),
            locked: start.locked,
        })
    })?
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

/// Follows the PPS edges and sets the alarms.
#[embassy_executor::task]
pub async fn task(hw: Hardware) -> ! {
    critical_section::with(|cs| {
        STATE.borrow_ref_mut(cs).replace(State {
            servo: Servo::new(),
            on: false,
            armed: None,
            last: None,
            starts: [None; STARTS],
            next_start: 0,
            latency_ns: None,
            stats: Stats::default(),
            tick0: hw.tick0,
        })
    });
    // SAFETY: `XVS` is held low by `CameraOff`, whose user never touches the pin while the
    // triggers run.
    let mut xvs = Output::new(
        unsafe { GPIO7::steal() },
        Level::Low,
        OutputConfig::default(),
    );
    let mut set: Option<GpioTask> = None;
    let mut edge = hw.pps.timer.latched();
    loop {
        Timer::after(TICK).await;
        let latched = hw.pps.timer.latched();
        let new_edge = (latched != edge).then_some(latched);
        edge = latched;
        let on = with(|s| s.on).unwrap_or(false);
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
            }
            (false, Some(task)) => {
                hw.pps.timer.disable_alarm();
                hw.etm.channel(ETM_XVS).disable();
                task.release();
                xvs.set_low();
                with(|s| s.armed = None);
            }
            (_, kept) => set = kept,
        }
        look(&hw, new_edge, set.is_some(), &mut xvs);
    }
}

/// One look at the timers.
#[inline(never)]
fn look(hw: &Hardware, new_edge: Option<u64>, on: bool, xvs: &mut Output<'_>) {
    let (ppt, steps) = (hw.reader.frequency_ppt(), hw.reader.steps());
    let settled = super::port::status().is_some_and(|s| s.settled && s.steps == steps);
    // One critical section: nothing delays the alarm between the time it is worked out for and
    // its setting.
    with(|s| {
        if let Some(tick) = new_edge {
            // Read together.
            let (net, now) = (hw.reader.now().as_nanos(), s.tick_at(Instant::now()));
            s.servo.edge(tick, now, net, ppt, steps);
            s.stats.edges = s.stats.edges.wrapping_add(1);
            if s.servo.error_ns() != i64::MAX {
                let e = s.servo.error_ns().unsigned_abs().min(u64::from(u32::MAX)) as u32;
                s.stats.edge_error = s.stats.edge_error.max(e);
            }
        }
        let now = s.tick_at(Instant::now());
        s.stats.locked = settled && s.servo.locked(now, steps);
        if !on {
            return;
        }
        if let Some(a) = s.armed {
            if hw.pps.timer.alarm_enabled() {
                if s.last
                    .is_some_and(|l| LATENCY_READ.contains(&now.saturating_sub(l)))
                {
                    let ns = (hw.latency.latched() * TICK_NS as u64) as u32;
                    s.latency_ns = Some(ns);
                    spread(&mut s.stats.latency_min, &mut s.stats.latency_max, ns);
                }
                return;
            }
            // It fired.
            xvs.set_low();
            s.armed = None;
            s.last = Some(a.tick);
            s.stats.triggered = s.stats.triggered.wrapping_add(1);
            s.starts[s.next_start] = Some(a);
            s.next_start = (s.next_start + 1) % STARTS;
        }
        let now = s.tick_at(Instant::now());
        let Some((k, tick)) = s.servo.next_frame(now, MARGIN, s.last, ppt) else {
            return;
        };
        if s.last.is_some_and(|l| tick - l > 500_000) {
            // More than 12.5 ms after the last: at least one was left out.
            s.stats.skipped = s.stats.skipped.wrapping_add(1);
        }
        hw.pps.timer.set_alarm(tick);
        hw.pps.timer.enable_alarm();
        s.armed = Some(Start {
            k,
            tick,
            locked: s.stats.locked,
        });
    });
}
