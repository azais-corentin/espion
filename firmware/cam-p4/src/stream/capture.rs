//! The capture task: owns the camera, the receiver and core 1's results.
//!
//! It waits for the first host, then starts core 1, powers the module and captures. Every
//! millisecond it services the strip receiver, counts its frame ends and errors, gives core 1 the
//! detection settings when they change, and takes core 1's results: each an assembled frame in a
//! buffer of the pool (or none: core 1 found no free buffer) with its detection, which goes to
//! [`detect::Work`]. A raw frame goes to the send task by the stream rules ([`Capture::deliver`]);
//! JPEG files come from the encode task. When frames stop, a capture error is counted and the
//! camera restarted. The task also runs the mode changes, and ends for good with [`Cmd::Off`].

use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer};
use esp_hal::peripherals::I2C1;
use esp32p4_csi::{LdoChannel, enable_ldo};
use espion_core1::{NO_BUFFER, StreamDetect, give_frame};
use espion_proto::cam::{self, CamError, Encoding, Exposure};
use ov9281::{Gain, Mode, limits};

use super::camera::{self, Camera, Controls, StartError};
use super::detect::{self, Meta};
use super::frames::{FrameBuf, Pool};
use crate::sync::trigger;

use super::{CMDS, CaptureResources, Cmd, DONE, HOST, JOB, Job, OFF, Payload, jpeg, shared};

/// How long to wait before the next start when one failed.
const RETRY: Duration = Duration::from_secs(1);
/// Starts that fail in a row before the module is turned off and on.
const STARTS_MAX: u8 = 5;
/// The service period.
const TICK: Duration = Duration::from_millis(1);
/// Ticks between two looks at core 1's stack.
const STACK_TICKS: u32 = 1000;

#[allow(
    clippy::large_stack_frames,
    reason = "a spawned task: its future lives in the task's static storage; the lint adds up its \
    locals"
)]
#[embassy_executor::task]
pub(super) async fn task(mut res: CaptureResources) {
    if let Either::First(()) = select(HOST.wait(), off()).await {
        log::info!("stream: a host asks, camera and core 1 on");
        run(&mut res).await;
    }
    res.pins.power_off();
    shared(|s| {
        s.abort();
        s.live = None;
        s.detect.available = false;
    });
    OFF.signal(());
    log::info!("stream: camera off until the restart");
    refuse(CamError::Receiver).await;
}

/// Waits for [`Cmd::Off`], refusing everything else.
async fn off() {
    refuse(CamError::Receiver).await;
}

/// Without a camera: refuses the mode changes with `why` until [`Cmd::Off`].
async fn refuse(why: CamError) {
    loop {
        match CMDS.receive().await {
            Cmd::Apply { .. } | Cmd::Controls(_) => DONE.signal(Err(why)),
            Cmd::Exposure(_) => {}
            Cmd::Off => return,
        }
    }
}

/// Core 1, the sensor, then the capture, until [`Cmd::Off`].
#[allow(
    clippy::large_stack_frames,
    reason = "awaited inside the capture task's future, in static storage; the lint adds up its locals"
)]
async fn run(res: &mut CaptureResources) {
    let Some(core1) = res.core1.take().and_then(detect::Core1Resources::start) else {
        shared(|s| s.detect.fault = true);
        return refuse(CamError::Receiver).await;
    };
    res.spawner.spawn(detect::task().unwrap());
    let Some(work) = res.work.take() else { return };
    let mut kept = Kept {
        parts: camera::Parts::new(core1, res.pool.buffers()),
        mode: res.mode,
        controls: res.controls,
        work,
    };
    let mut silent = false;
    // Once per power cycle of the module (FW-20), until [`Cmd::Off`].
    loop {
        // SAFETY: the boot's camera test is over and gave I2C1 up; nothing else uses it, and the
        // sensor of the turn before is dropped.
        let i2c = unsafe { I2C1::steal() };
        if let Some(sensor) = crate::camera::power_on(i2c, &mut res.pins).await {
            silent = false;
            // FW-18: the module's MIPI PHY runs from LDO VO3.
            if let Err(e) = enable_ldo(LdoChannel::Vo3, 2500) {
                log::error!("stream: LDO VO3 2.5 V: {e:?}, no frames");
                return refuse(CamError::Receiver).await;
            }
            Timer::after_millis(1).await;
            let mut c = Capture {
                cam: Camera::new(sensor, kept.parts),
                mode: kept.mode,
                controls: kept.controls,
                frames_seen: 0,
                errors_seen: 0,
                pool: res.pool,
                work: kept.work,
                run: None,
                pushed: None,
                ticks: 0,
                mhz: esp_hal::clock::cpu_clock().as_mhz(),
            };
            if c.run().await == End::Off {
                return;
            }
            log::warn!("stream: the camera does not start, turning it off and on");
            kept = Kept {
                parts: c.cam.into_parts(),
                mode: c.mode,
                controls: c.controls,
                work: c.work,
            };
        } else if !silent {
            silent = true;
            log::error!("stream: no OV9281 on SCCB, no frames; trying again every second");
        }
        res.pins.power_off();
        if let Either::First(()) = select(refuse(CamError::SensorBus), Timer::after(RETRY)).await {
            return;
        }
    }
}

/// What outlives a power cycle of the camera.
struct Kept {
    parts: camera::Parts,
    mode: Mode,
    controls: Controls,
    work: detect::Work,
}

/// Why [`Capture::run`] ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// [`Cmd::Off`].
    Off,
    /// The camera did not start [`STARTS_MAX`] times in a row.
    Failed,
}

/// The run going on.
struct Run {
    /// Its number (core 1's results carry it).
    id: u32,
    /// Frames captured before it: a frame's number is this plus the frame ends between the
    /// start and the frame ([`espion_core1::FrameResult::frame`]).
    base: u32,
    /// Frame (ends since the start) of the last result.
    last_frame: Option<u32>,
    /// The last tick that counted a frame end.
    progress: Instant,
    /// Bytes per frame.
    frame_bytes: usize,
    /// Rows of a full strip, and the hold a strip is allowed on core 1 (µs).
    strip_lines: u16,
    hold_budget_us: u16,
}

struct Capture<'d> {
    cam: Camera<'d>,
    /// The mode and controls wanted (running unless a start failed).
    mode: Mode,
    controls: Controls,
    /// The receiver's frame ends and errors when last looked at.
    frames_seen: u32,
    errors_seen: u32,
    pool: Pool,
    work: detect::Work,
    run: Option<Run>,
    /// The detection settings core 1 has.
    pushed: Option<StreamDetect>,
    ticks: u32,
    mhz: u32,
}

/// The wire error of a failed start.
const fn cam_error(e: &StartError) -> CamError {
    match e {
        StartError::Sensor(_) => CamError::SensorBus,
        StartError::Receiver(_)
        | StartError::Core1
        | StartError::LanesNotStopped
        | StartError::NoFirstFrame => CamError::Receiver,
    }
}

/// A raw frame to hand on.
struct Delivery {
    number: u32,
    generation: u32,
    timestamp_us: u64,
}

impl Capture<'_> {
    /// Captures until [`Cmd::Off`], or until the camera no longer starts; then stops the camera
    /// and core 1's job.
    #[allow(
        clippy::large_stack_frames,
        reason = "the capture task's loop: its future lives in the task's static storage, and its \
        poll frame (a camera start's) is on the main stack"
    )]
    async fn run(&mut self) -> End {
        let mut failed = 0;
        loop {
            // Without core 1 there are no frames (it copies the strips), only answers.
            if shared(|s| s.detect.fault) {
                self.stop().await;
                refuse(CamError::Receiver).await;
                return End::Off;
            }
            let wait = if self.cam.running().is_some() {
                failed = 0;
                TICK
            } else {
                let triggers = trigger::triggered();
                match self.start().await {
                    Ok(()) => TICK,
                    // Nothing triggered the camera, which is no fault of its.
                    Err(StartError::NoFirstFrame)
                        if self.mode.trigger().is_some() && trigger::triggered() == triggers =>
                    {
                        RETRY
                    }
                    Err(_) => {
                        failed += 1;
                        if failed >= STARTS_MAX {
                            self.stop().await;
                            return End::Failed;
                        }
                        RETRY
                    }
                }
            };
            match select(CMDS.receive(), Timer::after(wait)).await {
                Either::First(Cmd::Off) => {
                    self.stop().await;
                    return End::Off;
                }
                Either::First(cmd) => self.command(cmd).await,
                Either::Second(()) => {
                    if self.run.is_some() && !self.tick() {
                        log::warn!(
                            "stream: no frame within {} ms, restarting the camera",
                            camera::frame_timeout(&self.mode).as_millis()
                        );
                        shared(|s| {
                            let c = &mut s.counters;
                            c.capture_errors = c.capture_errors.wrapping_add(1);
                        });
                        self.stop().await;
                    }
                }
            }
        }
    }

    /// The run ends: the frame in flight is abandoned, the camera stops, core 1 drops what it
    /// holds, and its results of the frames before are given back.
    async fn stop(&mut self) {
        shared(|s| {
            s.abort();
            s.detect_serial = s.detect_serial.wrapping_add(1) & !(1 << 31);
            s.live = None;
        });
        if self.cam.running().is_some() {
            self.count();
            let _ = self.cam.stop().await;
        }
        self.run = None;
        while let Some(buffer) = self.cam.core1().pop_with(|r| r.buffer) {
            if buffer != NO_BUFFER {
                give_frame(buffer);
            }
        }
    }

    /// Starts the wanted mode. The frames and errors of the start count as captured and as
    /// errors, not as skipped.
    #[allow(
        clippy::large_stack_frames,
        reason = "between runs, on the main stack: the camera start's future"
    )]
    async fn start(&mut self) -> Result<(), StartError> {
        self.stop().await;
        let Some(plan) = camera::strip_plan(&self.mode) else {
            // `check` lets no such mode through.
            return Err(StartError::Core1);
        };
        let base = shared(|s| s.counters.frames_captured);
        (self.frames_seen, self.errors_seen) = (0, 0);
        let id = match self.cam.start(&self.mode, plan, &self.controls).await {
            Ok(id) => id,
            Err(e) => {
                match &e {
                    StartError::Sensor(e) => log::warn!("stream: camera start failed: {e:?}"),
                    StartError::Receiver(e) => log::warn!("stream: camera start failed: {e:?}"),
                    e => log::warn!("stream: camera start failed: {e:?}"),
                }
                shared(|s| s.detect.available = false);
                return Err(e);
            }
        };
        self.count();
        let format = if self.mode.format() == ov9281::Format::Raw10 {
            cam::Format::Raw10
        } else {
            cam::Format::Raw8
        };
        let (width, height) = (self.mode.width(), self.mode.height());
        shared(|s| {
            // Settings and threshold follow the format of the mode now running.
            if s.detect_format != format {
                let d = &mut s.detect;
                d.settings = d.settings.for_format(s.detect_format, format);
                d.threshold = d.settings.threshold;
                s.detect_format = format;
            }
            s.ae_cap = cam::auto_exposure_cap(self.mode.line_ns(), self.mode.max_exposure_lines());
            s.led_min = cam::led_exposure_min(self.mode.line_ns());
            s.detect.available = true;
            s.live = Some(jpeg::LiveRun {
                id,
                base,
                width,
                height,
                period_us: self.mode.frame_ns() / 1000,
            });
        });
        detect::set_plan(&self.mode, plan);
        let budget = camera::hold_budget_cycles(&self.mode, plan, self.mhz) / self.mhz;
        self.run = Some(Run {
            id,
            base,
            last_frame: None,
            progress: Instant::now(),
            frame_bytes: camera::csi_config(&self.mode).frame_bytes(),
            strip_lines: plan.lines,
            hold_budget_us: u16::try_from(budget).unwrap_or(u16::MAX),
        });
        self.pushed = None;
        self.push_detect();
        self.publish_exposure();
        log::info!(
            "stream: {width}x{height} {:?} on strips of {} rows x {} ({} B each)",
            self.mode.format(),
            plan.lines,
            plan.count,
            plan.bytes
        );
        Ok(())
    }

    /// The frames and error events the receiver counted since the last look, into the stream's
    /// counters; the frames. Frames lost to lapped strips (core 1 too late) and blocks of the
    /// wrong length are errors.
    fn count(&mut self) -> u32 {
        let Some(control) = self.cam.control() else {
            return 0;
        };
        let st = control.stats();
        let all = st
            .dma_errors
            .wrapping_add(st.dma_stalls)
            .wrapping_add(st.host_errors)
            .wrapping_add(st.bridge_errors)
            .wrapping_add(st.length_errors)
            .wrapping_add(control.strips_lapped());
        let frames = st.frames_done.wrapping_sub(self.frames_seen);
        let errors = all.wrapping_sub(self.errors_seen);
        (self.frames_seen, self.errors_seen) = (st.frames_done, all);
        shared(|s| {
            let c = &mut s.counters;
            c.frames_captured = c.frames_captured.wrapping_add(frames);
            c.capture_errors = c.capture_errors.wrapping_add(errors);
        });
        frames
    }

    /// Gives core 1 the detection settings if they changed.
    fn push_detect(&mut self) {
        let d = detect::core1_settings();
        if self.pushed != Some(d) {
            self.cam.core1().set_detect(&d);
            self.pushed = Some(d);
        }
    }

    /// The exposure (clamped to the mode's range, as the sensor got it) and gain in use, for
    /// the state and the automatic exposure.
    fn publish_exposure(&self) {
        let e = Exposure {
            lines: self
                .controls
                .exposure_lines
                .clamp(limits::EXPOSURE_MIN, self.mode.max_exposure_lines()),
            gain_sixteenths: self.controls.gain.as_sixteenths(),
        };
        shared(|s| s.exposure = e);
    }

    async fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Apply {
                mode,
                controls,
                layout_changed,
            } => {
                let old = (self.mode, self.controls);
                (self.mode, self.controls) = (mode, controls);
                let r = self.start().await;
                match r {
                    Ok(()) if layout_changed => shared(|s| {
                        s.generation = s.generation.wrapping_add(1);
                    }),
                    Ok(()) => {}
                    // Back to the mode that ran: the loop starts it.
                    Err(_) => (self.mode, self.controls) = old,
                }
                DONE.signal(r.map_err(|e| cam_error(&e)));
            }
            Cmd::Controls(c) => {
                let r = self.cam.set_controls(&self.mode, &c).await;
                if r.is_ok() {
                    self.controls = c;
                } else {
                    let _ = self.cam.set_controls(&self.mode, &self.controls).await;
                }
                self.publish_exposure();
                DONE.signal(r.map_err(|_| CamError::SensorBus));
            }
            Cmd::Exposure(e) if shared(|s| s.auto_exposure) => {
                let c = Controls {
                    exposure_lines: e.lines,
                    gain: Gain::from_sixteenths(e.gain_sixteenths),
                    ..self.controls
                };
                if self.cam.running().is_none() {
                    return;
                }
                if self.cam.set_controls(&self.mode, &c).await.is_ok() {
                    self.controls = c;
                    self.publish_exposure();
                } else {
                    // It may have taken a part.
                    let _ = self.cam.set_controls(&self.mode, &self.controls).await;
                }
            }
            // A step queued before the automatic exposure was turned off (or a request
            // began): dropped. `Off` is the loop's.
            Cmd::Exposure(_) | Cmd::Off => {}
        }
    }

    /// One millisecond of the run. `false` once frames stopped.
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        if let Some(c) = self.cam.control() {
            c.service();
        }
        let frames = self.count();
        self.push_detect();
        let timeout = camera::frame_timeout(&self.mode);
        if let Some(run) = &mut self.run {
            if frames > 0 {
                run.progress = now;
            } else if now - run.progress > timeout {
                return false;
            }
        }
        while let Some(taken) = self.take_result(now) {
            if let Some((f, d)) = taken {
                self.deliver(f, &d, now);
            }
        }
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(STACK_TICKS) {
            let core1 = self.cam.core1();
            detect::set_core1(core1.dropped(), core1.stack_unused());
        }
        true
    }

    /// Core 1's oldest result: `None` if there is none; else its frame to hand on, if it has
    /// one (its detection went to [`detect::Work`]).
    fn take_result(&mut self, now: Instant) -> Option<Option<(FrameBuf, Delivery)>> {
        let (work, pool, mhz) = (&mut self.work, self.pool, self.mhz);
        let (width, height) = (self.mode.width(), self.mode.height());
        let exposure_ns = self.mode.trigger().map(|_| {
            u32::from(
                self.controls
                    .exposure_lines
                    .min(self.mode.max_exposure_lines()),
            ) * self.mode.line_ns()
        });
        let run = self.run.as_mut()?;
        self.cam.core1().pop_with(|r| {
            if r.run != run.id {
                // A result of a run before (its frame no longer counted).
                if r.buffer != NO_BUFFER {
                    give_frame(r.buffer);
                }
                return None;
            }
            work.strips(r);
            let lost = run
                .last_frame
                .map_or(0, |l| r.frame.wrapping_sub(l).saturating_sub(1));
            run.last_frame = Some(r.frame);
            let copied = r.buffer != NO_BUFFER;
            let age_us = u64::from(espion_core1::age(r.queued_at) / mhz);
            let place = exposure_ns.and_then(|e| {
                crate::sync::trigger::frame(
                    Instant::from_micros(now.as_micros().saturating_sub(age_us)),
                    e,
                )
            });
            let d = Delivery {
                number: run.base.wrapping_add(r.frame),
                generation: shared(|s| s.generation),
                timestamp_us: now.as_micros().saturating_sub(age_us),
            };
            work.result(
                r,
                &Meta {
                    number: d.number,
                    generation: d.generation,
                    timestamp_us: d.timestamp_us,
                    sync: place.map(|p| p.0),
                    dark: place.is_some_and(|p| p.1),
                    lost,
                    width,
                    height,
                    strip_lines: run.strip_lines,
                    hold_budget_us: run.hold_budget_us,
                },
                now,
            );
            // Frames that never reached the image path, and with JPEG the ones the encoder did
            // not get.
            skipped(now, lost + u32::from(!copied), copied && !r.jpeg);
            copied.then(|| (pool.frame(r.buffer, run.frame_bytes), d))
        })
    }

    /// Hands the raw frame `f` to the send task, or drops it: no host, held back by `max_fps`, or
    /// a frame in flight (skipped). With JPEG the frame's file comes from the encode task.
    fn deliver(&mut self, f: FrameBuf, d: &Delivery, now: Instant) {
        let period_us = u64::from(self.mode.frame_ns()) / 1000;
        let job = shared(|s| {
            if !s.active(now) || s.stream.encoding == Encoding::Jpeg {
                return None;
            }
            if s.sending {
                s.counters.frames_skipped = s.counters.frames_skipped.wrapping_add(1);
                return None;
            }
            if !s.admit(now, period_us) {
                return None;
            }
            s.sending = true;
            Some((s.epoch, s.stream.encoding))
        });
        let (width, height) = (self.mode.width(), self.mode.height());
        let Some((epoch, encoding)) = job else {
            return;
        };
        let Some(len) = encoding.frame_bytes(width, height) else {
            return;
        };
        JOB.signal(Job {
            data: Payload::Raw(f),
            high_bits: self.mode.format() == ov9281::Format::Raw10 && encoding == Encoding::Raw8,
            number: d.number,
            generation: d.generation,
            epoch,
            encoding,
            len: len as u32,
            width,
            height,
            timestamp_us: d.timestamp_us,
            encode: None,
        });
    }
}

/// `lost` frames did not reach the image path, and `missed`: the JPEG encoder did not get one
/// that did. Counted while frames go out, as the encoder's (JPEG) or the link's (raw).
fn skipped(now: Instant, lost: u32, missed: bool) {
    shared(|s| {
        if !s.active(now) {
            return;
        }
        if s.stream.encoding == Encoding::Jpeg {
            let n = lost + u32::from(missed);
            s.encoder.frames_skipped = s.encoder.frames_skipped.wrapping_add(n);
        } else {
            s.counters.frames_skipped = s.counters.frames_skipped.wrapping_add(lost);
        }
    });
}
