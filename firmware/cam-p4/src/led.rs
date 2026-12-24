//! Counted LED pulses under host control, for the LED driver's first-board checks. Feature
//! `led-test` only (it includes `boost-test`, whose UDP service carries its commands).
//!
//! `LED_ON = STROBE ∧ LED_EN` in hardware: the sensor's STROBE times each pulse, inside an
//! exposure [`EXPOSURE_EXTRA`] lines longer, and `LED_EN` only picks which exposures are lit.
//! [`flash`] runs the camera free-running at 1280×800, checks STROBE's width on dark frames, then lets exactly `count` exposures through: the GPIO
//! interrupt raises `LED_EN` at the end of a dark STROBE pulse and drops it at the end of the
//! last lit one ([`on_end`]), so the count doesn't depend on any task's timing. The first
//! [`WARM_UP`] pulses go through the same code dark: its first run from flash is slow enough
//! to miss a pulse.
//!
//! What bounds a burst:
//! - on PoE only, and never after a power-down since reset (FW-6, FW-7; `PWR_SRC`'s interrupt
//!   still drops `LED_EN` first);
//! - +32V up and steady before the first pulse;
//! - at most [`PULSE_MAX_US`] per pulse (FW-9), and per burst [`LOOP_MAX_S`] with the headroom
//!   loop, one second without; a lit pulse longer than asked plus [`STROBE_TOLERANCE_US`], as hardware timed it, drops `LED_EN` in the
//!   interrupt;
//! - `LED_K` read near the end of every pulse of [`JUDGED_MIN_US`] or more and between pulses: a
//!   first pulse without the sink conducting ends the burst (FW-22's sink-off fault), and so does
//!   Q1's power above
//!   [`P_LIMIT_MW`]: from the first pulse in a `loop`, after [`POWER_AFTER`] in a `flash`; so do
//!   [`LATE_MAX`] pulses in a row not judged;
//! - the host's `off`, or its silence ([`stop`]);
//! - TIMG0's watchdog resets the chip if the sampling of a burst hangs: `LED_EN` then falls to
//!   R56.
//!
//! Commands on the boost service's port:
//! - `loop <us> <count> <fps>`: the burst, with the headroom loop ([`cam_logic::headroom`]) setting
//!   the boost's duty after each pulse. The duty stays for the next `loop`, so single pulses
//!   settle it too. Pulses under [`JUDGED_MIN_US`] keep the duty it last settled at, and are
//!   refused without one. `up` ([`crate::boost`]) starts the boost for it. While it runs, any
//!   datagram is answered with its progress ([`progress`]);
//! - `flash <us> <count> <fps>`: the burst at the duty the host has set; the reply and
//!   `EVENT led` give its figures;
//! - `dark <us> <count> <fps>`: its rehearsal, the same in everything but `LED_EN`, which stays
//!   low; on any supply, with the boost on or off;
//! - `frame <dark|lit> <offset>`: up to [`CHUNK`] bytes of a kept frame (RAW8, 1280×800), after
//!   the offset as four big-endian bytes. `dark` is the last frame before the burst, `lit` the
//!   brighter of the two that ended after its last pulse.

use core::cell::Cell;
use core::fmt;

use cam_logic::budget::{LED_SPARE_LINES, PULSE_MAX_NS, SAMPLE_HOLD_NS, SAMPLE_LEAD_NS};
use cam_logic::headroom::{self, Headroom};
use critical_section::{CriticalSection, Mutex as CsMutex};
use embassy_futures::join::join;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_deadline, with_timeout};
use esp_hal::peripherals::{GPIO12, I2C1, TIMG0, VDMA_CH0};
use esp_hal::ram;
use esp_hal::timer::timg::{MwdtStage, Wdt};
use esp32p4_csi::{Config as CsiConfig, Csi, Frame};
use ov9281::{Format, Mode, Strobe, Tolerance, limits};

use crate::adc::{self, LedKSense};
use crate::board::CameraOff;
use crate::boost::Boost;
use crate::camera::{self, BUFFER_LEN, Micros, STROBE_TOLERANCE_US};
use crate::{event, power};

/// Shortest pulse `LED_K` is judged in: `LED_K_SENSE` needs ≥ 0.1 ms to settle (led.md, LED_K
/// sense), less [`SAMPLE_LEAD_US`]; at 100 µs the reading is still about 1 % of the step off.
/// Below, the duty holds (FW-22). Q1 stays under [`P_LIMIT_MW`] there even at full scale.
const JUDGED_MIN_US: u32 = 100;
/// Longest pulse (FW-9).
const PULSE_MAX_US: u32 = PULSE_MAX_NS / 1000;
/// Frame rates accepted.
const FPS: core::ops::RangeInclusive<u32> = 10..=120;
/// The in-pulse sample starts this long before the pulse's end (FW-22: within the last
/// 50 µs), to leave room for the task's wake-up.
const SAMPLE_LEAD_US: u64 = SAMPLE_LEAD_NS as u64 / 1000;
/// A sample started closer than this to the pulse's end is late. At 10 µs some conversions caught
/// `LED_K` rising after the pulse: 1.9 V among readings of 0.7 V.
const SAMPLE_HOLD_US: u64 = SAMPLE_HOLD_NS as u64 / 1000;
/// How much longer than the pulse the camera exposes, in sensor lines. Up to 2, STROBE lasts
/// 12.4 µs too long, past the exposure, and with 0 pulses of one and two lines give no light in the
/// picture; from 3 it is exact (README, third board). One more for margin.
const EXPOSURE_EXTRA: u16 = LED_SPARE_LINES;
/// Longest `loop` burst, and its rehearsal, for the thermal test (led.md, first-board check 1).
const LOOP_MAX_S: u32 = 600;
/// Pulses in a row whose sample came late: the loop is blind.
const LATE_MAX: u32 = 12;
/// Dark pulses before the lit ones.
const WARM_UP: u32 = 2;
/// Dark frames before a burst: STROBE's width is checked on them, and the last one is kept.
const DARK_FRAMES: u32 = 6;
/// FW-22's between-pulse floor, V(`LED_K`) = 1 V.
const FLOOR_MV: u32 = 1000;
/// Two readings of `LED_K` this close count as steady: twice the ADC error, FW-7.
const STEADY_MV: u32 = 2 * 15 * 11;
/// Conducting, `LED_K` falls at least this far below its between-pulse level (FW-22).
const SINK_ON_MV: u32 = 1500;
/// Q1's mean power limit (FW-22), and the pulses after which it applies at a fixed duty.
const P_LIMIT_MW: u32 = 400;
const POWER_AFTER: u32 = 8;
/// The most LED current the design allows (the DC derating curve at 30 °C, led.md).
const I_LED_MAX_MA: u32 = 933;
/// Half the bank's droop over a [`PULSE_MAX_US`] pulse at [`I_LED_MAX_MA`] and 660 µF − 20 %.
const HALF_DROOP_MV: u32 = 450;
/// Fed after every pulse; longer than the frames after a burst.
const WATCHDOG: esp_hal::time::Duration = esp_hal::time::Duration::from_millis(2500);
/// CSI buffers: two frames are held while the DMA fills a third.
const CSI_BUFFERS: usize = 4;
/// PSRAM this module takes: the CSI's buffers, then the kept dark and lit frames.
pub const PSRAM_LEN: usize = (CSI_BUFFERS + 2) * BUFFER_LEN;
/// Bytes of a frame per `frame` reply.
pub const CHUNK: usize = 960;
/// Bytes of a kept frame.
const FRAME_BYTES: usize = 1280 * 800;

/// The camera lines, buffers and watchdog of the test, put here by `main` after the boot
/// checks.
static LED: Mutex<CriticalSectionRawMutex, Option<Led>> = Mutex::new(None);
static LAST: CsMutex<Cell<Option<Outcome>>> = CsMutex::new(Cell::new(None));
/// Why the running burst must not light another pulse ([`stop`]).
static STOP: CsMutex<Cell<Option<&'static str>>> = CsMutex::new(Cell::new(None));
static PROGRESS: CsMutex<Cell<Progress>> = CsMutex::new(Cell::new(Progress::NONE));

struct Led {
    pins: CameraOff,
    psram: &'static mut [u8],
    wdt: Wdt<TIMG0<'static>>,
    /// The duty the headroom loop last had `LED_K` in the band at.
    settled_duty: Option<u16>,
}

/// Where a burst is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// None: `LED_EN` is low.
    Idle,
    /// The burst starts at the end of the STROBE pulse now or next running.
    Armed,
    /// Its pulses: `seen` of them have ended.
    Running,
}

#[derive(Clone, Copy)]
struct Burst {
    phase: Phase,
    /// Pulses ended, the [`WARM_UP`] ones included.
    seen: u32,
    /// Pulses to light.
    count: u32,
    lit: u32,
    /// `LED_EN` stays low: a rehearsal.
    dark: bool,
    limit_ns: u32,
    /// The running pulse's start has been signalled.
    rise_seen: bool,
    width_min_ns: u32,
    width_max_ns: u32,
    /// Why the interrupt ended the burst early.
    fault: Option<&'static str>,
}

impl Burst {
    const IDLE: Self = Self {
        phase: Phase::Idle,
        seen: 0,
        count: 0,
        lit: 0,
        dark: false,
        limit_ns: 0,
        rise_seen: false,
        width_min_ns: u32::MAX,
        width_max_ns: 0,
        fault: None,
    };
}

static BURST: CsMutex<Cell<Burst>> = CsMutex::new(Cell::new(Burst::IDLE));
/// The start of each of a burst's pulses, or its end when the interrupt came after it.
static RISE: Signal<CriticalSectionRawMutex, Instant> = Signal::new();

/// A STROBE pulse has started, seen by the GPIO interrupt ([`camera::on_gpio`]) at `at`: not
/// called for a pulse that ends first.
#[ram]
pub fn on_rise(cs: CriticalSection<'_>, at: Instant) {
    let cell = BURST.borrow(cs);
    let mut b = cell.get();
    if b.phase == Phase::Running {
        b.rise_seen = true;
        RISE.signal(at);
        cell.set(b);
    }
}

/// A STROBE pulse of `width_ns` has ended, seen at `at`.
#[ram]
pub fn on_end(cs: CriticalSection<'_>, at: Instant, width_ns: u32) {
    let cell = BURST.borrow(cs);
    let mut b = cell.get();
    match b.phase {
        Phase::Idle => return,
        Phase::Armed => b.phase = Phase::Running,
        Phase::Running => {
            if !b.rise_seen {
                RISE.signal(at);
            }
            b.rise_seen = false;
            if b.seen >= WARM_UP {
                b.width_min_ns = b.width_min_ns.min(width_ns);
                b.width_max_ns = b.width_max_ns.max(width_ns);
                b.lit += 1;
                if width_ns > b.limit_ns {
                    b.fault = Some("STROBE longer than asked (FW-9)");
                }
            }
            b.seen += 1;
        }
    }
    // Between two pulses: the next one's gate.
    if b.fault.is_some() || b.seen >= WARM_UP + b.count {
        power::set_led_en(cs, false);
        b.phase = Phase::Idle;
    } else if b.seen >= WARM_UP && !b.dark && !power::set_led_en(cs, true) {
        b.phase = Phase::Idle;
        b.fault = Some("LED_EN refused: PoE lost");
    }
    cell.set(b);
}

fn arm(count: u32, limit_ns: u32, dark: bool) {
    RISE.reset();
    critical_section::with(|cs| {
        let fault = STOP.borrow(cs).get();
        BURST.borrow(cs).set(Burst {
            phase: if fault.is_some() {
                Phase::Idle
            } else {
                Phase::Armed
            },
            fault,
            count,
            dark,
            limit_ns,
            ..Burst::IDLE
        });
    });
}

/// Ends the running burst at once, before its first pulse if it is still being set up. Its
/// command then fails with `why`. Without one, nothing.
pub fn stop(why: &'static str) {
    critical_section::with(|cs| {
        power::set_led_en(cs, false);
        STOP.borrow(cs).set(Some(why));
        let cell = BURST.borrow(cs);
        let mut b = cell.get();
        if b.phase != Phase::Idle {
            b.phase = Phase::Idle;
            b.fault = Some(why);
            cell.set(b);
        }
    });
}

/// `LED_EN` low and no further pulse. Returns what the interrupt saw.
fn disarm() -> Burst {
    critical_section::with(|cs| {
        power::set_led_en(cs, false);
        let cell = BURST.borrow(cs);
        let mut b = cell.get();
        b.phase = Phase::Idle;
        cell.set(b);
        b
    })
}

fn burst_over() -> bool {
    critical_section::with(|cs| BURST.borrow(cs).get().phase == Phase::Idle)
}

/// What a burst did.
#[derive(Clone, Copy)]
struct Outcome {
    us: u32,
    count: u32,
    fps: u32,
    /// The pulse set: `us` in whole lines.
    pulse_ns: u32,
    /// The camera's exposure around it.
    exposure_ns: u32,
    lit: u32,
    width_min_ns: u32,
    width_max_ns: u32,
    readings: Readings,
    /// Mean pixel of the kept frames, in tenths.
    dark: u32,
    bright: u32,
}

/// `LED_K` over a burst, in mV: at the first and last pulse's end, and between pulses.
#[derive(Clone, Copy, Default)]
struct Readings {
    first_in: u32,
    first_between: u32,
    last_in: u32,
    last_between: u32,
    max_in: u32,
    /// The headroom loop's duty for the first pulse and after the last; 0 without it.
    first_duty: u16,
    last_duty: u16,
    /// Samples started too close to the pulse's end, left out.
    late: u32,
    /// Longest time from a pulse's start to its rise reaching the task, and longest conversion.
    wake_us: u64,
    adc_us: u64,
    /// Q1's mean power bound at the last pulse.
    q1_mw: u32,
}

/// A running burst: the last pulse, and the sums over the pulses judged since [`progress`] last
/// took them.
#[derive(Clone, Copy)]
struct Progress {
    pulse: u32,
    count: u32,
    duty: u16,
    judged: u32,
    in_mv: u32,
    between_mv: u32,
    in_max_mv: u32,
}

impl Progress {
    const NONE: Self = Self {
        pulse: 0,
        count: 0,
        duty: 0,
        judged: 0,
        in_mv: 0,
        between_mv: 0,
        in_max_mv: 0,
    };

    fn add(&mut self, inside: u32, between: u32) {
        self.judged += 1;
        self.in_mv += inside;
        self.between_mv += between;
        self.in_max_mv = self.in_max_mv.max(inside);
    }
}

/// `run <pulse>/<count>`, the duty, and `LED_K`'s means over the pulses judged since the last
/// call, in mV.
pub fn progress(f: &mut impl fmt::Write) -> fmt::Result {
    let p = critical_section::with(|cs| {
        let cell = PROGRESS.borrow(cs);
        let p = cell.get();
        cell.set(Progress {
            pulse: p.pulse,
            count: p.count,
            duty: p.duty,
            ..Progress::NONE
        });
        p
    });
    let n = p.judged.max(1);
    write!(
        f,
        "run {}/{} duty={} in={}mV max={}mV between={}mV judged={}",
        p.pulse,
        p.count,
        p.duty,
        p.in_mv / n,
        p.in_max_mv,
        p.between_mv / n,
        p.judged,
    )
}

/// The last burst, for the replies: nothing before the first one.
pub struct Status;

pub fn status() -> Status {
    Status
}

impl fmt::Display for Status {
    #[allow(
        clippy::large_stack_frames,
        reason = "the format arguments; called from the service task only, on the main stack"
    )]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(o) = critical_section::with(|cs| LAST.borrow(cs).get()) else {
            return Ok(());
        };
        let r = o.readings;
        write!(
            f,
            " flash={}us/{}/{}fps set={}us exp={}us lit={} width={}..{}us",
            o.us,
            o.count,
            o.fps,
            Micros(o.pulse_ns),
            Micros(o.exposure_ns),
            o.lit,
            Micros(o.width_min_ns.min(o.width_max_ns)),
            Micros(o.width_max_ns),
        )?;
        write!(
            f,
            " in={}..{}mV max={}mV between={}..{}mV loop={}..{} late={} wake={}us adc={}us q1={}mW dark={}.{} bright={}.{}",
            r.first_in,
            r.last_in,
            r.max_in,
            r.first_between,
            r.last_between,
            r.first_duty,
            r.last_duty,
            r.late,
            r.wake_us,
            r.adc_us,
            r.q1_mw,
            o.dark / 10,
            o.dark % 10,
            o.bright / 10,
            o.bright % 10,
        )
    }
}

/// Takes what the test needs once the boot checks have released the camera. `psram`:
/// [`PSRAM_LEN`] bytes, aligned to 128.
pub async fn install(pins: CameraOff, psram: &'static mut [u8], wdt: Wdt<TIMG0<'static>>) {
    assert!(psram.len() >= PSRAM_LEN);
    LED.lock().await.replace(Led {
        pins,
        psram,
        wdt,
        settled_duty: None,
    });
}

/// `flash <us> <count> <fps>`, or its rehearsal when `dark`. `boost_steady`: the boost holds a
/// duty (no ramp running). `regulated`: the boost, for the headroom loop to set (`loop`).
#[allow(
    clippy::large_stack_frames,
    reason = "awaited inside the service task's future, in static storage; the lint adds up its locals"
)]
pub async fn flash(
    us: u32,
    count: u32,
    fps: u32,
    dark: bool,
    boost_steady: bool,
    regulated: Option<&mut Boost>,
) -> Result<(), &'static str> {
    critical_section::with(|cs| {
        STOP.borrow(cs).set(None);
        PROGRESS.borrow(cs).set(Progress {
            count,
            ..Progress::NONE
        });
    });
    if us > PULSE_MAX_US {
        return Err("flash: at most 500 us");
    }
    let seconds = if dark || regulated.is_some() {
        LOOP_MAX_S
    } else {
        1
    };
    if !FPS.contains(&fps) || !(1..=fps * seconds).contains(&count) {
        return Err("flash: 10..=120 fps, at most 1 s of pulses, 600 s for `loop` and `dark`");
    }
    if !dark && (!power::on_poe() || power::boost_locked()) {
        return Err("flash: only on PoE, without a power-down since reset (FW-6)");
    }
    if !dark && !boost_steady {
        return Err("flash: the boost is not holding a duty");
    }
    let mut led = LED.lock().await;
    let led = led.as_mut().ok_or("flash: no frame buffers")?;
    let mut adc = adc::LED_K.lock().await;
    let k = adc.as_mut().ok_or("flash: no ADC")?;

    let before = k.read().await.led_k_mv;
    Timer::after_millis(100).await;
    let now = k.read().await.led_k_mv;
    if !dark && now < FLOOR_MV {
        return Err("flash: LED_K under 1 V: boost dead or string open (FW-7)");
    }
    if !dark && now.abs_diff(before) > STEADY_MV {
        return Err("flash: +32V still moving (FW-7)");
    }

    let result = led.run(us, count, fps, dark, k, regulated).await;
    disarm();
    led.wdt.disable();
    camera::unwatch_strobe();
    led.pins.power_off();
    match result {
        Ok((outcome, fault)) => {
            critical_section::with(|cs| LAST.borrow(cs).set(Some(outcome)));
            event!("led", "{}{}", fault.unwrap_or("burst complete:"), status());
            fault.map_or(Ok(()), Err)
        }
        Err(e) => {
            event!("led", "no pulse: {e}");
            Err(e)
        }
    }
}

impl Led {
    /// The camera session of one burst. The caller turns everything off, whatever this
    /// returns: `Err` when no pulse was lit, else the figures and why the burst ended early.
    #[allow(
        clippy::large_stack_frames,
        reason = "awaited inside the service task's future, in static storage; the lint adds up its locals"
    )]
    async fn run(
        &mut self,
        us: u32,
        count: u32,
        fps: u32,
        dark: bool,
        k: &mut LedKSense,
        regulated: Option<&mut Boost>,
    ) -> Result<(Outcome, Option<&'static str>), &'static str> {
        let (csi_mem, kept) = self.psram.split_at_mut(CSI_BUFFERS * BUFFER_LEN);
        let (dark_frame, lit_frame) = kept.split_at_mut(BUFFER_LEN);
        let base = csi_mem.as_mut_ptr();
        // SAFETY: four separate buffers inside `csi_mem`. The `Csi` and every `Frame` that
        // share them live in this function only, and `&mut self` keeps a second call out.
        let buffers: [&'static mut [u8]; CSI_BUFFERS] = core::array::from_fn(|i| unsafe {
            core::slice::from_raw_parts_mut(base.add(i * BUFFER_LEN), BUFFER_LEN)
        });
        // SAFETY: the boot checks have dropped their drivers on these peripherals, and only
        // this function, behind `&mut self`, uses them after.
        let (i2c1, vdma, strobe) = unsafe { (I2C1::steal(), VDMA_CH0::steal(), GPIO12::steal()) };

        let mode = |strobe| {
            Mode::builder()
                .format(Format::Raw8)
                .size(1280, 800)
                .frame_rate(ov9281::Rate::hz(fps as f32), Tolerance::hz(1.0))
                .strobe(strobe)
                .build()
                .map_err(|_| "flash: no sensor mode")
        };
        let line_ns = mode(Strobe::Off)?.line_ns();
        // Rounded down: never longer than asked.
        let lines = us * 1000 / line_ns;
        if lines == 0 {
            return Err("flash: under one sensor line (9.1 us)");
        }
        let judged = us >= JUDGED_MIN_US;
        if !judged
            && regulated
                .as_ref()
                .is_some_and(|b| self.settled_duty != Some(b.duty()))
        {
            return Err("loop: under 100 us the duty holds: settle it with longer pulses first");
        }
        let is_loop = regulated.is_some();
        let pulse_us = u64::from(lines * line_ns / 1000);
        let mode = mode(Strobe::Pulse {
            shift: 0,
            lines: lines as u16,
        })?;
        let exposure_lines = lines as u16 + EXPOSURE_EXTRA;

        let mut cam = camera::power_on(i2c1, &mut self.pins)
            .await
            .ok_or("flash: the camera does not answer")?;
        let config = CsiConfig::new(1280, 800, limits::LANE_MBPS);
        let mut csi = Csi::new(vdma, buffers, config).map_err(|_| "flash: CSI set-up")?;
        camera::configure(&mut cam, &mode, exposure_lines)
            .await
            .map_err(|_| "flash: sensor set-up")?;
        csi.start().map_err(|_| "flash: CSI start")?;
        camera::watch_strobe(strobe);
        cam.start().await.map_err(|_| "flash: sensor start")?;

        // Dark frames: the exposure settles, and STROBE is what the LEDs will follow.
        let period = Duration::from_micros(1_000_000 / u64::from(fps));
        let mut held = None;
        for _ in 0..DARK_FRAMES {
            held = Some(next_frame(&mut csi, held.take()).await?);
        }
        let strobe = camera::strobe_stats();
        if strobe.pulses + 2 < DARK_FRAMES || !camera::strobe_matches(&strobe, pulse_us) {
            return Err("flash: STROBE is not the pulse asked for on the dark frames");
        }
        let frame = held.take().ok_or("flash: no frame")?;
        dark_frame[..FRAME_BYTES].copy_from_slice(&frame);
        drop(frame);

        start_watchdog(&mut self.wdt);
        arm(
            count,
            ((pulse_us + STROBE_TOLERANCE_US) * 1000) as u32,
            dark,
        );
        // The sensor's rate is within 1 Hz of `fps`: a tenth more covers it.
        let deadline = Instant::now() + period * (WARM_UP + count + count / 10 + 4);
        let ((readings, stopped), frames) = join(
            sample(
                k,
                regulated,
                &mut self.wdt,
                Pulses {
                    count,
                    pulse_us,
                    judged,
                    period,
                    lit_us_per_s: us * fps,
                    dark,
                },
            ),
            frames_after(&mut csi, deadline),
        )
        .await;
        let burst = disarm();
        self.wdt.disable();

        if cam.stop().await.is_err() {
            log::error!("led: sensor stop failed");
        }
        csi.stop();
        let mut bright = 0;
        for f in frames.iter().flatten() {
            let m = mean_tenths(f);
            if m >= bright {
                bright = m;
                lit_frame[..FRAME_BYTES].copy_from_slice(f);
            }
        }
        if is_loop && judged {
            self.settled_duty = headroom::in_band(readings.last_in).then_some(readings.last_duty);
        }
        if burst.lit == 0 {
            return Err(burst.fault.unwrap_or("flash: no STROBE pulse came"));
        }
        let outcome = Outcome {
            us,
            count,
            fps,
            pulse_ns: lines * line_ns,
            exposure_ns: u32::from(exposure_lines) * line_ns,
            lit: burst.lit,
            width_min_ns: burst.width_min_ns,
            width_max_ns: burst.width_max_ns,
            readings,
            dark: mean_tenths(&dark_frame[..FRAME_BYTES]),
            bright,
        };
        Ok((outcome, burst.fault.or(stopped)))
    }
}

/// Starts `wdt` at [`WATCHDOG`]. esp-hal 1.2.2 never sets the P4's `WDT_CONF_UPDATE_EN`: without
/// it the timeout stays at the reset value, 26 000 000 ticks (650 ms).
fn start_watchdog(wdt: &mut Wdt<TIMG0<'static>>) {
    /// `WDT_WKEY` value that opens the watchdog's registers; any other closes them.
    const KEY: u32 = 0x50D8_3AA1;
    wdt.set_timeout(MwdtStage::Stage0, WATCHDOG);
    wdt.enable();
    let regs = TIMG0::regs();
    // SAFETY: any value is valid in WDT_WKEY.
    regs.wdtwprotect()
        .write(|w| unsafe { w.wdt_wkey().bits(KEY) });
    regs.wdtconfig0()
        .modify(|_, w| w.wdt_conf_update_en().set_bit());
    // SAFETY: as above.
    regs.wdtwprotect()
        .write(|w| unsafe { w.wdt_wkey().bits(0) });
    wdt.feed();
}

async fn next_frame(csi: &mut Csi<'_>, previous: Option<Frame>) -> Result<Frame, &'static str> {
    with_timeout(Duration::from_millis(300), csi.wait_frame(previous))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("flash: no frame from the camera")
}

/// The pulses [`sample`] follows.
struct Pulses {
    count: u32,
    pulse_us: u64,
    /// Long enough for `LED_K` to settle in them ([`JUDGED_MIN_US`]).
    judged: bool,
    period: Duration,
    /// The LEDs' duty, in ppm.
    lit_us_per_s: u32,
    dark: bool,
}

/// Reads `LED_K` near the end of each lit pulse and half a period after it, moves the duty of a
/// `regulated` boost, and ends the burst on a fault.
#[allow(
    clippy::large_stack_frames,
    reason = "awaited inside the service task's future, in static storage; the lint adds up its locals"
)]
async fn sample(
    k: &mut LedKSense,
    mut regulated: Option<&mut Boost>,
    wdt: &mut Wdt<TIMG0<'static>>,
    pulses: Pulses,
) -> (Readings, Option<&'static str>) {
    let Pulses {
        count,
        pulse_us,
        judged,
        period,
        lit_us_per_s,
        dark,
    } = pulses;
    let mut r = Readings::default();
    let mut headroom = Headroom::default();
    let first_duty = regulated.as_ref().map_or(0, |b| b.duty());
    let mut late_run = 0;
    for pulse in 0..WARM_UP + count {
        wdt.feed();
        if pulse == WARM_UP {
            r = Readings::default();
        }
        let Ok(rise) = with_timeout(period * 3, RISE.wait()).await else {
            disarm();
            return (r, Some("STROBE stopped"));
        };
        r.wake_us = r.wake_us.max(rise.elapsed().as_micros());
        if !judged {
            Timer::at(rise + period / 2).await;
            r.last_between = k.read_one().led_k_mv;
            if pulse <= WARM_UP {
                r.first_between = r.last_between;
            }
            if !dark && r.last_between < FLOOR_MV {
                disarm();
                return (
                    r,
                    Some("LED_K under 1 V: boost dead or string open (FW-22)"),
                );
            }
            r.last_duty = regulated.as_ref().map_or(0, |b| b.duty());
            r.first_duty = r.last_duty;
            continue;
        }
        Timer::at(rise + Duration::from_micros(pulse_us - SAMPLE_LEAD_US)).await;
        let start = Instant::now();
        let inside = k.read_one().led_k_mv;
        r.adc_us = r.adc_us.max(start.elapsed().as_micros());
        let late = (start - rise).as_micros() + SAMPLE_HOLD_US > pulse_us;
        // At once, for the boost to have the rest of the frame.
        if pulse >= WARM_UP
            && !late
            && let Some(boost) = regulated.as_mut()
        {
            match headroom.next(boost.duty(), inside) {
                Ok(duty) => boost.hold(duty),
                Err(why) => {
                    disarm();
                    let why = match why {
                        headroom::Fault::LowSupply => {
                            "LED_K under the band at duty 1: the string needs more (FW-22)"
                        }
                        headroom::Fault::Shorted => {
                            "LED_K over the band at the lowest duty: shorted LED (FW-22)"
                        }
                    };
                    return (r, Some(why));
                }
            }
        }
        Timer::at(rise + Duration::from_micros(pulse_us) + period / 2).await;
        let between = k.read_one().led_k_mv;
        let Some(n) = pulse.checked_sub(WARM_UP) else {
            continue;
        };
        critical_section::with(|cs| {
            let cell = PROGRESS.borrow(cs);
            let mut p = cell.get();
            p.pulse = n + 1;
            p.duty = regulated.as_ref().map_or(0, |b| b.duty());
            if !late {
                p.add(inside, between);
            }
            cell.set(p);
        });
        late_run = if late { late_run + 1 } else { 0 };
        if late_run >= LATE_MAX && !dark {
            disarm();
            return (r, Some("LED_K sampled too late for 12 pulses in a row"));
        }
        if late {
            r.late += 1;
            if n == 0 && !dark {
                disarm();
                return (r, Some("LED_K sampled too late to judge the first pulse"));
            }
            continue;
        }
        if n == 0 {
            (r.first_in, r.first_between) = (inside, between);
            r.first_duty = first_duty;
        }
        r.max_in = r.max_in.max(inside);
        r.last_duty = regulated.as_ref().map_or(0, |b| b.duty());
        (r.last_in, r.last_between) = (inside, between);
        if dark {
            continue;
        }
        let pulse_mw = (inside + HALF_DROOP_MV) * I_LED_MAX_MA / 1000;
        r.q1_mw = (u64::from(pulse_mw) * u64::from(lit_us_per_s) / 1_000_000) as u32;
        if inside + SINK_ON_MV > between {
            disarm();
            return (r, Some("the sink is not conducting (FW-22)"));
        }
        if (regulated.is_some() || n + 1 >= POWER_AFTER) && r.q1_mw > P_LIMIT_MW {
            disarm();
            return (r, Some("Q1 over its power limit (FW-22): lower the duty"));
        }
    }
    (r, None)
}

/// The two frames that complete first after the burst's last pulse: its frame is the second
/// when the one before was still being read out.
async fn frames_after(csi: &mut Csi<'_>, deadline: Instant) -> [Option<Frame>; 2] {
    let mut previous = None;
    let first = loop {
        match with_deadline(deadline, csi.wait_frame(previous.take())).await {
            Ok(Ok(f)) if burst_over() => break f,
            Ok(Ok(f)) => previous = Some(f),
            _ => return [None, None],
        }
    };
    let second = with_deadline(deadline, csi.wait_frame(None)).await;
    [Some(first), second.ok().and_then(Result::ok)]
}

/// Mean of every seventh pixel, in tenths.
fn mean_tenths(frame: &[u8]) -> u32 {
    let sum: u32 = frame.iter().step_by(7).map(|&p| u32::from(p)).sum();
    sum * 10 / (frame.len() as u32).div_ceil(7).max(1)
}

/// `frame <dark|lit> <offset>`: fills `out` and returns its length; `None` for any other
/// command. An offset past the end gets the offset alone.
pub async fn frame_chunk(cmd: &str, out: &mut [u8]) -> Option<usize> {
    let mut words = cmd.split_ascii_whitespace();
    if words.next() != Some("frame") {
        return None;
    }
    let index = match words.next() {
        Some("dark") => CSI_BUFFERS,
        Some("lit") => CSI_BUFFERS + 1,
        _ => return None,
    };
    let offset: usize = words.next()?.parse().ok()?;
    let led = LED.lock().await;
    let frame = led
        .as_ref()?
        .psram
        .get(index * BUFFER_LEN..)?
        .get(..FRAME_BYTES)?;
    let data = frame.get(offset..).unwrap_or(&[]);
    let data = &data[..data.len().min(CHUNK)];
    let end = 4 + data.len();
    out.get_mut(..4)?
        .copy_from_slice(&(offset as u32).to_be_bytes());
    out.get_mut(4..end)?.copy_from_slice(data);
    Some(end)
}
