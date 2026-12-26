//! The board's detector: its own thread taking one captured frame at a time (a frame captured
//! while it is busy is not detected), the model of core 1's time that cuts the frames the
//! board would not keep up with, and the automatic threshold that follows each frame.

use std::{
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use espion_proto::cam::{Blob, CameraSettings, DetectState, Encoding, Format, TestPattern};
use espion_vision::{
    Split, Stats,
    auto::{self, Background},
};

use super::{Capture, Sensor, engine::Event, render, us_between};
use crate::detect::{DETECT_BLOBS, FrameDetector};

/// A captured frame for the detector.
pub(super) struct Job {
    pub capture: Capture,
    pub generation: u32,
    pub camera: CameraSettings,
    pub timestamp_us: u64,
    /// The frame period, µs: the hold the detector has before the next frame is skipped.
    pub period_us: u32,
    /// Threshold to detect with, in the sensor format's units.
    pub threshold: u16,
    /// How the blobs are split by their peaks, as on the board: above the last frame's
    /// background, into blobs the area filter keeps.
    pub split: Split,
    /// The area filter's bounds, both inclusive.
    pub areas: (u16, u16),
    /// The threshold was chosen automatically.
    pub auto: bool,
    /// The detection epoch the job was made in (the engine's `detect_epoch`).
    pub epoch: u32,
}

/// A frame through the detector: the blobs the area filter keeps, each measured
/// on the frame (`espion_vision::refine`), or the sensor's; none when it was cut.
pub(super) struct Detected {
    pub job: Job,
    pub blobs: Vec<Blob>,
    /// Blobs the area filter dropped.
    pub filtered: usize,
    /// Items the detector lost (`Stats::overflow`: runs, components and blobs beyond its
    /// capacity); with the kept blobs beyond `FRAME_BLOBS_MAX` they make `blobs_dropped`.
    pub lost: u32,
    /// The board would not have kept up with the frame's detection ([`board_detect_ns`]): cut,
    /// as on the board, its blobs not known.
    pub cut: bool,
    /// The frame's background sample (a cut frame's too, as on the board).
    pub background: Option<Background>,
    pub detect_us: u32,
    /// The detector's start and end on the frame, and the end of the measure.
    pub started: Instant,
    pub found: Instant,
    pub measured: Instant,
}

/// The frame handed to the detector, whether it is busy (a frame handed and not yet done),
/// and the blob buffers.
#[derive(Default)]
pub(super) struct Slot {
    state: Mutex<SlotState>,
    pub wake: Condvar,
}

#[derive(Default)]
pub(super) struct SlotState {
    pub job: Option<Job>,
    pub busy: bool,
    pub pool: Vec<Vec<Blob>>,
}

impl Slot {
    pub fn lock(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Core 1's detector time on the board per pixel of a frame with few runs, RAW8 and RAW10, ns
/// (1280x800 at 120 Hz: 1.43 and 2.0 ms a frame, `poc-p4-stream` README, "Measured: detection
/// on strips").
const BOARD_PIXEL_NS: [f64; 2] = [1.4, 1.95];
/// Core 1's detector time on the board per run, ns (`poc-p4-stream` README, "Measured: the
/// automatic threshold and cut frames": a noisy background near the threshold, 3.5 to 4.1 µs a
/// run on top of the frame's time with few runs).
const BOARD_RUN_NS: f64 = 3700.0;

/// Core 1's time to detect a frame of `pixels` in `format` with detector `stats` on the board,
/// ns: a model of its cost, per pixel and per run. The board cuts a frame whose detection falls
/// behind the readout by more than its strips may be held; the engine cuts one whose modelled
/// time is longer than the frame period (the same for a load spread over the frame, as a noisy
/// background near the threshold is).
pub fn board_detect_ns(format: Format, pixels: usize, stats: &Stats) -> f64 {
    let px = BOARD_PIXEL_NS[usize::from(format == Format::Raw10)];
    pixels as f64 * px + f64::from(stats.runs) * BOARD_RUN_NS
}

/// The detector thread: takes the frame handed to it; either the sensor gives its blobs, or it
/// renders the frame in the sensor's format, finds its blobs, measures each on the frame and
/// samples its background ([`FrameDetector`]); hands them to the engine; then it is free for
/// the next captured frame.
pub(super) fn run(slot: &Slot, tx: &mpsc::Sender<Event>, stop: &AtomicBool, sensor: &dyn Sensor) {
    let mut detector = FrameDetector::default();
    let mut raw = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        let (job, mut blobs) = {
            let mut s = slot.lock();
            let Some(job) = s.job.take() else {
                let _ = slot
                    .wake
                    .wait_timeout(s, Duration::from_millis(50))
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            };
            (job, s.pool.pop().unwrap_or_default())
        };
        let c = &job.camera;
        blobs.clear();
        let asked = Instant::now();
        let analytic =
            c.test_pattern == TestPattern::Off && sensor.blobs(c, &job.capture, &mut blobs);
        let (started, filtered, lost, cut, background, found) = if analytic {
            // What the detector could hold of them.
            let lost = blobs.len().saturating_sub(DETECT_BLOBS);
            blobs.truncate(DETECT_BLOBS);
            let n = blobs.len();
            blobs.retain(|b| (job.areas.0..=job.areas.1).contains(&b.area));
            let filtered = n - blobs.len();
            (asked, filtered, lost as u32, false, None, Instant::now())
        } else {
            blobs.clear();
            let encoding = match c.format {
                Format::Raw8 => Encoding::Raw8,
                Format::Raw10 => Encoding::Raw10,
            };
            render(sensor, c, encoding, &job.capture, &mut raw);
            let started = Instant::now();
            let f = detector.find(&raw, c, job.threshold, job.split);
            let found = Instant::now();
            let pixels = usize::from(c.width) * usize::from(c.height);
            let cut = board_detect_ns(c.format, pixels, &f.stats) > f64::from(job.period_us) * 1e3;
            // A cut frame's blobs are not known.
            let filtered = if cut {
                0
            } else {
                detector.measure(&raw, c, job.areas, &mut blobs)
            };
            let lost = f.stats.overflow;
            (started, filtered, lost, cut, f.background, found)
        };
        let measured = Instant::now();
        let event = Event::Detected(Detected {
            job,
            blobs,
            filtered,
            lost,
            cut,
            background,
            detect_us: us_between(started, measured),
            started,
            found,
            measured,
        });
        if tx.send(event).is_err() {
            return;
        }
        slot.lock().busy = false;
    }
}

/// After a frame detected with the settings of `d` in `format`, as on the board: the next
/// frame's threshold and the background in `d`. Automatic: `espion_vision::auto` from the
/// frame's background; a frame without a background keeps the threshold in use. Manual: the
/// set one.
pub(super) fn follow(d: &mut DetectState, format: Format, background: Option<Background>) {
    if let Some(bg) = background {
        (d.background_median, d.background_sigma) = (bg.median, bg.sigma);
    }
    if !d.settings.auto_threshold {
        d.threshold = d.settings.threshold;
    } else if let Some(bg) = background {
        d.threshold = match format {
            Format::Raw8 => u16::from(auto::threshold_raw8(bg)),
            Format::Raw10 => auto::threshold_raw10(bg),
        };
    }
}
