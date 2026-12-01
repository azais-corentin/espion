//! Board checks of the EMAC's PTP clock, its PPS output and the ETM capture, run once at boot
//! when [`super::CHECKS`] names them, with results in the log (README, "PTP checks").

use embassy_time::{Duration, Timer};
use esp_hal::gpio::{AnyPin, Flex};
use esp_hal::time::Instant;
use esp32p4_emac_ptp::{Clock, Config, Rollover, Source, Timestamp, regs};
use esp32p4_etm::{
    CaptureTimer, Comparator, Divider, Edge, Etm, GpioAction, GpioTask, SystimerCompare,
    TimerClock, TimerIndex, systimer_now,
};
use log::{error, info};

use super::pps;

/// A board check.
#[derive(Clone, Copy, Debug)]
pub enum Check {
    /// The clock in each source and rollover: its rate against SYSTIMER at the nominal addend
    /// and at ±100 ppm, steps of ±1 s, ±1 µs and ±123 ns, reads across the second rollover,
    /// and the read-back of the registers the TRM does not document.
    Clock,
    /// The ETM round trip on one pad (TG1 alarm → GPIO22 toggle task → the pad's own input →
    /// TG1 capture) at 25 and 50 ns ticks, and TG1 against SYSTIMER (SYSTIMER compare → ETM
    /// → TG1 capture).
    Etm,
    /// PPS0 on GPIO22, captured through its own input: the fixed rates in both rollovers
    /// (period, spread, the phase of the edges against the PTP clock, the pulse width), and an
    /// attempt at the flexible PPS.
    Pps,
}

/// Seconds of each rate measurement.
const RATE_SECS: u64 = 5;
/// Repeats of each step (the median is reported).
const STEP_REPEATS: usize = 5;
/// Reads of the clock across a second rollover.
const ROLLOVER_READS: u32 = 300_000;

/// Runs the checks [`super::CHECKS`] names.
pub async fn run() {
    for c in super::CHECKS {
        match c {
            Check::Clock => clock().await,
            Check::Etm => etm(),
            Check::Pps => pps_rates(),
        }
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "a boot check (feature `ptp-checks`), once, on the main stack before any service"
)]
async fn clock() {
    let configs = [
        super::CONFIG,
        Config::new(Source::Xtal, Rollover::Digital),
        Config::new(Source::PllF80m, Rollover::Binary),
        Config::new(Source::Xtal, Rollover::Binary),
        // ESP-IDF's default increment.
        Config::new(Source::Xtal, Rollover::Digital).with_increment(40),
        // Again, to tell its first run's figures from a first-start effect.
        super::CONFIG,
    ];
    for (n, cfg) in configs.into_iter().enumerate() {
        // SAFETY: the network is up, so the EMAC's clocks are on; nothing else touches its
        // PTP registers while the checks run (they run before PTP starts).
        let mut c = match unsafe {
            Clock::start(
                cfg,
                Timestamp {
                    secs: 1_000,
                    nanos: 0,
                },
            )
        } {
            Ok(c) => c,
            Err(e) => {
                error!("ptp check: {cfg:?}: start failed: {e}");
                continue;
            }
        };
        info!(
            "ptp check: {:?} {:?}, increment {} ({} ps), nominal addend {}, time {}",
            cfg.source,
            cfg.rollover,
            cfg.increment,
            cfg.increment_ps(),
            c.reader().nominal_addend(),
            c.now()
        );
        if n == 0 {
            // After the start: the reference clock runs and TSENA is on.
            undocumented_fields();
        }
        for ppt in [0i64, 100_000_000, -100_000_000] {
            if let Err(e) = c.set_frequency_ppt(ppt) {
                error!("ptp check: rate {ppt} ppt: {e}");
                continue;
            }
            let ppb = rate_ppb(&c).await;
            info!(
                "ptp check:   rate set {:+} ppb, measured {:+} ppb against SYSTIMER over {RATE_SECS} s (addend {:+} ppt)",
                ppt / 1000,
                ppb,
                c.reader().frequency_ppt()
            );
        }
        let _ = c.set_frequency_ppt(0);
        let base = median_step(&mut c, 0);
        for off in [1_000_000_000i64, -1_000_000_000, 1_000, -1_000, 123, -123] {
            let e = median_step(&mut c, off);
            info!(
                "ptp check:   step {off:+} ns: applied {:+} ns (error {:+} ns against the step-0 baseline of {base} ns)",
                off + e - base,
                e - base
            );
        }
        rollover_reads(&mut c);
    }
}

/// The rate of the clock against SYSTIMER (`esp_hal::time::Instant`, 1 µs) over
/// [`RATE_SECS`], ppb.
async fn rate_ppb(c: &Clock) -> i64 {
    let pair = || critical_section::with(|_| (Instant::now(), c.now()));
    let (s0, p0) = pair();
    Timer::after(Duration::from_secs(RATE_SECS)).await;
    let (s1, p1) = pair();
    let sys_ns = (s1 - s0).as_micros() as i64 * 1000;
    let ptp_ns = p1.nanos_since(p0);
    (ptp_ns - sys_ns) * 1_000_000_000 / sys_ns
}

/// The median over [`STEP_REPEATS`] of the time from a read just before a step of `off` ns to
/// the read just after it, less `off`, ns; interrupts masked meanwhile.
fn median_step(c: &mut Clock, off: i64) -> i64 {
    let mut v = [0i64; STEP_REPEATS];
    for x in &mut v {
        *x = critical_section::with(|_| {
            let t0 = c.now();
            match c.step(off) {
                Ok(t1) => t1.nanos_since(t0) - off,
                Err(e) => {
                    error!("ptp check: step {off}: {e}");
                    i64::MIN
                }
            }
        });
    }
    v.sort_unstable();
    if off == 0 {
        info!("ptp check:   step 0 samples (sorted): {v:?} ns");
    }
    v[STEP_REPEATS / 2]
}

/// Sets the time 50 ms before a whole second and reads it [`ROLLOVER_READS`] times: reads
/// that went backwards, the largest gap between two reads, the seconds crossed.
fn rollover_reads(c: &mut Clock) {
    if let Err(e) = c.set_time(Timestamp {
        secs: 2_000,
        nanos: 950_000_000,
    }) {
        error!("ptp check: set_time: {e}");
        return;
    }
    let first = c.now();
    let mut prev = first;
    let (mut back, mut gap) = (0u32, 0i64);
    for _ in 0..ROLLOVER_READS {
        let t = c.now();
        let d = t.nanos_since(prev);
        if d < 0 {
            back += 1;
        }
        gap = gap.max(d);
        prev = t;
    }
    info!(
        "ptp check:   {ROLLOVER_READS} reads from {first} to {prev}: {back} backwards, largest gap {gap} ns, {} seconds crossed",
        prev.secs - first.secs
    );
}

/// The PPS and auxiliary-snapshot registers the TRM does not document: their reset values,
/// and whether a pattern written to the PPS0 interval and width reads back.
fn undocumented_fields() {
    info!(
        "ptp check: after reset: TSCR {:#010x} PPSCR {:#010x} PPS0INTR {:#010x} PPS0WIDTH {:#010x} ATNR {:#010x} ATSR {:#010x} TSSR {:#010x}",
        regs::read(regs::TSCR),
        regs::read(regs::PPSCR),
        regs::read(regs::PPS0INTR),
        regs::read(regs::PPS0WIDTH),
        regs::read(regs::ATNR),
        regs::read(regs::ATSR),
        regs::read(regs::TSSR),
    );
    for (name, off) in [
        ("PPS0INTR", regs::PPS0INTR),
        ("PPS0WIDTH", regs::PPS0WIDTH),
        ("PPSCR", regs::PPSCR),
    ] {
        let before = regs::read(off);
        let pattern = if off == regs::PPSCR {
            0x0000_0060
        } else {
            0xA5C3_5A3C
        };
        // SAFETY: the checks own the PTP block (no PTP runs yet); PPSCR gets TRGTMODSEL0 only
        // (no command, PPSEN0 off), and every register is restored.
        let back = unsafe {
            regs::write(off, pattern);
            let back = regs::read(off);
            regs::write(off, before);
            back
        };
        info!("ptp check: {name}: wrote {pattern:#010x}, read {back:#010x}");
    }
}

/// Samples of each ETM measurement.
const ETM_SAMPLES: u32 = 10_000;

/// Spread of a series of `i64`.
#[derive(Clone, Copy, Default)]
struct Stats {
    n: u32,
    min: i64,
    max: i64,
    sum: i64,
}

impl Stats {
    fn add(&mut self, v: i64) {
        if self.n == 0 {
            (self.min, self.max) = (v, v);
        }
        self.min = self.min.min(v);
        self.max = self.max.max(v);
        self.sum += v;
        self.n += 1;
    }

    fn mean(&self) -> i64 {
        self.sum.checked_div(i64::from(self.n)).unwrap_or(0)
    }
}

/// Spins until the timer's latch differs from `before` (a capture), at most `limit_us`.
fn wait_capture(timer: &CaptureTimer, before: u64, limit_us: u64) -> Option<u64> {
    let t0 = Instant::now();
    loop {
        let v = timer.latched();
        if v != before {
            return Some(v);
        }
        if (Instant::now() - t0).as_micros() > limit_us {
            return None;
        }
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "a boot check (feature `ptp-checks`), once, on the main stack before any service"
)]
fn etm() {
    // SAFETY: the checks own the ETM, TG1, the GPIO ETM channels and GPIO22 while they run
    // (PTP and its PPS start after them).
    let etm = unsafe { Etm::new() };
    // SAFETY: GPIO22 is free (see `pps::GPIO`); the pad is a plain GPIO output with its input
    // on, which the GPIO task channel toggles.
    let mut pad = Flex::new(unsafe { AnyPin::steal(pps::GPIO) });
    pad.set_input_enable(true);
    pad.set_output_enable(true);
    for (clock, name) in [
        (TimerClock::PllF80m, "PLL_F80M/2"),
        (TimerClock::Xtal, "XTAL/2"),
    ] {
        // SAFETY: as above.
        let (timer, task, event) = unsafe {
            let timer = CaptureTimer::new(TimerIndex::T0, clock, Divider::new(2).unwrap());
            let task = GpioTask::new(0, pps::GPIO, GpioAction::Toggle);
            let event = pps::capture(etm, &timer, 1, 0, pps::GPIO, Edge::Any);
            (timer, task, event)
        };
        let ch = etm.channel(0);
        ch.connect(timer.alarm_event(), task.task());
        ch.enable();
        let tick = i64::from(timer.tick_ps());
        let lead = 100_000_000 / tick as u64; // 100 µs
        let (mut s, mut lost) = (Stats::default(), 0u32);
        for _ in 0..ETM_SAMPLES {
            let (before, at) = critical_section::with(|_| {
                let now = timer.now();
                timer.set_alarm(now + lead);
                timer.enable_alarm();
                (now, now + lead)
            });
            match wait_capture(&timer, before, 1000) {
                Some(c) => s.add(c as i64 - at as i64),
                None => lost += 1,
            }
        }
        info!(
            "ptp check: ETM round trip, {name} ({tick} ps): TG1 alarm -> GPIO{} toggle task -> its own input -> TG1 capture: {} samples, {lost} lost, min {} mean {} max {} ticks ({}..{} ns)",
            pps::GPIO,
            s.n,
            s.min,
            s.mean(),
            s.max,
            s.min * tick / 1000,
            s.max * tick / 1000
        );
        etm.channel(0).disable();
        etm.channel(1).disable();
        task.release();
        event.disable();
    }
    // TG1 (PLL_F80M / 2, 40 MHz) against SYSTIMER (16 MHz): 2.5 TG1 ticks per SYSTIMER tick.
    // SAFETY: as above; comparator 2 is used by neither esp-hal's `Instant` nor esp-rtos.
    let (timer, cmp) = unsafe {
        (
            CaptureTimer::new(
                TimerIndex::T0,
                TimerClock::PllF80m,
                Divider::new(2).unwrap(),
            ),
            SystimerCompare::new(Comparator::C2),
        )
    };
    let ch = etm.channel(2);
    ch.connect(cmp.event(), timer.capture_task());
    ch.enable();
    let (mut res, mut lost) = (Stats::default(), 0u32);
    let mut first: Option<(u64, u64)> = None;
    let mut last = (0u64, 0u64);
    for _ in 0..ETM_SAMPLES {
        let before = timer.now();
        let target = systimer_now() + 1600; // 100 µs
        cmp.arm(target);
        let Some(c) = wait_capture(&timer, before, 1000) else {
            lost += 1;
            continue;
        };
        let (s0, c0) = *first.get_or_insert((target, c));
        // Residual against exactly 2.5 TG1 ticks per SYSTIMER tick, in half TG1 ticks.
        res.add(2 * (c as i64 - c0 as i64) - 5 * (target as i64 - s0 as i64));
        last = (target, c);
    }
    cmp.disable();
    ch.disable();
    if let Some((s0, c0)) = first {
        let (ds, dc) = (last.0 - s0, last.1 - c0);
        info!(
            "ptp check: TG1 vs SYSTIMER: {} samples, {lost} lost, over {ds} SYSTIMER ticks: TG1/SYSTIMER = {dc}/{ds} (2.5 expected; error {} ppb); residual against 2.5 min {} max {} half-ticks ({}..{} ns); offset TG1 - 2.5 x SYSTIMER = {} ticks at the first",
            res.n,
            (2 * dc as i64 - 5 * ds as i64) * 1_000_000_000 / (5 * ds as i64),
            res.min,
            res.max,
            res.min * 25 / 2,
            res.max * 25 / 2,
            c0 as i64 - (5 * s0 / 2) as i64
        );
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "a boot check (feature `ptp-checks`), once, on the main stack before any service"
)]
fn pps_rates() {
    // SAFETY: as in `etm`.
    let (etm, timer) = unsafe {
        (
            Etm::new(),
            CaptureTimer::new(
                TimerIndex::T0,
                pps::CLOCK,
                Divider::new(pps::DIVIDER).unwrap(),
            ),
        )
    };
    let tick = i64::from(timer.tick_ps());
    let _pad = pps::pad();
    for rollover in [Rollover::Digital, Rollover::Binary] {
        let cfg = Config::new(Source::PllF80m, rollover);
        // SAFETY: as in `clock`.
        let mut clock = match unsafe {
            Clock::start(
                cfg,
                Timestamp {
                    secs: 100,
                    nanos: 0,
                },
            )
        } {
            Ok(c) => c,
            Err(e) => {
                error!("ptp check: {cfg:?}: {e}");
                continue;
            }
        };
        for ctrl in [0u8, 1, 2, 3, 4, 8, 12, 15] {
            let _ = clock.pps_fixed(ctrl);
            let mut phase = [None; 2];
            let mut period_ns = 0i64;
            for (j, edge) in [Edge::Rising, Edge::Falling].into_iter().enumerate() {
                // SAFETY: as in `etm`.
                let event = unsafe { pps::capture(etm, &timer, 0, 0, pps::GPIO, edge) };
                let window_us = if ctrl == 0 { 2_600_000 } else { 1_100_000 };
                let (tg, ptp, gap) = critical_section::with(|_| {
                    let a = timer.now();
                    let p = clock.now();
                    let b = timer.now();
                    (a + (b - a) / 2, p, b - a)
                });
                let mut before = timer.latched();
                let (mut s, mut n) = (Stats::default(), 0u32);
                let (mut first, mut prev) = (None, None);
                let t0 = Instant::now();
                while (Instant::now() - t0).as_micros() < window_us {
                    let v = timer.latched();
                    if v == before {
                        continue;
                    }
                    before = v;
                    n += 1;
                    first.get_or_insert(v);
                    if let Some(p) = prev {
                        s.add((v - p) as i64);
                    }
                    prev = Some(v);
                }
                etm.channel(0).disable();
                event.disable();
                if s.n > 0 {
                    period_ns = (s.mean() * tick + 500) / 1000;
                }
                // The PTP time of the first captured edge, on the grid of whole periods.
                let ph = first.filter(|_| period_ns > 0).map(|c| {
                    let at = ptp.as_nanos() as i64 + (c as i64 - tg as i64) * tick / 1000;
                    at.rem_euclid(period_ns)
                });
                phase[j] = ph;
                info!(
                    "ptp check: PPS {rollover:?} PPSCTRL0 {ctrl} {edge:?}: {n} captures, spacing min {} mean {} max {} ticks = {period_ns} ns ({} mHz); first edge at {ph:?} ns into its period (pair read gap {gap} ticks)",
                    s.min,
                    s.mean(),
                    s.max,
                    if period_ns > 0 {
                        1_000_000_000_000 / period_ns
                    } else {
                        0
                    }
                );
            }
            if let [Some(r), Some(f)] = phase {
                info!(
                    "ptp check: PPS {rollover:?} PPSCTRL0 {ctrl}: high for {} ns of {period_ns} ns",
                    (f - r).rem_euclid(period_ns.max(1))
                );
            }
        }
        // Flexible PPS (absent: README, "PTP checks"): the DWC GMAC's 1 ms train starting 0.5 s
        // from now, written as that core takes it, then what reads back and what the pad does.
        let _ = clock.pps_fixed(0);
        let units = (1_000_000_000_000 / cfg.rollover.increment_fs(cfg.increment)) as u32;
        let start = Timestamp::from_nanos(clock.now().as_nanos() + 500_000_000);
        // SAFETY: the checks own the PTP block; PPS0 goes back to its fixed mode below.
        unsafe {
            regs::write(regs::PPS0INTR, units - 1);
            regs::write(regs::PPS0WIDTH, units / 2 - 1);
            regs::write(regs::TTSR, start.secs as u32);
            regs::write(regs::TTNR, cfg.rollover.nanos_to_sub(start.nanos));
            regs::write(regs::PPSCR, regs::PPSEN0 | 3 << regs::TRGTMODSEL0_SHIFT | 2);
        }
        info!(
            "ptp check: flexible PPS0 {rollover:?}: train from {start}, {units} increments (1 ms); PPSCR {:#010x} PPS0INTR {:#010x} PPS0WIDTH {:#010x} TTSR {} TTNR {:#010x}",
            regs::read(regs::PPSCR),
            regs::read(regs::PPS0INTR),
            regs::read(regs::PPS0WIDTH),
            regs::read(regs::TTSR),
            regs::read(regs::TTNR)
        );
        // SAFETY: as in `etm`.
        let event = unsafe { pps::capture(etm, &timer, 0, 0, pps::GPIO, Edge::Rising) };
        let mut before = timer.latched();
        let (mut n, mut s, mut prev) = (0u32, Stats::default(), None);
        let t0 = Instant::now();
        while (Instant::now() - t0).as_micros() < 1_600_000 {
            let v = timer.latched();
            if v != before {
                before = v;
                n += 1;
                if let Some(p) = prev {
                    s.add((v - p) as i64);
                }
                prev = Some(v);
            }
        }
        etm.channel(0).disable();
        event.disable();
        info!(
            "ptp check: flexible PPS0 {rollover:?}: {n} rising edges in 1.6 s, spacing min {} max {} ticks",
            s.min, s.max
        );
        let _ = clock.pps_fixed(0);
    }
}
