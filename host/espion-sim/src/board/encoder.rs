//! The board's JPEG encoder: its own thread, with a waiting slot holding the newest captured
//! frame for it and a pool of output buffers.

use std::{
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use espion_proto::cam::{CameraSettings, EncodeSpan, Encoding, JPEG_FRAME_MAX};

use super::{Capture, Sensor, engine::Event, render, us_between};

/// A captured frame for the encoder.
pub(super) struct Job {
    pub capture: Capture,
    pub generation: u32,
    pub camera: CameraSettings,
    pub quality: u8,
    pub timestamp_us: u64,
}

/// A JPEG frame ready for the link.
pub(super) struct Encoded {
    pub frame: u32,
    pub generation: u32,
    pub width: u16,
    pub height: u16,
    pub timestamp_us: u64,
    pub captured: Instant,
    pub data: Vec<u8>,
    pub encode_us: u32,
    /// The encode, after the capture (the whole frame there at its start).
    pub encode: EncodeSpan,
}

/// The encoder's waiting slot (the newest captured frame for it) and the output buffers.
#[derive(Default)]
pub(super) struct Slot {
    state: Mutex<SlotState>,
    pub wake: Condvar,
}

#[derive(Default)]
pub(super) struct SlotState {
    pub job: Option<Job>,
    pub pool: Vec<Vec<u8>>,
}

impl Slot {
    pub fn lock(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A baseline greyscale JPEG of the RAW8 picture `raw` of the settings' size at `quality`,
/// into `out`.
pub fn encode_jpeg(
    c: &CameraSettings,
    raw: &[u8],
    quality: u8,
    out: &mut Vec<u8>,
) -> Result<(), jpeg_encoder::EncodingError> {
    out.clear();
    jpeg_encoder::Encoder::new(&mut *out, quality).encode(
        raw,
        c.width,
        c.height,
        jpeg_encoder::ColorType::Luma,
    )
}

/// The encoder thread: takes the waiting frame, renders it in RAW8, encodes it at its
/// quality and hands the file to the engine.
pub(super) fn run(slot: &Slot, tx: &mpsc::Sender<Event>, stop: &AtomicBool, sensor: &dyn Sensor) {
    let mut raw = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        let (job, mut out) = {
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
        render(sensor, &job.camera, Encoding::Raw8, &job.capture, &mut raw);
        let t = Instant::now();
        let ok = encode_jpeg(&job.camera, &raw, job.quality, &mut out).is_ok()
            && out.len() <= JPEG_FRAME_MAX as usize;
        let end = Instant::now();
        let captured = job.capture.at;
        let event = if ok {
            Event::Encoded(Encoded {
                frame: job.capture.number,
                generation: job.generation,
                width: job.camera.width,
                height: job.camera.height,
                timestamp_us: job.timestamp_us,
                captured,
                data: out,
                encode_us: us_between(t, end),
                encode: {
                    let start_us = us_between(captured, t);
                    EncodeSpan {
                        start_us: start_us.min(i32::MAX as u32) as i32,
                        input_end_us: start_us,
                        end_us: us_between(captured, end),
                    }
                },
            })
        } else {
            Event::EncodeFailed(out)
        };
        if tx.send(event).is_err() {
            return;
        }
    }
}
