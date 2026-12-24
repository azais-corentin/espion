//! The OV9281 module on J4: the automatic probe at boot and, when a module answers, the
//! capture test (`docs/hardware/firmware-rules.md` FW-15 to FW-18, `docs/hardware/camera.md`).
//!
//! **Probe.** `CAM_EN` to its on level (low, FW-17), SCCB released (SCL, then SDA: a STOP),
//! FW-20's bus recovery, and the sensor's chip ID read at both SCCB addresses. With no
//! answer, SCCB goes low again and `CAM_EN` back to its off level.
//!
//! **Capture**, only after an SCCB ACK (FW-15), LEDs off (`LED_EN` stays low):
//! 1. 640×400 RAW8 binned, external trigger: XVS from an RMT loop at [`XVS_PERIOD_US`];
//!    frames counted against the XVS edges, the CSI host, bridge and DMA error counters read
//!    (`cam.capture`: the XVS wire and the trigger).
//! 2. 1280×800 RAW8 free-running at 120 fps, the largest frame the link carries at this rate,
//!    the same counters (`cam.capture_full`), with STROBE on and a [`EXPOSURE_NS`] exposure:
//!    every STROBE pulse counted in the GPIO interrupt and timed by hardware, its width and
//!    period (`cam.strobe`). Free-running, so a missing XVS doesn't fail STROBE too.
//!
//! Then XVS stops, the sensor goes to standby, SCCB goes low and `CAM_EN` to its off level.
//!
//! STROBE's width comes from a timer that its own edges reset and latch through ETM (FW-16,
//! [`time_strobe`]), to 25 ns; its period from the interrupt's time, a few µs of jitter.

use core::cell::{Cell, RefCell};
use core::fmt;

use cam_logic::budget::PULSE_TOLERANCE_NS;
use critical_section::{CriticalSection, Mutex};
use embassy_time::{Delay, Duration, Instant, Timer, with_timeout};
use esp_hal::Blocking;
use esp_hal::gpio::{Event, Input, InputConfig, Level, Output, OutputConfig, Pull};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::peripherals::{GPIO7, GPIO8, GPIO9, GPIO12, I2C1, VDMA_CH0};
use esp_hal::ram;
use esp_hal::rmt::{ChannelCreator, LoopMode, PulseCode, TxChannelConfig, TxChannelCreator};
use esp32p4_csi::{Config as CsiConfig, Csi, LdoChannel, Stats, enable_ldo};
use esp32p4_etm::{CaptureTimer, Divider, Edge, Etm, GpioEvent, TimerClock, TimerIndex, TimerTask};
use ov9281::{Address, Exposure, Format, Mode, Ov9281, Readout, Strobe, Tolerance, limits};

use crate::board::{self, CameraOff};
use crate::report::Verdict;
use crate::{check, event};

/// SCCB clock (FW-17: ≤ 400 kHz).
const SCCB_KHZ: u32 = 400;
/// Wait after a `CAM_EN` change before the first SCCB access: the module's regulators and
/// the sensor's power-up (OV9281 datasheet: 8.2 ms from XSHUTDOWN high to the first SCCB
/// transaction, rounded up).
const CAM_EN_SETTLE: Duration = Duration::from_millis(20);
/// The RMT counter clock divided by this gives XVS's tick: 40 MHz / 200 = 5 µs.
const XVS_DIVIDER: u8 = 200;
/// XVS tick, µs.
const XVS_TICK_US: u32 = 5;
/// XVS high time in ticks (10 µs; FSIN needs ≥ 209 ns, `limits::FSIN_MIN_HIGH_XVCLK`).
const XVS_HIGH_TICKS: u16 = 2;
/// XVS period: 1667 ticks of 5 µs, 8335 µs (119.98 Hz), the closest at or under 120 Hz.
const XVS_PERIOD_US: u32 = 8335;
/// Exposure of the triggered capture, ns (≤ 0.5 ms, FW-9, though the LEDs stay off).
const EXPOSURE_NS: u32 = 400_000;
/// STROBE width accepted over the set exposure (FW-9's assumption, LED check 5).
pub const STROBE_TOLERANCE_US: u64 = PULSE_TOLERANCE_NS as u64 / 1000;
/// Length of the triggered capture and of the free-running pass: 12 frames each.
const TRIGGERED_RUN: Duration = Duration::from_millis(100);
const FREE_RUN: Duration = Duration::from_millis(100);
/// Wait after a stream start before frames count: two frames.
const FIRST_FRAMES: Duration = Duration::from_millis(17);
/// Frames the CSI driver rotates.
const BUFFERS: usize = 3;
/// Every buffer holds the largest frame (1280×800 RAW8), rounded to the 128-byte PSRAM line.
pub const BUFFER_LEN: usize =
    Csi::buffer_len(&CsiConfig::new(1280, 800, limits::LANE_MBPS)).next_multiple_of(128);
/// PSRAM the capture passes take.
pub const PSRAM_LEN: usize = BUFFERS * BUFFER_LEN;

/// What the camera test takes from `main`.
pub struct Resources {
    pub i2c: I2C1<'static>,
    pub vdma: VDMA_CH0<'static>,
    pub strobe: GPIO12<'static>,
    pub xvs_rmt: ChannelCreator<'static, Blocking, 1>,
    pub psram: Option<&'static mut [u8]>,
}

/// The part of [`Resources`] the capture passes use.
struct Capture {
    vdma: VDMA_CH0<'static>,
    strobe: GPIO12<'static>,
    xvs_rmt: ChannelCreator<'static, Blocking, 1>,
    psram: Option<&'static mut [u8]>,
}

/// The sensor on the SCCB bus.
pub type Cam<'d> = Ov9281<I2c<'d, esp_hal::Async>>;

/// The STROBE pulses since the count started.
#[derive(Clone, Copy)]
pub struct StrobeStats {
    /// Pulses that have ended.
    pub pulses: u32,
    /// Their widths, timed by hardware.
    pub width_min_ns: u32,
    pub width_max_ns: u32,
    /// The interrupt's time at the last end, and the spacing of the ends.
    last_end_us: u64,
    period_min_us: u64,
    period_max_us: u64,
}

impl StrobeStats {
    const NEW: Self = Self {
        pulses: 0,
        width_min_ns: u32::MAX,
        width_max_ns: 0,
        last_end_us: 0,
        period_min_us: u64::MAX,
        period_max_us: 0,
    };
}

static STROBE_PIN: Mutex<RefCell<Option<Input<'static>>>> = Mutex::new(RefCell::new(None));
static STROBE: Mutex<Cell<StrobeStats>> = Mutex::new(Cell::new(StrobeStats::NEW));
/// TG1 timer 1: zeroed by STROBE's rising edge and latched by its falling one ([`time_strobe`]).
static STROBE_TIMER: Mutex<RefCell<Option<CaptureTimer>>> = Mutex::new(RefCell::new(None));

/// STROBE's pad.
const STROBE_GPIO: u8 = 12;
/// [`STROBE_TIMER`]'s tick: PLL_F80M / 2.
const STROBE_DIVIDER: u32 = 2;
const STROBE_TICK_NS: u64 = 25;
/// Two ends closer than this are one pulse whose two edges gave an interrupt each, both served
/// after it ended.
const SAME_PULSE_US: u64 = 1000;

/// The ETM channel of STROBE's rising edge.
pub const ETM_STROBE_RISE: u8 = 1;
pub const ETM_STROBE_FALL: u8 = 2;

/// Times STROBE's pulses in hardware (FW-16): through ETM, the rising edge reloads TG1 timer 1
/// with 0 and the falling edge captures it, so its latch holds the last pulse's width, however
/// late the interrupt. GPIO ETM event channels 1 and 2, ETM channels 1 and 2.
///
/// # Safety
///
/// At boot, before core 1 starts: those channels and TG1 timer 1 are this module's, and nothing
/// else changes `HP_SYS_CLKRST` during the call (`CaptureTimer::new`).
pub unsafe fn time_strobe(etm: Etm) {
    // SAFETY: as this function requires. The divider is in 2..=65536.
    let (timer, rise, fall) = unsafe {
        (
            CaptureTimer::new(
                TimerIndex::T1,
                TimerClock::PllF80m,
                Divider::new(STROBE_DIVIDER).unwrap(),
            ),
            GpioEvent::new(1, STROBE_GPIO, Edge::Rising),
            GpioEvent::new(2, STROBE_GPIO, Edge::Falling),
        )
    };
    etm.channel(ETM_STROBE_RISE)
        .connect(rise.event(), timer.task(TimerTask::Reload));
    etm.channel(ETM_STROBE_FALL)
        .connect(fall.event(), timer.capture_task());
    etm.channel(ETM_STROBE_RISE).enable();
    etm.channel(ETM_STROBE_FALL).enable();
    critical_section::with(|cs| STROBE_TIMER.borrow_ref_mut(cs).replace(timer));
}

/// Whether STROBE is high now.
#[cfg(not(feature = "boost-test"))]
pub fn strobe_high() -> bool {
    // SAFETY: a read of the pads' levels.
    let gpio = unsafe { esp32p4::GPIO::steal() };
    gpio.in_().read().bits() & (1 << STROBE_GPIO) != 0
}

/// Gives up the timing of STROBE's width, after the boot checks: the timer, and the events of
/// STROBE's rising and falling edge, whose ETM channels ([`ETM_STROBE_RISE`], [`ETM_STROBE_FALL`])
/// are off for their new use. STROBE's pad stays an input.
#[cfg(not(feature = "boost-test"))]
pub fn take_strobe_timer(etm: Etm) -> Option<(CaptureTimer, [esp32p4_etm::ids::EventId; 2])> {
    let timer = critical_section::with(|cs| STROBE_TIMER.borrow_ref_mut(cs).take())?;
    etm.channel(ETM_STROBE_RISE).disable();
    etm.channel(ETM_STROBE_FALL).disable();
    // GPIO ETM event channels 1 and 2, as `time_strobe` bound them.
    let event = esp32p4_etm::ids::gpio_event;
    Some((timer, [event(1, Edge::Rising), event(2, Edge::Falling)]))
}

/// Called by the GPIO interrupt handler ([`crate::power`] owns it) on every GPIO interrupt:
/// counts a STROBE pulse at its end. A pulse shorter than the interrupt's latency has ended
/// before its rising edge is served; its falling edge may then interrupt again.
#[ram]
pub fn on_gpio(cs: CriticalSection<'_>) {
    let mut slot = STROBE_PIN.borrow_ref_mut(cs);
    let Some(pin) = slot.as_mut() else { return };
    if !pin.is_interrupt_set() {
        return;
    }
    // Before the level: an edge after the reading then interrupts again.
    pin.clear_interrupt();
    let high = pin.is_high();
    let at = Instant::now();
    if high {
        #[cfg(feature = "led-test")]
        crate::led::on_rise(cs, at);
        return;
    }
    let now = at.as_micros();
    let cell = STROBE.borrow(cs);
    let mut s = cell.get();
    if s.pulses > 0 {
        let period = now - s.last_end_us;
        if period < SAME_PULSE_US {
            return;
        }
        s.period_min_us = s.period_min_us.min(period);
        s.period_max_us = s.period_max_us.max(period);
    }
    let ticks = STROBE_TIMER
        .borrow_ref(cs)
        .as_ref()
        .map_or(0, CaptureTimer::latched);
    let width_ns = u32::try_from(ticks * STROBE_TICK_NS).unwrap_or(u32::MAX);
    s.pulses += 1;
    s.last_end_us = now;
    s.width_min_ns = s.width_min_ns.min(width_ns);
    s.width_max_ns = s.width_max_ns.max(width_ns);
    cell.set(s);
    #[cfg(feature = "led-test")]
    crate::led::on_end(cs, at, width_ns);
}

/// Counts STROBE's pulses from zero, in the GPIO interrupt, until [`unwatch_strobe`].
pub fn watch_strobe(strobe: GPIO12<'static>) {
    let pin = Input::new(strobe, InputConfig::default().with_pull(Pull::None));
    critical_section::with(|cs| {
        STROBE.borrow(cs).set(StrobeStats::NEW);
        STROBE_PIN
            .borrow_ref_mut(cs)
            .insert(pin)
            .listen(Event::AnyEdge);
    });
}

pub fn unwatch_strobe() {
    critical_section::with(|cs| {
        if let Some(mut pin) = STROBE_PIN.borrow_ref_mut(cs).take() {
            pin.unlisten();
        }
    });
}

/// The pulses since [`watch_strobe`].
pub fn strobe_stats() -> StrobeStats {
    critical_section::with(|cs| STROBE.borrow(cs).get())
}

/// Whether STROBE pulses of `s` match an exposure of `exposure_us`: not shorter by 1 µs, and at
/// most [`STROBE_TOLERANCE_US`] longer (FW-9).
pub fn strobe_matches(s: &StrobeStats, exposure_us: u64) -> bool {
    u64::from(s.width_min_ns) + 1000 >= exposure_us * 1000
        && u64::from(s.width_max_ns) <= (exposure_us + STROBE_TOLERANCE_US) * 1000
}

/// A time in ns, shown in µs with one decimal.
pub struct Micros(pub u32);

impl fmt::Display for Micros {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0 / 1000, self.0 % 1000 / 100)
    }
}

/// Powers the module and finds the sensor, for a session after the boot checks. `None`: no
/// answer; the caller turns the camera off ([`CameraOff::power_off`]) either way.
#[cfg(any(feature = "led-test", not(feature = "boost-test")))]
#[allow(
    clippy::large_stack_frames,
    reason = "awaited inside the service task's future, in static storage; the lint adds up its locals"
)]
pub async fn power_on<'a>(i2c1: I2C1<'a>, pins: &'a mut CameraOff) -> Option<Cam<'a>> {
    let cfg = I2cConfig::default().with_frequency(esp_hal::time::Rate::from_khz(SCCB_KHZ));
    pins.cam_en.set_level(board::CAM_EN_ON);
    Timer::after(CAM_EN_SETTLE).await;
    board::i2c_recover(pins.sccb_sda.reborrow(), pins.sccb_scl.reborrow());
    let i2c = sccb(i2c1, &mut pins.sccb_sda, &mut pins.sccb_scl, cfg)?;
    let mut cam = Ov9281::new(i2c, Address::Primary);
    if cam.identify().await.is_err() {
        cam = Ov9281::new(cam.release(), Address::Alternate);
        cam.identify().await.ok()?;
    }
    Some(cam)
}

/// Runs the probe and, with a module present, the capture test; leaves the camera off.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
pub async fn run(pins: &mut CameraOff, r: Resources) {
    let Resources {
        i2c: mut i2c1,
        vdma,
        strobe,
        xvs_rmt,
        psram,
    } = r;
    let cfg = I2cConfig::default().with_frequency(esp_hal::time::Rate::from_khz(SCCB_KHZ));
    pins.cam_en.set_level(board::CAM_EN_ON);
    Timer::after(CAM_EN_SETTLE).await;
    // Releases SCL, then SDA (a STOP), then FW-20's 9 clocks and STOP.
    let free = board::i2c_recover(pins.sccb_sda.reborrow(), pins.sccb_scl.reborrow());
    let Some(i2c) = sccb(i2c1.reborrow(), &mut pins.sccb_sda, &mut pins.sccb_scl, cfg) else {
        pins.power_off();
        return;
    };
    let mut cam = Ov9281::new(i2c, Address::Primary);
    if let Err(e) = cam.identify().await {
        log::info!("cam: no OV9281 at the primary SCCB address ({e:?})");
        cam = Ov9281::new(cam.release(), Address::Alternate);
        if let Err(e) = cam.identify().await {
            drop(cam);
            pins.power_off();
            check!(
                Verdict::Skip,
                "cam.probe",
                "board 15, camera 2",
                "no OV9281 on SCCB at either address with CAM_EN on ({e:?}), bus free: {free}: camera absent; SCCB and XVS low, CAM_EN off"
            );
            return;
        }
    }
    check!(
        Verdict::Pass,
        "cam.probe",
        "board 15, camera 2",
        "OV9281 (chip ID 0x9281) answers with CAM_EN on (low); SCCB at {SCCB_KHZ} kHz, bus free: {free}"
    );

    let parts = Capture {
        vdma,
        strobe,
        xvs_rmt,
        psram,
    };
    capture(&mut cam, parts, &mut pins.xvs).await;

    if let Err(e) = cam.stop().await {
        log::error!("cam: stop failed: {e:?}");
    }
    drop(cam);
    pins.power_off();
    check!(
        Verdict::Pass,
        "cam.off",
        "camera 3",
        "XVS stopped and low, sensor in standby, SCCB low, CAM_EN at its off level"
    );
}

/// The two capture passes.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
async fn capture(cam: &mut Cam<'_>, mut r: Capture, xvs: &mut GPIO7<'static>) {
    let Some(psram) = r.psram.take() else {
        check!(
            Verdict::Skip,
            "cam.capture",
            "board 14, camera 5",
            "no PSRAM for the frame buffers"
        );
        return;
    };
    if psram.len() < BUFFERS * BUFFER_LEN {
        check!(
            Verdict::Skip,
            "cam.capture",
            "board 14, camera 5",
            "PSRAM too small"
        );
        return;
    }
    // FW-18: the module's MIPI PHY runs from LDO VO3, 0 V until set.
    if let Err(e) = enable_ldo(LdoChannel::Vo3, 2500) {
        check!(
            Verdict::Fail,
            "cam.capture",
            "board 14, camera 5",
            "LDO VO3 2.5 V: {e:?}"
        );
        return;
    }
    Timer::after_millis(1).await;
    let (b0, rest) = psram.split_at_mut(BUFFER_LEN);
    let (b1, rest) = rest.split_at_mut(BUFFER_LEN);
    let (b2, _) = rest.split_at_mut(BUFFER_LEN);
    let mut csi = match Csi::new(
        r.vdma.reborrow(),
        [b0, b1, b2],
        CsiConfig::new(640, 400, limits::LANE_MBPS),
    ) {
        Ok(c) => c,
        Err(e) => {
            check!(
                Verdict::Fail,
                "cam.capture",
                "board 14, camera 5",
                "Csi::new: {e:?}"
            );
            return;
        }
    };

    // Pass 1: triggered by XVS.
    let triggered = Mode::builder()
        .format(Format::Raw8)
        .size(640, 400)
        .readout(Readout::Binned)
        .triggered(ov9281::Rate::millihertz(1_000_000_000 / XVS_PERIOD_US))
        .build();
    let mode = match triggered {
        Ok(m) => m,
        Err(e) => {
            check!(
                Verdict::Fail,
                "cam.capture",
                "board 14, camera 5",
                "mode: {e:?}"
            );
            return;
        }
    };
    let lines = (EXPOSURE_NS / mode.line_ns()).max(1) as u16;
    if let Err(e) = configure(cam, &mode, lines).await {
        check!(
            Verdict::Fail,
            "cam.capture",
            "board 14, camera 5",
            "sensor set-up: {e:?}"
        );
        return;
    }
    if let Some((frames, short, elapsed, s)) =
        run_triggered(cam, &mut csi, &mode, &mut r.xvs_rmt, xvs).await
    {
        let expected = (elapsed.as_micros() / u64::from(XVS_PERIOD_US)) as u32;
        let errors = s.host_errors + s.dma_errors + s.bridge_errors;
        check!(
            Verdict::of(frames.abs_diff(expected) <= 2 && short == 0 && errors == 0),
            "cam.capture",
            "board 14, camera 5",
            "640x400 RAW8 triggered by XVS every {XVS_PERIOD_US} us: {frames} frames in {} ms ({expected} XVS edges), {short} short; CSI host errors {} (main {:#x}), bridge {} ({:#x}), DMA {} ({:#x}), dropped {}{}",
            elapsed.as_millis(),
            s.host_errors,
            s.host_error_main,
            s.bridge_errors,
            s.bridge_error_bits,
            s.dma_errors,
            s.dma_error_bits,
            s.frames_dropped,
            if frames == 0 {
                " (no frame at all: XVS not reaching the module's XVS pad, J3 pin 1?)"
            } else {
                ""
            }
        );
    }

    // Pass 2: 1280x800 free-running at 120 fps.
    let full = Mode::builder()
        .format(Format::Raw8)
        .size(1280, 800)
        .frame_rate(ov9281::Rate::hz(120.0), Tolerance::hz(1.0))
        .strobe(Strobe::Exposure)
        .build();
    let mode = match full {
        Ok(m) => m,
        Err(e) => {
            check!(
                Verdict::Fail,
                "cam.capture_full",
                "board 14, camera 5",
                "mode: {e:?}"
            );
            return;
        }
    };
    let lines = (EXPOSURE_NS / mode.line_ns()).max(1) as u16;
    let exposure_us = u64::from(lines) * u64::from(mode.line_ns()) / 1000;
    if let Err(e) = configure(cam, &mode, lines).await {
        check!(
            Verdict::Fail,
            "cam.capture_full",
            "board 14, camera 5",
            "sensor set-up: {e:?}"
        );
        return;
    }
    watch_strobe(r.strobe);
    let stats = run_free(cam, &mut csi, &mode).await;
    unwatch_strobe();
    let strobe = strobe_stats();
    let Some((frames, short, elapsed, s)) = stats else {
        return;
    };
    let expected =
        (elapsed.as_micros() * u64::from(mode.frame_rate().as_millihertz()) / 1_000_000_000) as u32;
    let errors = s.host_errors + s.dma_errors + s.bridge_errors;
    check!(
        Verdict::of(frames.abs_diff(expected) <= 2 && short == 0 && errors == 0),
        "cam.capture_full",
        "board 14, camera 5",
        "1280x800 RAW8 free-running at {} mHz: {frames} frames in {} ms ({expected} expected), {short} short; CSI host errors {} (main {:#x}), bridge {} ({:#x}), DMA {} ({:#x}), dropped {}",
        mode.frame_rate().as_millihertz(),
        elapsed.as_millis(),
        s.host_errors,
        s.host_error_main,
        s.bridge_errors,
        s.bridge_error_bits,
        s.dma_errors,
        s.dma_error_bits,
        s.frames_dropped
    );
    if strobe.pulses == 0 {
        check!(
            Verdict::Fail,
            "cam.strobe",
            "board 13, camera 4, LED 5",
            "no STROBE pulse on GPIO12 in {frames} frames with a {exposure_us} us exposure: STROBE not reaching the board (module's STROBE pad to J3 pin 3?)"
        );
    } else {
        let width_ok = strobe_matches(&strobe, exposure_us);
        check!(
            Verdict::of(strobe.pulses.abs_diff(frames) <= 2 && width_ok),
            "cam.strobe",
            "board 13, camera 4, LED 5",
            "{} STROBE pulses for {frames} frames; width {}..{} us for a {exposure_us} us exposure (at most {STROBE_TOLERANCE_US} us longer); period {}..{} us",
            strobe.pulses,
            Micros(strobe.width_min_ns),
            Micros(strobe.width_max_ns),
            strobe.period_min_us,
            strobe.period_max_us
        );
    }
}

/// Writes `mode` and the exposure; the sensor stays in standby.
pub async fn configure(
    cam: &mut Cam<'_>,
    mode: &Mode,
    exposure_lines: u16,
) -> Result<(), ov9281::DeviceError<esp_hal::i2c::master::Error>> {
    cam.configure(mode, &mut Delay).await?;
    cam.set_exposure(Exposure::lines(exposure_lines)).await
}

/// Counts the frames that complete within `run` after one has. Returns (frames, frames shorter
/// than the mode, elapsed).
async fn count_frames(
    csi: &mut Csi<'_>,
    run: Duration,
    frame_bytes: usize,
) -> (u32, u32, Duration) {
    let (mut frames, mut short) = (0u32, 0u32);
    // The first wait may return a frame that completed earlier, the second starts the count.
    let mut previous = None;
    for _ in 0..2 {
        if let Ok(Ok(f)) =
            with_timeout(Duration::from_millis(100), csi.wait_frame(previous.take())).await
        {
            previous = Some(f);
        }
    }
    let start = Instant::now();
    while start.elapsed() < run {
        match with_timeout(Duration::from_millis(100), csi.wait_frame(previous.take())).await {
            Ok(Ok(f)) => {
                frames += 1;
                if f.received_len() < frame_bytes {
                    short += 1;
                }
                previous = Some(f);
            }
            Ok(Err(e)) => {
                log::error!("cam: wait_frame: {e:?}");
                break;
            }
            Err(_) => {}
        }
    }
    (frames, short, start.elapsed())
}

/// Pass 1: the CSI receiver, the sensor armed for FSIN, then the XVS loop.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
async fn run_triggered(
    cam: &mut Cam<'_>,
    csi: &mut Csi<'_>,
    mode: &Mode,
    xvs_rmt: &mut ChannelCreator<'static, Blocking, 1>,
    xvs: &mut GPIO7<'static>,
) -> Option<(u32, u32, Duration, Stats)> {
    let config = CsiConfig::new(mode.width(), mode.height(), limits::LANE_MBPS);
    if let Err(e) = csi.set_config(config).and_then(|()| csi.start()) {
        check!(
            Verdict::Fail,
            "cam.capture",
            "board 14, camera 5",
            "CSI start: {e:?}"
        );
        return None;
    }
    if let Err(e) = cam.start().await {
        csi.stop();
        check!(
            Verdict::Fail,
            "cam.capture",
            "board 14, camera 5",
            "sensor start (trigger armed): {e:?}"
        );
        return None;
    }
    let xvs_config = TxChannelConfig::default()
        .with_clk_divider(XVS_DIVIDER)
        .with_idle_output_level(Level::Low)
        .with_idle_output(true)
        .with_carrier_modulation(false);
    // FW-15: XVS idles low; the RMT drives it only from here, after the SCCB ACK.
    let channel = match xvs_rmt.reborrow().configure_tx(&xvs_config) {
        Ok(c) => c.with_pin(xvs.reborrow()),
        Err(e) => {
            csi.stop();
            check!(
                Verdict::Fail,
                "cam.capture",
                "board 14, camera 5",
                "XVS RMT: {e:?}"
            );
            return None;
        }
    };
    let low_ticks = (XVS_PERIOD_US / XVS_TICK_US) as u16 - XVS_HIGH_TICKS;
    let codes = [
        PulseCode::new(Level::High, XVS_HIGH_TICKS, Level::Low, low_ticks),
        PulseCode::end_marker(),
    ];
    let tx = match channel.transmit_continuously(&codes, LoopMode::Infinite) {
        Ok(tx) => tx,
        Err((e, _)) => {
            csi.stop();
            check!(
                Verdict::Fail,
                "cam.capture",
                "board 14, camera 5",
                "XVS start: {e:?}"
            );
            return None;
        }
    };
    event!(
        "cam",
        "XVS running at {XVS_PERIOD_US} us; capturing {} ms",
        TRIGGERED_RUN.as_millis()
    );
    // The first triggered frame after a pause is not to be used (datasheet): let it pass.
    Timer::after(FIRST_FRAMES).await;
    csi.reset_stats();
    let (frames, short, elapsed) =
        count_frames(csi, TRIGGERED_RUN, mode.frame_bytes() as usize).await;
    let stats = csi.stats();
    if let Err((e, _)) = tx.stop() {
        log::error!("cam: XVS stop: {e:?}");
    }
    // Let the last triggered frame finish before the sensor is stopped.
    Timer::after_millis(u64::from(XVS_PERIOD_US) / 1000 * 2).await;
    Output::new(xvs.reborrow(), Level::Low, OutputConfig::default());
    csi.stop();
    Some((frames, short, elapsed, stats))
}

/// Pass 2: free-running.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
async fn run_free(
    cam: &mut Cam<'_>,
    csi: &mut Csi<'_>,
    mode: &Mode,
) -> Option<(u32, u32, Duration, Stats)> {
    let config = CsiConfig::new(mode.width(), mode.height(), limits::LANE_MBPS);
    if let Err(e) = csi.set_config(config).and_then(|()| csi.start()) {
        check!(
            Verdict::Fail,
            "cam.capture_full",
            "board 14, camera 5",
            "CSI start: {e:?}"
        );
        return None;
    }
    if let Err(e) = cam.start().await {
        csi.stop();
        check!(
            Verdict::Fail,
            "cam.capture_full",
            "board 14, camera 5",
            "sensor start: {e:?}"
        );
        return None;
    }
    Timer::after(FIRST_FRAMES).await;
    csi.reset_stats();
    critical_section::with(|cs| STROBE.borrow(cs).set(StrobeStats::NEW));
    let (frames, short, elapsed) = count_frames(csi, FREE_RUN, mode.frame_bytes() as usize).await;
    let stats = csi.stats();
    if let Err(e) = cam.stop().await {
        log::error!("cam: stop: {e:?}");
    }
    csi.stop();
    Some((frames, short, elapsed, stats))
}

/// The SCCB bus on the camera's lines (I²C controller B, FW-17), pads' own pull-ups off: R41
/// and R42 are the bus's pull-ups. `None` (and a FAIL) if the controller can't be set up.
fn sccb<'a>(
    i2c1: I2C1<'a>,
    sda: &'a mut GPIO8<'static>,
    scl: &'a mut GPIO9<'static>,
    cfg: I2cConfig,
) -> Option<I2c<'a, esp_hal::Async>> {
    match I2c::new(i2c1, cfg) {
        Ok(i2c) => {
            let i2c = i2c
                .with_sda(sda.reborrow())
                .with_scl(scl.reborrow())
                .into_async();
            board::no_pull(8);
            board::no_pull(9);
            Some(i2c)
        }
        Err(e) => {
            check!(
                Verdict::Fail,
                "cam.probe",
                "board 15, camera 2",
                "I2C set-up failed: {e:?}"
            );
            None
        }
    }
}
