//! The sensor and the strip receiver of the camera stream.
//!
//! A triggered mode takes one frame per `XVS` edge (`sync::trigger`, started and stopped here with the
//! sensor); else the sensor runs free and `XVS` stays low. Each frame arrives as strips in a ring in internal RAM
//! ([`RING_BYTES`]); core 1 (`espion-core1`'s stream job) detects on each strip and copies it into
//! a frame buffer in PSRAM. Each mode cuts the ring into the strips [`strip_plan`] chooses; a mode
//! without a plan is refused. The receiver and core 1's reader are made afresh at each start.

use cam_logic::frames::Setting;
use embassy_time::{Delay, Duration, Instant, Timer};
use esp_hal::i2c::master::Error as I2cError;
use esp_hal::peripherals::VDMA_CH0;
use esp32p4_csi::{
    BURST_BYTES, Config, Csi, CsiStrips, MAX_STRIPS, StripControl, StripError, StripLink,
};
use espion_core1::{Core1, FrameBuffers, StreamRun};
use ov9281::{DeviceError, Exposure, Gain, Mode, TestPattern, limits};
use static_cell::ConstStaticCell;

use crate::camera::Cam;
use crate::sync::trigger;

/// Bytes per frame buffer: the largest frame, 1280x800 RAW10 (a multiple of the 128-byte
/// cache line).
pub const BUFFER_LEN: usize = Csi::buffer_len(&Config::raw10(1280, 800, limits::LANE_MBPS));
/// Bytes of the strip ring in internal RAM: three 48-row strips of 1280-wide RAW8, the largest
/// mode the product runs. 1280-wide RAW10 needs 307 200 B, which internal RAM does not have beside
/// the management service and the log.
const RING_BYTES: usize = 3 * 48 * 1280;
/// The shortest strip [`strip_plan`] chooses, in sensor time: core 1's fixed work per strip
/// (about 20 µs) stays a small part of it.
const MIN_STRIP_NS: u64 = 200_000;
/// Fewest strips in the ring: a strip may be held for (count - 1) strip periods.
const MIN_STRIPS: usize = 3;
/// How long a stop waits for core 1 to drop what its stream job holds.
const CORE1_ABORT: Duration = Duration::from_millis(20);
/// How long a start waits for core 1 to take the previous strip reader.
const CORE1_MAILBOX: Duration = Duration::from_millis(10);
/// Wait for the first frame after stream-on, beyond two frame periods of the mode.
const FIRST_FRAME_MARGIN: Duration = Duration::from_millis(500);
/// How long the lanes may take to reach their stop state after the receiver starts.
const LANES_STOP_TIMEOUT: Duration = Duration::from_millis(10);
/// Shortest wait after stream off before the receiver is reset.
const STOP_MIN: Duration = Duration::from_millis(20);

pub type SensorError = DeviceError<I2cError>;

/// Exposure, gain and test pattern: what changes without a restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controls {
    /// Exposure in lines; clamped to the mode's range by [`Camera::start`].
    pub exposure_lines: u16,
    pub gain: Gain,
    pub pattern: TestPattern,
}

/// Why [`Camera::start`] failed. The receiver is stopped again in every case.
#[derive(Clone, Copy, Debug)]
pub enum StartError {
    /// A sensor write (mode registers, controls, stream on) failed.
    Sensor(SensorError),
    /// The strip receiver refused the configuration or the start.
    Receiver(StripError),
    /// Core 1 did not take the strip reader.
    Core1,
    /// The lanes were not all in their stop state before stream on.
    LanesNotStopped,
    /// No frame within two frame periods plus [`FIRST_FRAME_MARGIN`] of stream on.
    NoFirstFrame,
}

/// How a mode's frames are cut ([`strip_plan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StripPlan {
    /// Rows per strip (the last strip of a frame is shorter).
    pub lines: u16,
    /// Strips in the ring.
    pub count: u8,
    /// Bytes per strip.
    pub bytes: usize,
}

/// The strips for `mode`, or `None` if they do not fit. The strip's rows are a multiple of the
/// receiver's step (whole bridge bursts), below the frame's height, not a divisor of it (the
/// short last strip marks the frame's end), and last at least [`MIN_STRIP_NS`] of sensor time;
/// the shortest such strip is taken, and the ring holds as many as fit (at most `MAX_STRIPS`, at
/// least [`MIN_STRIPS`]).
pub const fn strip_plan(mode: &Mode) -> Option<StripPlan> {
    let cfg = csi_config(mode);
    let line = cfg.line_bytes();
    let height = mode.height();
    let step = CsiStrips::line_step(&cfg);
    let line_ns = mode.line_ns() as u64;
    let mut lines = step;
    while lines < height {
        let bytes = line * lines as usize;
        if bytes == 0 || RING_BYTES / bytes < MIN_STRIPS {
            return None;
        }
        if !height.is_multiple_of(lines)
            && bytes / BURST_BYTES <= 0x1FFF
            && lines as u64 * line_ns >= MIN_STRIP_NS
        {
            let fit = RING_BYTES / bytes;
            let count = if fit < MAX_STRIPS { fit } else { MAX_STRIPS };
            return Some(StripPlan {
                lines,
                count: count as u8,
                bytes,
            });
        }
        lines += step;
    }
    None
}

#[repr(C, align(64))]
struct Ring([u8; RING_BYTES]);

static RING: ConstStaticCell<Ring> = ConstStaticCell::new(Ring([0; RING_BYTES]));
static LINKS: ConstStaticCell<[StripLink; MAX_STRIPS]> =
    ConstStaticCell::new([StripLink::NEW; MAX_STRIPS]);

/// Receiver configuration for `mode`: its format's data type, its output size, the sensor's
/// lane rate.
pub const fn csi_config(mode: &Mode) -> Config {
    Config {
        data_type: mode.format().data_type(),
        ..Config::new(mode.width(), mode.height(), limits::LANE_MBPS)
    }
}

/// How long a frame of `mode` may take: two frame periods plus [`FIRST_FRAME_MARGIN`].
pub fn frame_timeout(mode: &Mode) -> Duration {
    FIRST_FRAME_MARGIN + Duration::from_micros(2 * u64::from(mode.frame_ns()) / 1000)
}

/// The hold a strip of `plan` is allowed on core 1 ([`StreamRun::budget_cycles`]), in cycles
/// at `mhz`: a strip is safe for (strips - 1) periods after the DMA wrote it (`esp32p4-csi`
/// README, "A reader that falls behind"); seven eighths of that for the detector, the rest for
/// the copy's end and the release.
pub fn hold_budget_cycles(mode: &Mode, plan: StripPlan, mhz: u32) -> u32 {
    let strip_ns = u64::from(plan.lines) * u64::from(mode.line_ns());
    (u64::from(plan.count - 1) * strip_ns * 7 / 8 * u64::from(mhz) / 1000).min(u64::from(u32::MAX))
        as u32
}

/// How the sensor exposes, and pulses STROBE, at `lines` in `mode`.
pub fn setting(mode: &Mode, lines: u16) -> Setting {
    Setting {
        exposure_ns: u32::from(lines) * mode.line_ns(),
        pulse_ns: u32::from(mode.strobe().lines(lines)) * mode.line_ns(),
    }
}

/// The sensor, the receiver and core 1.
pub struct Camera<'d> {
    sensor: Cam<'d>,
    /// The receiver's control half (its reader is core 1's).
    control: Option<StripControl<'static>>,
    core1: &'static mut Core1,
    /// The ring's and the list items' addresses (statics taken once; each receiver gets them
    /// anew once the one before is dropped).
    ring: usize,
    links: usize,
    frames: FrameBuffers,
    /// The number of the run started last (core 1's results carry it).
    run: u32,
    /// The mode running (between a successful [`Camera::start`] and [`Camera::stop`]).
    running: Option<Mode>,
}

/// A [`Camera`] without its sensor.
pub struct Parts {
    core1: &'static mut Core1,
    ring: usize,
    links: usize,
    frames: FrameBuffers,
    run: u32,
}

impl Parts {
    /// Core 1's copies fill `frames`. Once: the ring is taken here.
    pub fn new(core1: &'static mut Core1, frames: FrameBuffers) -> Self {
        Self {
            core1,
            ring: RING.take().0.as_mut_ptr() as usize,
            links: LINKS.take().as_mut_ptr() as usize,
            frames,
            run: 0,
        }
    }
}

impl<'d> Camera<'d> {
    /// `sensor` answers and is powered.
    pub fn new(sensor: Cam<'d>, parts: Parts) -> Self {
        let Parts {
            core1,
            ring,
            links,
            frames,
            run,
        } = parts;
        Self {
            sensor,
            control: None,
            core1,
            ring,
            links,
            frames,
            run,
            running: None,
        }
    }

    /// Gives the sensor up, once stopped.
    pub fn into_parts(self) -> Parts {
        Parts {
            core1: self.core1,
            ring: self.ring,
            links: self.links,
            frames: self.frames,
            run: self.run,
        }
    }

    /// Writes `mode` and `controls`, starts a new strip receiver cut for `plan`, checks the lanes
    /// are in their stop state, turns the sensor stream on and waits for the first frame end.
    /// Stops first if a mode runs. Returns the run's number.
    pub async fn start(
        &mut self,
        mode: &Mode,
        plan: StripPlan,
        controls: &Controls,
    ) -> Result<u32, StartError> {
        if self.running.is_some() {
            let _ = self.stop().await;
        }
        self.sensor
            .configure(mode, &mut Delay)
            .await
            .map_err(StartError::Sensor)?;
        self.set_controls(mode, controls)
            .await
            .map_err(StartError::Sensor)?;
        // The receiver before goes first (its drop detaches its reader).
        self.control = None;
        if !self.core1.wait_mailbox(CORE1_MAILBOX).await {
            return Err(StartError::Core1);
        }
        self.make_strips(mode, plan)?;
        if !self.lanes_stopped().await {
            self.stop_receiver().await;
            return Err(StartError::LanesNotStopped);
        }
        if let Err(e) = self.sensor.start().await {
            self.stop_receiver().await;
            return Err(StartError::Sensor(e));
        }
        self.running = Some(*mode);
        if mode.trigger().is_some() {
            trigger::run(true).await;
        }
        if self.first_frame(mode).await {
            Ok(self.run)
        } else {
            let _ = self.stop().await;
            Err(StartError::NoFirstFrame)
        }
    }

    /// A strip receiver on the ring cut for `plan`, its reader handed to core 1 with the stream
    /// job's parameters, started.
    #[allow(
        clippy::large_stack_frames,
        reason = "once per start, on the main stack: the receiver is built here by value and split"
    )]
    #[inline(never)]
    fn make_strips(&mut self, mode: &Mode, plan: StripPlan) -> Result<(), StartError> {
        let config = csi_config(mode);
        let count = usize::from(plan.count);
        let mut strips: [&'static mut [u8]; MAX_STRIPS] = Default::default();
        for (i, s) in strips[..count].iter_mut().enumerate() {
            // SAFETY: distinct parts of the ring, taken for good by `new`; the receiver that had
            // them is dropped.
            *s = unsafe {
                core::slice::from_raw_parts_mut((self.ring + i * plan.bytes) as *mut u8, plan.bytes)
            };
        }
        // SAFETY: as above, the list items.
        let links = unsafe { core::slice::from_raw_parts_mut(self.links as *mut StripLink, count) };
        // SAFETY: VDMA channel 0 is this receiver's since the boot test ended, and only one
        // receiver exists at a time.
        let vdma = unsafe { VDMA_CH0::steal() };
        let strips = CsiStrips::from_slices(vdma, &mut strips[..count], links, config, plan.lines)
            .map_err(StartError::Receiver)?;
        let mut control = self.core1.hand_over(strips).ok_or(StartError::Core1)?;
        self.run = self.run.wrapping_add(1);
        let mhz = esp_hal::clock::cpu_clock().as_mhz();
        let strip_ns = u64::from(plan.lines) * u64::from(mode.line_ns());
        self.core1.set_stream(&StreamRun {
            width: mode.width(),
            height: mode.height(),
            raw10: mode.format() == ov9281::Format::Raw10,
            line_bytes: config.line_bytes() as u32,
            strip_lines: plan.lines,
            frames: FrameBuffers {
                frame_bytes: config.frame_bytes(),
                ..self.frames
            },
            late_cycles: (strip_ns * u64::from(mhz) / 1000) as u32,
            budget_cycles: hold_budget_cycles(mode, plan, mhz),
            autoload: true,
            run: self.run,
        });
        control.start().map_err(StartError::Receiver)?;
        self.control = Some(control);
        Ok(())
    }

    /// Waits for a frame end of the mode just started (serviced every millisecond meanwhile).
    async fn first_frame(&mut self, mode: &Mode) -> bool {
        let end = Instant::now() + frame_timeout(mode);
        while let Some(control) = &mut self.control
            && Instant::now() < end
        {
            Timer::after_millis(1).await;
            control.service();
            if control.stats().frames_done > 0 {
                return true;
            }
        }
        false
    }

    /// Exposure (clamped to `mode`'s range), gain and test pattern, while streaming or not. While
    /// frames are triggered, they count from the next one on if [`trigger::may_write`] allows it.
    pub async fn set_controls(&mut self, mode: &Mode, c: &Controls) -> Result<(), SensorError> {
        let lines = c
            .exposure_lines
            .clamp(limits::EXPOSURE_MIN, mode.max_exposure_lines());
        self.sensor.set_exposure(Exposure::lines(lines)).await?;
        trigger::written(setting(mode, lines));
        self.sensor.set_gain(c.gain).await?;
        self.sensor.set_test_pattern(c.pattern).await
    }

    /// Polls the D-PHY until the clock and both data lanes are in their stop state (LP-11),
    /// at most [`LANES_STOP_TIMEOUT`].
    async fn lanes_stopped(&self) -> bool {
        let Some(control) = &self.control else {
            return false;
        };
        for _ in 0..LANES_STOP_TIMEOUT.as_millis() * 4 {
            let phy = control.phy_status();
            if phy.clock_stop && phy.data_stop[0] && phy.data_stop[1] {
                return true;
            }
            Timer::after_micros(250).await;
        }
        false
    }

    /// Stream off, then the receiver once the frame in flight is out (one frame period plus
    /// 2 ms, at least [`STOP_MIN`]). A failed stream-off write is returned after the receiver
    /// is stopped anyway.
    pub async fn stop(&mut self) -> Result<(), SensorError> {
        if self.running.is_some_and(|m| m.trigger().is_some()) {
            trigger::run(false).await;
        }
        let r = self.sensor.stop().await;
        let frame = self.running.map_or(0, |m| u64::from(m.frame_ns()) / 1000);
        Timer::after(STOP_MIN.max(Duration::from_micros(frame + 2000))).await;
        self.stop_receiver().await;
        self.running = None;
        r
    }

    /// The receiver off, and core 1's stream job: it drops the frame it is assembling and the one
    /// waiting for its measure, with their buffers, once its copy in flight ended (at most
    /// [`CORE1_ABORT`]; a core 1 that does not answer is left to the heartbeat watch).
    async fn stop_receiver(&mut self) {
        let Some(control) = &mut self.control else {
            return;
        };
        control.stop();
        self.core1.note_stop();
        let req = self.core1.abort_stream();
        let end = Instant::now() + CORE1_ABORT;
        while !self.core1.stream_idle(req) && Instant::now() < end {
            Timer::after_micros(100).await;
        }
    }

    /// The mode running, if any.
    pub const fn running(&self) -> Option<&Mode> {
        self.running.as_ref()
    }

    /// The receiver's control half: [`StripControl::service`] every millisecond, its counters.
    pub const fn control(&mut self) -> Option<&mut StripControl<'static>> {
        self.control.as_mut()
    }

    pub const fn core1(&mut self) -> &mut Core1 {
        self.core1
    }
}
