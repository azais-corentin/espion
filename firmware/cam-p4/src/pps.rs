//! The PPS loop-back (`docs/hardware/firmware-rules.md` FW-14; MCU first-board check 8): the
//! EMAC's IEEE 1588 clock (`esp32p4-emac-ptp`) runs free from time 0, without a PTP master,
//! and its PPS0 output (`emac_ptp_pps_pad_out`, GPIO matrix signal 243) drives GPIO32 (`PPS`,
//! TP6). R34 (0 Ω) ties GPIO32 to GPIO33 (`PPS_IN`), an input only, whose rising edges are
//! captured by TG1 timer 0 through ETM: GPIO ETM event channel 0 → ETM channel 0 → the timer's
//! capture task, as `poc-p4-stream`'s `src/ptp/pps.rs` does on its own pad.
//!
//! PPS0 runs in its fixed mode with `PPSCTRL0` = 0: one short pulse (about 36 ns) a second, its
//! rising edge on the second, in binary rollover (measured: poc-p4-stream README, "Measured:
//! ETM and PPS"; the GPIO event caught every such pulse). Both clocks run from the P4's
//! crystal (PTP from PLL_F80M, TG1 from PLL_F80M / 2), so the spacing of the captures is
//! 1 s of TG1 to within the crate's measured ±0.2 ppm.
//!
//! Neither GPIO32's nor GPIO44's EMAC clock function nor GPIO33's TX_EN function is ever
//! selected: GPIO32 is a GPIO-matrix output, GPIO33 a plain GPIO input.
//!
//! `pps.capture` runs at [`CHECK_HZ`] first, to be quick: PASS with [`CHECK_CAPTURES`] captures,
//! each one period ± [`TOLERANCE_PPM`] after the one before. Then PPS0 goes to its one pulse a
//! second, which the task keeps counting for the status line ([`status`]).

use core::cell::Cell;
use core::fmt;

use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use esp_hal::gpio::{Flex, Input, InputConfig, OutputSignal, Pull};
use esp_hal::peripherals::{GPIO32, GPIO33};
use esp32p4_emac_ptp::{Clock, Config, Rollover, Snapshot, Source, Timestamp};
use esp32p4_etm::{CaptureTimer, Divider, Edge, Etm, GpioEvent, TimerClock, TimerIndex, pad_input};

use crate::check;
use crate::net::EmacUp;
use crate::report::Verdict;

/// The clock: PLL_F80M with binary rollover, as `poc-p4-stream` runs it. Descriptor stamps
/// only for PTPv2 event messages (`Snapshot::Filter`): stamping every frame locked the RX
/// path up after a FIFO overflow there (esp32p4-emac-ptp README).
const CONFIG: Config =
    Config::new(Source::PllF80m, Rollover::Binary).with_snapshot(Snapshot::Filter {
        snap_type: 1,
        events_only: false,
        master: false,
    });
/// `PPSCTRL0`: one pulse a second.
const CTRL: u8 = 0;
/// `PPSCTRL0` during the check: n gives a square wave of 2ⁿ Hz in binary rollover.
const CHECK_CTRL: u8 = 6;
const CHECK_HZ: u64 = 1 << CHECK_CTRL;
/// The output pad (`PPS`).
const GPIO_OUT: u8 = 32;
/// The capture pad (`PPS_IN`).
const GPIO_IN: u8 = 33;
/// The capture timer's clock: PLL_F80M / 2, 25 ns.
const CLOCK: TimerClock = TimerClock::PllF80m;
const DIVIDER: u32 = 2;
/// TG1 ticks in one second.
const TICKS_PER_SEC: u64 = 40_000_000;
/// Accepted spacing error.
const TOLERANCE_PPM: u64 = 10;
/// Captures the check waits for (so `CHECK_CAPTURES - 1` spacings).
const CHECK_CAPTURES: u32 = 6;
/// How long the check waits for them.
const CHECK_TIMEOUT: Duration = Duration::from_millis(300);
/// How often the task looks at the latch, during the check and after.
const CHECK_POLL: Duration = Duration::from_millis(2);
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy)]
struct Stats {
    captures: u32,
    /// The last spacing's error against 1 s of TG1, in ppb.
    last_ppb: i64,
    /// Spacings outside the tolerance since boot.
    off: u32,
}

static STATS: Mutex<Cell<Stats>> = Mutex::new(Cell::new(Stats {
    captures: 0,
    last_ppb: 0,
    off: 0,
}));

/// The check's outcome, from the task: (spacings in tolerance, worst error in ppb).
static CHECKED: Signal<CriticalSectionRawMutex, (bool, i64)> = Signal::new();

/// The error of a spacing of `ticks` against a period of `period` ticks, in ppb.
fn error_ppb(ticks: u64, period: u64) -> i64 {
    (ticks as i64 - period as i64) * 1_000_000_000 / period as i64
}

/// Starts the PTP clock and PPS0, sets up the capture, spawns the task and waits for
/// `pps.capture`. `emac`: the EMAC is up (its clocks on); without it the check is skipped.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, in `main`'s future on the main stack: the clock and capture set-up \
    and the check's log lines"
)]
pub async fn start(
    spawner: Spawner,
    emac: Option<&EmacUp>,
    out: GPIO32<'static>,
    inp: GPIO33<'static>,
) {
    if emac.is_none() {
        check!(
            Verdict::Skip,
            "pps.capture",
            "MCU 8",
            "no EMAC, so no PTP clock"
        );
        return;
    }
    // SAFETY: the EMAC is up (`emac`); this is the PTP block's one owner, and nothing changes
    // `HP_SYS_CLKRST` while this call runs (it doesn't yield, and core 1 is not started).
    let mut clock = match unsafe { Clock::start(CONFIG, Timestamp::default()) } {
        Ok(c) => c,
        Err(e) => {
            check!(
                Verdict::Fail,
                "pps.capture",
                "MCU 8",
                "PTP clock start failed: {e}"
            );
            return;
        }
    };
    if let Err(e) = clock.pps_fixed(CHECK_CTRL) {
        check!(
            Verdict::Fail,
            "pps.capture",
            "MCU 8",
            "PPS0 control {CHECK_CTRL}: {e}"
        );
        return;
    }
    let mut pad = Flex::new(out);
    pad.set_output_enable(true);
    OutputSignal::EMAC_PTP_PPS.connect_to(&pad);
    let pps_in = Input::new(inp, InputConfig::default().with_pull(Pull::None));
    // SAFETY: the ETM, TG1 timer 0 and GPIO ETM event channel 0 belong to this module from
    // here on (nothing else in this firmware uses the ETM or TG1), at boot as `Etm::new` and
    // `CaptureTimer::new` require. GPIO33's input is already on (`Input`); `pad_input` only
    // makes sure.
    let (timer, event) = unsafe {
        let etm = Etm::new();
        // `DIVIDER` is in 2..=65536.
        let timer = CaptureTimer::new(TimerIndex::T0, CLOCK, Divider::new(DIVIDER).unwrap());
        pad_input(GPIO_IN);
        let event = GpioEvent::new(0, GPIO_IN, Edge::Rising);
        let ch = etm.channel(0);
        ch.connect(event.event(), timer.capture_task());
        ch.enable();
        (timer, event)
    };
    log::info!(
        "pps: PTP clock {:?} {:?}, increment {} ps; PPS0 PPSCTRL0 {CHECK_CTRL}, then {CTRL}, on GPIO{GPIO_OUT}, rising edges on GPIO{GPIO_IN} captured by TG1 timer 0 at {} ps",
        CONFIG.source,
        CONFIG.rollover,
        CONFIG.increment_ps(),
        timer.tick_ps()
    );
    spawner.spawn(task(timer, clock, pad, pps_in, event).unwrap());
    match with_timeout(CHECK_TIMEOUT, CHECKED.wait()).await {
        Ok((ok, worst)) => check!(
            Verdict::of(ok),
            "pps.capture",
            "MCU 8",
            "{CHECK_CAPTURES} captures on GPIO{GPIO_IN}, at {CHECK_HZ} Hz: worst {worst} ppb (limit ±{TOLERANCE_PPM} ppm)"
        ),
        Err(_) => {
            let n = critical_section::with(|cs| STATS.borrow(cs).get().captures);
            check!(
                Verdict::Fail,
                "pps.capture",
                "MCU 8",
                "{n} of {CHECK_CAPTURES} captures on GPIO{GPIO_IN} in {} ms",
                CHECK_TIMEOUT.as_millis()
            );
        }
    }
}

/// Follows the capture latch: judges the first [`CHECK_CAPTURES`] captures for the check, then
/// counts seconds. Holds the clock, the pads and the event so they stay set up.
#[embassy_executor::task]
async fn task(
    timer: CaptureTimer,
    mut clock: Clock,
    _pad: Flex<'static>,
    _pps_in: Input<'static>,
    _event: GpioEvent,
) -> ! {
    // Nothing else updates the latch (`CaptureTimer::now` is never called), so a new value
    // is a capture.
    let mut last = timer.latched();
    let mut prev: Option<u64> = None;
    let mut next = async |every| {
        loop {
            Timer::after(every).await;
            let v = timer.latched();
            if v != last {
                last = v;
                let spacing = prev.map(|p| v.wrapping_sub(p) & esp32p4_etm::TIMER_MASK);
                prev = Some(v);
                return spacing;
            }
        }
    };

    let mut worst = 0i64;
    for _ in 0..CHECK_CAPTURES {
        if let Some(ticks) = next(CHECK_POLL).await {
            let ppb = error_ppb(ticks, TICKS_PER_SEC / CHECK_HZ);
            if ppb.abs() > worst.abs() {
                worst = ppb;
            }
        }
        count(None);
    }
    CHECKED.signal((worst.unsigned_abs() <= TOLERANCE_PPM * 1000, worst));

    // CTRL is in range.
    let _ = clock.pps_fixed(CTRL);
    // The first capture after the change ends no whole second.
    next(POLL).await;
    loop {
        let ppb = next(POLL).await.map(|t| error_ppb(t, TICKS_PER_SEC));
        count(ppb);
    }
}

/// Counts a capture and, given one, its spacing's error.
fn count(ppb: Option<i64>) {
    critical_section::with(|cs| {
        let cell = STATS.borrow(cs);
        let mut s = cell.get();
        s.captures = s.captures.wrapping_add(1);
        if let Some(ppb) = ppb {
            s.last_ppb = ppb;
            if ppb.unsigned_abs() > TOLERANCE_PPM * 1000 {
                s.off = s.off.wrapping_add(1);
            }
        }
        cell.set(s);
    });
}

/// The status line's PPS field: captures since boot, the last spacing's error and the
/// spacings out of tolerance.
pub fn status() -> Status {
    Status(critical_section::with(|cs| STATS.borrow(cs).get()))
}

/// See [`status`].
pub struct Status(Stats);

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.0;
        write!(f, "pps={} last={}ppb off={}", s.captures, s.last_ppb, s.off)
    }
}
