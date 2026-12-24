//! The PPS loop-back (`docs/hardware/firmware-rules.md` FW-14; MCU first-board check 8): the
//! EMAC's IEEE 1588 clock (`esp32p4-emac-ptp`) runs free from time 0 during the check,
//! and its PPS0 output (`emac_ptp_pps_pad_out`, GPIO matrix signal 243) drives GPIO32 (`PPS`,
//! TP6). R34 (0 Ω) ties GPIO32 to GPIO33 (`PPS_IN`), an input only, whose rising edges are
//! captured by TG1 timer 0 through ETM: GPIO ETM event channel 0 → ETM channel 0 → the timer's
//! capture task, as `poc-p4-stream`'s `src/ptp/pps.rs` does on its own pad.
//!
//! PPS0 has its fixed mode only, in binary rollover (measured: poc-p4-stream README, "Measured:
//! ETM and PPS"): `PPSCTRL0` = 0 is one short pulse (about 36 ns) a second, its rising edge on
//! the second; n is a square wave of 2ⁿ Hz, its falling edge on each period's boundary. Both
//! clocks run from the P4's crystal (PTP from PLL_F80M, TG1 from PLL_F80M / 2), so the spacing of
//! the captures is exact to within the crate's measured ±0.2 ppm.
//!
//! Neither GPIO32's nor GPIO44's EMAC clock function nor GPIO33's TX_EN function is ever
//! selected: GPIO32 is a GPIO-matrix output, GPIO33 a plain GPIO input.
//!
//! `pps.capture` runs at [`CHECK_HZ`], to be quick: PASS with [`CHECK_CAPTURES`] captures, each
//! one period ± [`TOLERANCE_PPM`] after the one before. Then the clock and the capture go to
//! `sync`, which has PPS0 fall on every 1/16 s of the PTP time ([`Pps::follow_boundaries`]). In the
//! `boost-test` build PPS0 goes to its one pulse a second, counted for the status line.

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
pub const CONFIG: Config =
    Config::new(Source::PllF80m, Rollover::Binary).with_snapshot(Snapshot::Filter {
        snap_type: 1,
        events_only: false,
        master: false,
    });
/// `PPSCTRL0`: one pulse a second.
#[cfg(feature = "boost-test")]
const CTRL: u8 = 0;
/// `PPSCTRL0` for `sync`: 16 Hz.
#[cfg(not(feature = "boost-test"))]
pub const EDGE_CTRL: u8 = 4;
/// `PPSCTRL0` during the check: n gives a square wave of 2ⁿ Hz in binary rollover.
const CHECK_CTRL: u8 = 6;
const CHECK_HZ: u64 = 1 << CHECK_CTRL;
/// The output pad (`PPS`).
pub const GPIO_OUT: u8 = 32;
/// The capture pad (`PPS_IN`).
const GPIO_IN: u8 = 33;
/// The capture timer's clock: PLL_F80M / 2, 25 ns.
const CLOCK: TimerClock = TimerClock::PllF80m;
const DIVIDER: u32 = 2;
/// ETM channel and GPIO ETM event channel of the capture.
const ETM_CHANNEL: u8 = 0;
const EVENT_CHANNEL: u8 = 0;
/// TG1 ticks in one second.
const TICKS_PER_SEC: u64 = 40_000_000;
/// Accepted spacing error.
const TOLERANCE_PPM: u64 = 10;
/// Captures the check waits for (so `CHECK_CAPTURES - 1` spacings).
const CHECK_CAPTURES: u32 = 6;
/// How long the check waits for them.
const CHECK_TIMEOUT: Duration = Duration::from_millis(300);
/// How often the latch is looked at, during the check and after.
const CHECK_POLL: Duration = Duration::from_millis(2);
#[cfg(feature = "boost-test")]
const POLL: Duration = Duration::from_millis(50);

/// The error of a spacing of `ticks` against a period of `period` ticks, in ppb.
fn error_ppb(ticks: u64, period: u64) -> i64 {
    (ticks as i64 - period as i64) * 1_000_000_000 / period as i64
}

/// The PTP clock, its PPS output and the capture of its edges, after the check.
pub struct Pps {
    /// TG1 timer 0: its latch holds the last edge. Its count is read only where overwriting the
    /// latch does no harm.
    pub timer: CaptureTimer,
    clock: Option<Clock>,
    /// Held so it stays set up, as the pads.
    _event: GpioEvent,
    _pad: Flex<'static>,
    _pps_in: Input<'static>,
}

/// Starts the PTP clock and PPS0, sets up the capture and runs `pps.capture`. `emac`: the EMAC is
/// up (its clocks on); without it the check is skipped.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, in `main`'s future on the main stack: the clock and capture set-up \
    and the check's log lines"
)]
pub async fn start(
    etm: Etm,
    emac: Option<&EmacUp>,
    out: GPIO32<'static>,
    inp: GPIO33<'static>,
) -> Option<Pps> {
    if emac.is_none() {
        check!(
            Verdict::Skip,
            "pps.capture",
            "MCU 8",
            "no EMAC, so no PTP clock"
        );
        return None;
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
            return None;
        }
    };
    if let Err(e) = clock.pps_fixed(CHECK_CTRL) {
        check!(
            Verdict::Fail,
            "pps.capture",
            "MCU 8",
            "PPS0 control {CHECK_CTRL}: {e}"
        );
        return None;
    }
    let mut pad = Flex::new(out);
    pad.set_output_enable(true);
    OutputSignal::EMAC_PTP_PPS.connect_to(&pad);
    let pps_in = Input::new(inp, InputConfig::default().with_pull(Pull::None));
    // SAFETY: TG1 timer 0, ETM channel 0 and GPIO ETM event channel 0 belong to this module from
    // here on (`camera::time_strobe` has timer 1 and channels 1 and 2), at boot as
    // `CaptureTimer::new` requires. GPIO33's input is already on (`Input`); `pad_input` only
    // makes sure.
    let (timer, event) = unsafe {
        // `DIVIDER` is in 2..=65536.
        let timer = CaptureTimer::new(TimerIndex::T0, CLOCK, Divider::new(DIVIDER).unwrap());
        pad_input(GPIO_IN);
        (timer, GpioEvent::new(EVENT_CHANNEL, GPIO_IN, Edge::Rising))
    };
    let ch = etm.channel(ETM_CHANNEL);
    ch.connect(event.event(), timer.capture_task());
    ch.enable();
    log::info!(
        "pps: PTP clock {:?} {:?}, increment {} ps; PPS0 PPSCTRL0 {CHECK_CTRL} on GPIO{GPIO_OUT}, rising edges on GPIO{GPIO_IN} captured by TG1 timer 0 at {} ps",
        CONFIG.source,
        CONFIG.rollover,
        CONFIG.increment_ps(),
        timer.tick_ps()
    );
    check(&timer).await;
    Some(Pps {
        timer,
        clock: Some(clock),
        _event: event,
        _pad: pad,
        _pps_in: pps_in,
    })
}

/// `pps.capture`: the spacings of the first [`CHECK_CAPTURES`] captures.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, in `main`'s future on the main stack: the check's log lines"
)]
async fn check(timer: &CaptureTimer) {
    let mut captures = 0;
    let mut worst = 0i64;
    let mut edges = Edges::new(timer);
    let all = async {
        while captures < CHECK_CAPTURES {
            if let Some(ticks) = edges.next(timer, CHECK_POLL).await {
                let ppb = error_ppb(ticks, TICKS_PER_SEC / CHECK_HZ);
                if ppb.abs() > worst.abs() {
                    worst = ppb;
                }
            }
            captures += 1;
        }
    };
    if with_timeout(CHECK_TIMEOUT, all).await.is_ok() {
        check!(
            Verdict::of(worst.unsigned_abs() <= TOLERANCE_PPM * 1000),
            "pps.capture",
            "MCU 8",
            "{CHECK_CAPTURES} captures on GPIO{GPIO_IN}, at {CHECK_HZ} Hz: worst {worst} ppb (limit ±{TOLERANCE_PPM} ppm)"
        );
    } else {
        check!(
            Verdict::Fail,
            "pps.capture",
            "MCU 8",
            "{captures} of {CHECK_CAPTURES} captures on GPIO{GPIO_IN} in {} ms",
            CHECK_TIMEOUT.as_millis()
        );
    }
}

/// The captures, one after the other.
struct Edges {
    last: u64,
    prev: Option<u64>,
}

impl Edges {
    fn new(timer: &CaptureTimer) -> Self {
        Self {
            last: timer.latched(),
            prev: None,
        }
    }

    /// Waits for a capture, looking every `every`; ticks since the one before (`None`: it is the
    /// first). Nothing else updates the latch meanwhile, so a new value is a capture.
    async fn next(&mut self, timer: &CaptureTimer, every: Duration) -> Option<u64> {
        loop {
            Timer::after(every).await;
            let v = timer.latched();
            if v != self.last {
                self.last = v;
                return self
                    .prev
                    .replace(v)
                    .map(|p| v.wrapping_sub(p) & esp32p4_etm::TIMER_MASK);
            }
        }
    }
}

#[cfg(not(feature = "boost-test"))]
impl Pps {
    /// Has PPS0 fall on every 1/16 s of the PTP time and captures those falls; gives the clock
    /// out, once.
    pub fn follow_boundaries(&mut self, etm: Etm) -> Option<Clock> {
        let mut clock = self.clock.take()?;
        // `EDGE_CTRL` is in range.
        let _ = clock.pps_fixed(EDGE_CTRL);
        let ch = etm.channel(ETM_CHANNEL);
        ch.disable();
        // SAFETY: the event channel is this module's (`start`).
        let event = unsafe { GpioEvent::new(EVENT_CHANNEL, GPIO_IN, Edge::Falling) };
        ch.connect(event.event(), self.timer.capture_task());
        self._event = event;
        ch.enable();
        Some(clock)
    }
}

#[cfg(feature = "boost-test")]
pub use seconds::{count, status};

/// One pulse a second, counted for the status line.
#[cfg(feature = "boost-test")]
mod seconds {
    use core::cell::Cell;
    use core::fmt;

    use critical_section::Mutex;
    use embassy_executor::Spawner;

    use super::{CTRL, Edges, POLL, Pps, TICKS_PER_SEC, TOLERANCE_PPM, error_ppb};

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

    /// Follows the seconds from here on.
    pub fn count(spawner: Spawner, pps: Pps) {
        spawner.spawn(task(pps).unwrap());
    }

    /// Holds the clock, the pads and the event so they stay set up.
    #[embassy_executor::task]
    async fn task(mut pps: Pps) -> ! {
        if let Some(clock) = pps.clock.as_mut() {
            // CTRL is in range.
            let _ = clock.pps_fixed(CTRL);
        }
        let mut edges = Edges::new(&pps.timer);
        // The first captures after the change end no whole second.
        edges.next(&pps.timer, POLL).await;
        edges.next(&pps.timer, POLL).await;
        loop {
            if let Some(ticks) = edges.next(&pps.timer, POLL).await {
                add(error_ppb(ticks, TICKS_PER_SEC));
            }
        }
    }

    /// Counts a capture and its spacing's error.
    fn add(ppb: i64) {
        critical_section::with(|cs| {
            let cell = STATS.borrow(cs);
            let mut s = cell.get();
            s.captures = s.captures.wrapping_add(1);
            s.last_ppb = ppb;
            if ppb.unsigned_abs() > TOLERANCE_PPM * 1000 {
                s.off = s.off.wrapping_add(1);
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
}
