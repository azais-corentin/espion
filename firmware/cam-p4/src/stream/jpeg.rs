//! The JPEG stage of the stream ([`Encoding::Jpeg`]): the encode task, its output buffers and
//! the automatic quality (from `poc-p4-stream`, `src/stream/jpeg.rs`).
//!
//! The hardware encoder works while the frame comes in: the task arms an encode into a free output
//! buffer, core 1 binds it to the next frame and feeds it the rows it has copied
//! (`espion_core1`'s stream job), and the file is ready about when the frame is. It goes to the
//! send task as the next [`Job`] (`JOB`, a one-frame slot); a file still waiting there is
//! replaced and counted as skipped because the link was busy: the send task always gets the
//! newest file, and the link never waits for an encode.
//!
//! [`OUT_BUFFERS`] output buffers (one being sent, one waiting, one being encoded into) of
//! [`JPEG_FRAME_MAX`] bytes in PSRAM. Encoder errors are counted ([`EncoderState::errors`]); the
//! driver resets the hardware before the next frame.
//!
//! The automatic quality ([`espion_proto::cam::auto_quality`]) runs here at the end of every
//! [`AUTO_QUALITY_PERIOD_MS`]. The time the send task holds a frame back for the host's bandwidth
//! limit counts as busy, so the quality settles where the files fit that limit.
//!
//! [`EncoderState::errors`]: espion_proto::cam::EncoderState::errors

use core::cell::Cell;
use core::ops::Deref;
use core::sync::atomic::Ordering;

use critical_section::Mutex;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp32p4_jpeg::live::Input as Side;
use esp32p4_jpeg::{Armed, Config, Encoder, Error};
use espion_core1::LiveFrame;
use espion_proto::cam::{AUTO_QUALITY_PERIOD_MS, EncodeSpan, Encoding, JPEG_FRAME_MAX};

use super::{JOB, Job, Payload, SEND_BUSY_US, shared};

/// Output buffers: one being sent, one waiting for the send task, one being encoded into.
pub const OUT_BUFFERS: usize = 3;
/// Bytes per output buffer: the largest JPEG frame the protocol allows, which holds the
/// driver's worst case for 1280x800 (a multiple of the 128-byte PSRAM cache line).
pub const OUT_LEN: usize = JPEG_FRAME_MAX as usize;
const _: () = assert!(OUT_LEN.is_multiple_of(128));
/// Longest an encode may take from core 1's bind: a 2 Hz mode's frame does not come in faster.
const ENCODE_TIMEOUT: Duration = Duration::from_millis(100);
/// How often an armed encode is looked at while it waits: the stream moving on, the feeder
/// giving up (core 1 cannot wake this task), a bound encode's timeout.
const LIVE_LOOK: Duration = Duration::from_millis(2);
/// How often the task looks for an encode to arm (no output buffer free, no host, another
/// encoding).
const ARM_LOOK: Duration = Duration::from_millis(1);

// ── Output buffers ──────────────────────────────────────────────────────────────────────────

/// Free output buffers, one bit each, and the start of the first.
static POOL: Mutex<Cell<(u8, usize)>> = Mutex::new(Cell::new((0, 0)));

/// An output buffer taken from the pool; dropping it gives the buffer back.
struct Slot(u8);

impl Drop for Slot {
    fn drop(&mut self) {
        critical_section::with(|cs| {
            let p = POOL.borrow(cs);
            let (free, base) = p.get();
            p.set((free | 1 << self.0, base));
        });
    }
}

/// A JPEG file in an output buffer, held by the send task; dropping it frees the buffer.
pub(super) struct Out {
    data: &'static [u8],
    _slot: Slot,
}

impl Deref for Out {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data
    }
}

/// An output buffer being encoded into (not yet a file).
struct Blank {
    mem: &'static mut [u8],
    slot: Slot,
}

impl Blank {
    /// The file of `len` bytes at its start.
    fn into_file(self, len: usize) -> Out {
        let mem: &'static [u8] = self.mem;
        Out {
            data: &mem[..len],
            _slot: self.slot,
        }
    }
}

/// Whether an output buffer is free.
fn free_blanks() -> bool {
    critical_section::with(|cs| POOL.borrow(cs).get().0 != 0)
}

/// A free output buffer, if any.
fn take_blank() -> Option<Blank> {
    let (slot, base) = critical_section::with(|cs| {
        let p = POOL.borrow(cs);
        let (free, base) = p.get();
        if free == 0 {
            return None;
        }
        let slot = free.trailing_zeros() as u8;
        p.set((free & !(1 << slot), base));
        Some((slot, base))
    })?;
    // SAFETY: the pool hands each buffer out once until its `Blank` or `Out` is dropped; the
    // buffers lie in the PSRAM range `task` was given for good.
    let mem = unsafe {
        core::slice::from_raw_parts_mut((base + slot as usize * OUT_LEN) as *mut u8, OUT_LEN)
    };
    Some(Blank {
        mem,
        slot: Slot(slot),
    })
}

// ── The task ────────────────────────────────────────────────────────────────────────────────

/// A run of the camera, for the encodes ([`super::Shared::live`], set by the capture task).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LiveRun {
    /// Core 1's run number ([`espion_core1::StreamRun::run`]).
    pub id: u32,
    /// Frames captured before it: a frame's number is this plus core 1's frame number.
    pub base: u32,
    pub width: u16,
    pub height: u16,
    /// The mode's frame period, µs.
    pub period_us: u32,
}

/// Creates the encoder (on this core, which takes its interrupts) and encodes for good.
/// `out_mem`: [`OUT_BUFFERS`] x [`OUT_LEN`] bytes of PSRAM, 128-byte aligned.
#[embassy_executor::task]
pub(super) async fn task(out_mem: &'static mut [u8]) {
    let base = out_mem.as_mut_ptr() as usize;
    critical_section::with(|cs| POOL.borrow(cs).set(((1 << OUT_BUFFERS) - 1, base)));
    let mut enc = match Encoder::new(Config::new(1280, 800, 90)) {
        Ok(e) => e,
        Err(e) => {
            log::error!("stream: no JPEG encoder ({e:?}), JPEG frames are not sent");
            return;
        }
    };
    let mut auto = Auto::new();
    loop {
        if let Some(want) = wanted() {
            auto.step();
            encode(&mut enc, want).await;
        } else {
            Timer::after(ARM_LOOK).await;
        }
    }
}

/// What an encode is armed for.
#[derive(Clone, Copy)]
struct Want {
    run: LiveRun,
    epoch: u32,
    quality: u8,
}

/// An encode to arm now: while JPEG frames go out, with an output buffer free.
fn wanted() -> Option<Want> {
    let now = Instant::now();
    let want = shared(|s| {
        let run = s.live?;
        (s.active(now) && s.stream.encoding == Encoding::Jpeg).then_some(Want {
            run,
            epoch: s.epoch,
            quality: s.encoder.quality,
        })
    })?;
    free_blanks().then_some(want)
}

/// Whether the armed encode `want` still is: the same run and epoch, JPEG frames going out.
fn still_wanted(want: &Want, now: Instant) -> bool {
    shared(|s| {
        s.epoch == want.epoch
            && s.live.is_some_and(|l| l.id == want.run.id)
            && s.active(now)
            && s.stream.encoding == Encoding::Jpeg
    })
}

/// One encode: armed into a free output buffer for the run's size and the quality in use, bound
/// and fed by core 1, its file handed to the send task with the frame's number and capture time
/// from core 1. Cancelled when the stream moves on, or when the quality changes before core 1
/// binds it.
async fn encode(enc: &mut Encoder, want: Want) {
    let Some((blank, cap)) = prepare(enc, &want) else {
        return;
    };
    let mut armed = match enc.arm(&mut blank.mem[..cap]) {
        Ok(a) => a,
        Err(e) => {
            fail(&e);
            return;
        }
    };
    let mut bound: Option<Instant> = None;
    let r = loop {
        if let Ok(r) = with_timeout(LIVE_LOOK, armed.wait()).await {
            break r;
        }
        if !keep_waiting(armed.input(), &want, &mut bound) {
            cancel(armed);
            return;
        }
    };
    let now = Instant::now();
    let input = armed.input();
    drop(armed);
    let Some((frame, len)) = settle(r, input, &want) else {
        return;
    };
    espion_core1::release_encoder(frame.buffer);
    finish(&want, frame, blank, len, now);
}

/// Cancels an armed encode; its hold on a frame bound meanwhile ends.
#[inline(never)]
fn cancel(armed: Armed<'_>) {
    release(armed.cancel(), espion_core1::live_frame());
}

/// Whether an armed encode, still running after a [`LIVE_LOOK`] (its input side `input`), is
/// still waited for.
#[inline(never)]
fn keep_waiting(input: Side, want: &Want, bound: &mut Option<Instant>) -> bool {
    let now = Instant::now();
    match input {
        Side::Open => {
            let quality = shared(|s| s.encoder.quality);
            still_wanted(want, now) && quality == want.quality
        }
        Side::Feeding(_) | Side::Fed(_) => {
            let since = *bound.get_or_insert(now);
            let late = ENCODE_TIMEOUT + Duration::from_micros(u64::from(want.run.period_us));
            if now - since > late {
                log::warn!("jpeg: no end of an encode within {} ms", late.as_millis());
                count_error();
                return false;
            }
            still_wanted(want, now)
        }
        // `wait` returns the abandon at its next poll.
        Side::Abandoned(_) | Side::Idle => true,
    }
}

/// An encode's end (`r`, its input side `input`): its frame and file length if it made a file of
/// the frame core 1 bound in this run; otherwise the encode's hold ends (and an error is counted).
#[inline(never)]
fn settle(r: Result<usize, Error>, input: Side, want: &Want) -> Option<(LiveFrame, usize)> {
    let frame = espion_core1::live_frame();
    let ours = tag(input).is_some_and(|t| t == frame.frame) && frame.run == want.run.id;
    match r {
        Ok(len) if ours => return Some((frame, len)),
        // Abandoned: the frame was lost in capture, which the capture task counts.
        Ok(_) | Err(Error::Abandoned) => {}
        Err(e) => fail(&e),
    }
    release(input, frame);
    None
}

/// The frame core 1 bound the encode to.
const fn tag(input: Side) -> Option<u32> {
    match input {
        Side::Fed(t) | Side::Feeding(t) | Side::Abandoned(t) => Some(t),
        Side::Open | Side::Idle => None,
    }
}

/// The encode's hold on its frame's buffer ends: the buffer goes back once core 1's result for it
/// was done with too.
fn release(input: Side, frame: LiveFrame) {
    if tag(input) == Some(frame.frame) {
        espion_core1::release_encoder(frame.buffer);
    }
}

/// The encoder set to the run's size and the quality in use; a free output buffer and the
/// part of it the encoder gets (the most the mode needs).
#[inline(never)]
fn prepare(enc: &mut Encoder, want: &Want) -> Option<(Blank, usize)> {
    let cfg = Config::new(want.run.width, want.run.height, want.quality);
    if *enc.config() != cfg
        && let Err(e) = enc.set_config(cfg)
    {
        fail(&e);
        return None;
    }
    Some((take_blank()?, cfg.max_output_len().min(OUT_LEN)))
}

/// An encode's file, `len` bytes in `blank`, finished at `now`: counted, and handed to the send
/// task (`max_fps` and the stream rules applied here) with the frame's number, its capture time
/// (core 1's last strip bound) and the encode's span.
#[inline(never)]
fn finish(want: &Want, frame: LiveFrame, blank: Blank, len: usize, now: Instant) {
    let mhz = esp_hal::clock::cpu_clock().as_mhz();
    let timestamp_us = now
        .as_micros()
        .saturating_sub(u64::from(espion_core1::age(frame.capture) / mhz));
    let rel = |c: u32| (c.wrapping_sub(frame.capture) as i32) / mhz as i32;
    let end_us = (now.as_micros() - timestamp_us) as u32;
    let span = EncodeSpan {
        start_us: rel(frame.first_feed),
        input_end_us: rel(frame.last_feed).max(0) as u32,
        end_us,
    };
    let us = (i64::from(end_us) - i64::from(span.start_us)).max(0) as u32;
    let out = blank.into_file(len);
    let period_us = u64::from(want.run.period_us);
    let generation = shared(|s| {
        s.encoder.frame_len = len as u32;
        s.encoder.encode_us = us;
        (s.epoch == want.epoch && s.active(now) && s.admit(now, period_us)).then_some(s.generation)
    });
    let Some(generation) = generation else {
        return;
    };
    // The newest file replaces one still waiting: skipped because the link was busy.
    if JOB.try_take().is_some() {
        shared(|s| s.counters.frames_skipped = s.counters.frames_skipped.wrapping_add(1));
    }
    JOB.signal(Job {
        data: Payload::Jpeg(out),
        high_bits: false,
        number: want.run.base.wrapping_add(frame.frame),
        generation,
        epoch: want.epoch,
        encoding: Encoding::Jpeg,
        len: len as u32,
        width: want.run.width,
        height: want.run.height,
        timestamp_us,
        encode: Some(span),
    });
}

/// Logs and counts an encoder error (rare: the stream goes on).
#[inline(never)]
fn fail(e: &Error) {
    log::warn!("jpeg: a frame was not encoded: {e:?}");
    count_error();
}

fn count_error() {
    shared(|s| s.encoder.errors = s.encoder.errors.wrapping_add(1));
}

// ── Automatic quality ───────────────────────────────────────────────────────────────────────

/// The automatic quality's period accounts: link-busy skips and the send task's busy time at
/// the period's start.
struct Auto {
    since: Instant,
    skipped: u32,
    busy_us: u32,
}

impl Auto {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            skipped: 0,
            busy_us: 0,
        }
    }

    /// At the end of a period: the quality for the next one (only while JPEG frames go out
    /// with `auto_quality` on; otherwise the set quality).
    fn step(&mut self) {
        let now = Instant::now();
        let elapsed = now - self.since;
        if elapsed < Duration::from_millis(u64::from(AUTO_QUALITY_PERIOD_MS)) {
            return;
        }
        let busy_us = SEND_BUSY_US.load(Ordering::Relaxed);
        let busy_pct = (u64::from(busy_us.wrapping_sub(self.busy_us)) * 100
            / elapsed.as_micros().max(1))
        .min(100) as u8;
        self.busy_us = busy_us;
        self.since = now;
        shared(|s| {
            let skipped = s.counters.frames_skipped.wrapping_sub(self.skipped);
            self.skipped = s.counters.frames_skipped;
            let set = s.stream.jpeg_quality;
            s.encoder.quality = if s.stream.auto_quality && s.active(now) {
                espion_proto::cam::auto_quality(s.encoder.quality, set, skipped > 0, busy_pct)
            } else {
                set
            };
        });
    }
}
