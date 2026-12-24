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
//! the start of the exposure. In a lit frame it is the falling one, which times the LEDs' pulse
//! (FW-9). Which frame is next and which reading is whose, [`cam_logic::frames`] decides; the LEDs
//! ([`crate::leds`]) take their part of each frame from here.
//! (At boot that timer measures `STROBE`'s width instead, [`crate::camera::time_strobe`];
//! [`Hardware::new`] takes it over.)
//!
//! One task ([`task`]) looks at the edges and the alarm every millisecond.

use core::cell::RefCell;

use cam_logic::budget::LOOK_NS;
use cam_logic::frames::{Edge, FrameHw, Frames, Light, Now, Setting, Settings, Started};
use cam_logic::lamp;
use cam_logic::servo::{Servo, TICK_NS};
use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::peripherals::GPIO7;
use esp_hal::ram;
use esp32p4_emac_ptp::Reader;
use esp32p4_etm::ids::EventId;
use esp32p4_etm::{CaptureTimer, Etm, GpioAction, GpioTask, TimerTask};
use espion_proto::cam::FrameSync;

use crate::boost::Boost;
use crate::leds::Leds;
use crate::{camera, pps::Pps, stream};

/// How often the task looks at the timers.
const TICK: Duration = Duration::from_micros(LOOK_NS as u64 / 1000);
/// `XVS`'s pad and the GPIO ETM task channel that sets it.
const XVS_GPIO: u8 = 7;
const XVS_TASK: u8 = 0;
/// ETM channels: the alarm to `XVS`, the alarm to timer 1's reload. (0 is the PPS's, 1 and 2
/// `STROBE`'s.)
const ETM_XVS: u8 = 3;
const ETM_LATENCY: u8 = 4;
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

/// What it shares with the camera stream; every access is one short critical section.
struct State {
    /// Frames are to be triggered; the task has done as told.
    on: bool,
    running: bool,
    /// What the sensor was given.
    settings: Settings,
    started: Started,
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
/// Raised each time [`State::running`] changes.
static SWITCHED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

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
                running: false,
                settings: Settings::new(),
                started: Started::new(),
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

    /// The time, in ticks of the capture timer.
    fn now(&self) -> u64 {
        tick_at(self.tick0, Instant::now())
    }

    /// The time of the capture timer's count `tick`.
    fn instant(&self, tick: u64) -> Instant {
        Instant::from_micros(micros_at(self.tick0, tick))
    }
}

/// Runs `f` unless `end` has passed, with nothing in between. In RAM and as short as it can be: the
/// interrupts wait, and this comes about when a pulse ends and `LED_K` is to be read.
#[ram]
fn before(end: Instant, f: impl FnOnce()) -> bool {
    critical_section::with(|_| {
        let in_time = Instant::now() < end;
        if in_time {
            f();
        }
        in_time
    })
}

/// The board, for [`Frames`]. Without `leds` it has none to drive.
struct Board<'a> {
    hw: &'a Hardware,
    xvs: &'a mut Output<'static>,
    leds: Option<&'a mut Leds>,
}

impl FrameHw for Board<'_> {
    fn now(&mut self) -> u64 {
        self.hw.now()
    }

    fn latch(&mut self) -> u64 {
        self.hw.latency.latched()
    }

    fn strobe_high(&mut self) -> bool {
        camera::strobe_high()
    }

    fn alarm_pending(&mut self) -> bool {
        self.hw.pps.timer.alarm_enabled()
    }

    fn lower(&mut self) {
        self.xvs.set_low();
    }

    fn arm(&mut self, at: u64, margin: u64) -> bool {
        let latest = self.hw.instant(at - margin);
        self.hw.pps.timer.set_alarm(at);
        before(latest, || self.hw.pps.timer.enable_alarm())
    }

    fn take(&mut self, edge: Edge, end: u64) -> bool {
        let (on, off) = match edge {
            Edge::Start => (camera::ETM_STROBE_RISE, camera::ETM_STROBE_FALL),
            Edge::End => (camera::ETM_STROBE_FALL, camera::ETM_STROBE_RISE),
        };
        before(self.hw.instant(end), || {
            self.hw.etm.channel(off).disable();
            self.hw.etm.channel(on).enable();
        })
    }

    fn light(&mut self, k: u64, pulse_ns: u32) -> Light {
        let leds = self.leds.as_mut();
        leds.map_or(Light::Unlit, |l| l.light(k, pulse_ns))
    }

    fn expect(&mut self, start: u64, pulse_ns: u32) {
        if let Some(leds) = &mut self.leds {
            leds.expect(micros_at(self.hw.tick0, start), pulse_ns);
        }
    }

    fn over(&mut self, start: u64, width_ns: Option<u32>) {
        if let Some(leds) = &mut self.leds {
            leds.over(micros_at(self.hw.tick0, start), width_ns);
        }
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

/// Starts or stops the triggers, and returns once it is done. The camera answers on SCCB and waits
/// for them when they start (FW-15). After a stop `XVS` is low and stays so, but a frame may still be
/// on its way.
pub async fn run(on: bool) {
    with(|s| s.on = on);
    while with(|s| s.running != on).unwrap_or(false) {
        SWITCHED.wait().await;
    }
}

/// The sensor has just been given `set`, for the frames triggered from now on.
pub fn written(set: Setting) {
    with(|s| s.settings.write(tick_at(s.tick0, Instant::now()), set));
}

/// Whether the sensor may be given another setting now: between two exposures, or while nothing is
/// triggered.
pub fn may_write() -> bool {
    with(|s| !s.on || s.started.may_write(tick_at(s.tick0, Instant::now()))).unwrap_or(true)
}

/// A frame's place on the rig's timeline.
pub struct Placed {
    pub sync: FrameSync,
    /// Every board left it dark.
    pub dark: bool,
    /// How it was exposed.
    pub set: Setting,
}

/// The place of the frame that ended at `end`. `None` if no trigger started it.
pub fn frame(end: Instant) -> Option<Placed> {
    with(|s| {
        let (frame, took_ns) = s.started.ended(tick_at(s.tick0, end))?;
        spread(
            &mut s.stats.frame_end_min,
            &mut s.stats.frame_end_max,
            took_ns / 1000,
        );
        let place = s.started.place(frame)?;
        let sync = FrameSync {
            k: frame.k,
            capture_ns: place.capture_ns,
            locked: frame.locked,
        };
        Some(Placed {
            sync,
            dark: frame.light == Light::Dark,
            set: frame.set,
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
    let mut servo = Servo::new();
    let mut frames = Frames::new();
    let mut set: Option<GpioTask> = None;
    let mut edge = hw.pps.timer.latched();
    loop {
        Timer::after(TICK).await;
        let latched = hw.pps.timer.latched();
        let new_edge = (latched != edge).then_some(latched);
        edge = latched;
        let (on, settings) = with(|s| (s.on, s.settings)).unwrap_or_default();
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
                frames.restart();
            }
            (false, Some(task)) => {
                hw.pps.timer.disable_alarm();
                hw.etm.channel(ETM_XVS).disable();
                task.release();
                xvs.set_low();
                frames.restart();
            }
            (_, kept) => set = kept,
        }
        let triggering = set.is_some();
        if with(|s| core::mem::replace(&mut s.running, triggering)) != Some(triggering) {
            SWITCHED.signal(());
        }
        let board = Board {
            hw: &hw,
            xvs: &mut xvs,
            leds: leds.as_mut(),
        };
        look(
            board,
            &mut servo,
            triggering.then_some(&mut frames),
            new_edge,
            &settings,
        );
        if let Some(leds) = &mut leds {
            let now = Instant::now();
            leds.tick(&lamp::Now {
                us: now.as_micros(),
                host: stream::lamps(now),
                triggering,
                trigger_us: frames.last().map(|l| micros_at(hw.tick0, l)),
                pulse_ns: settings.now().pulse_ns,
            });
        }
    }
}

/// One look at the timers. Its work takes up to half a millisecond, out of the flash cache: too
/// long to keep the interrupts waiting, the LEDs' above all. `frames`: `None` while nothing is
/// triggered.
#[inline(never)]
fn look(
    mut board: Board<'_>,
    servo: &mut Servo,
    frames: Option<&mut Frames>,
    new_edge: Option<u64>,
    settings: &Settings,
) {
    let hw = board.hw;
    let (ppt, steps) = (hw.reader.frequency_ppt(), hw.reader.steps());
    let settled = super::port::settled() == Some(steps);
    if let Some(tick) = new_edge {
        // Read together.
        let (net, now) = critical_section::with(|_| (hw.reader.now().as_nanos(), Instant::now()));
        servo.edge(tick, tick_at(hw.tick0, now), net, ppt, steps);
        let error = servo.error_ns();
        with(|s| {
            s.stats.edges = s.stats.edges.wrapping_add(1);
            if error != i64::MAX {
                let e = error.unsigned_abs().min(u64::from(u32::MAX)) as u32;
                s.stats.edge_error = s.stats.edge_error.max(e);
            }
        });
    }
    let locked = settled && servo.locked(hw.now(), steps);
    let seen = frames.map(|f| {
        let now = Now {
            servo,
            ppt,
            locked,
            settings,
        };
        f.look(&mut board, &now)
    });
    with(|s| {
        s.stats.locked = locked;
        let Some(seen) = seen else { return };
        s.started.add(&seen);
        if let Some(ns) = seen.latency_ns {
            spread(&mut s.stats.latency_min, &mut s.stats.latency_max, ns);
        }
        let count = |n: &mut u32, one: bool| *n = n.wrapping_add(u32::from(one));
        count(&mut s.stats.triggered, seen.started.is_some());
        count(&mut s.stats.skipped, seen.left_out);
    });
}
