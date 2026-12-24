//! The board engine's own thread: requests and their checks, the state and its counters, the
//! captures, the frames to the link and the blobs of each detected frame, the automatic
//! exposure and quality.

use std::{
    net::{SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use espion_proto::cam::{
    BLOB_BYTES, Blob, CHUNK_MAX, CamError, CameraSettings, Counters, DetectSettings, DetectState,
    DetectTiming, EncodeSpan, EncoderState, Encoding, Exposure, FRAME_BLOBS_MAX, FrameBlobs,
    FrameChunk, FrameSync, FrameTiming, MAX_DATAGRAM, Message, Op, Pacer, Reply, Request, Response,
    STREAM_TIMEOUT_MS, Span, State, StreamSettings, auto_exposure, auto_exposure_cap, auto_quality,
    pack_blobs,
};
use espion_vision::{refine::Spot, track::DefaultTracker};
use ov9281::Mode;

use super::{
    BoardConfig, Capture, EXPOSURE_PERIOD, QUALITY_PERIOD, Sensor, camera,
    detector::{self, Detected, follow},
    encoder::{self, Encoded},
    link::Link,
    render, sat16, us_between,
};
use crate::detect;

/// What wakes the engine.
pub(super) enum Event {
    /// A datagram from `SocketAddr`.
    Datagram(Vec<u8>, SocketAddr),
    /// The encoder finished a frame.
    Encoded(Encoded),
    /// The encoder failed on a frame (its output buffer back for reuse).
    EncodeFailed(Vec<u8>),
    /// The detector finished a frame.
    Detected(Detected),
}

/// The frame being sent.
struct Sending {
    frame: u32,
    generation: u32,
    encoding: Encoding,
    width: u16,
    height: u16,
    timestamp_us: u64,
    captured: Instant,
    /// The JPEG encode it went through.
    encode: Option<EncodeSpan>,
    /// When its send started, µs after the capture.
    send_start_us: u32,
    len: u32,
    offset: u32,
}

/// Most chunks sent in a row before requests and captures are looked at again.
const BURST: usize = 32;

pub(super) struct Engine {
    rx: Receiver<Event>,
    slot: Arc<encoder::Slot>,
    link: Link,
    /// The host's bandwidth limit for the frames.
    pacer: Pacer,
    sensor: Arc<dyn Sensor>,

    camera: CameraSettings,
    mode: Mode,
    stream: StreamSettings,
    generation: u32,
    counters: Counters,
    encoder: EncoderState,
    start: Instant,
    /// The last frame sent whole.
    timing: Option<FrameTiming>,
    /// PPS captures reported in the last state ([`Sensor::ptp`]).
    pps_reported: u32,

    peer: Option<SocketAddr>,
    last_request: Instant,
    /// The last request executed, its source and its result: a repeat (same number, same
    /// source) is answered with that result and not executed again, as on the board.
    last: Option<(SocketAddr, Request, Result<(), CamError>)>,

    period: Duration,
    /// The next capture: when, and its place on the sensor's schedule.
    next_capture: Instant,
    next_sync: Option<FrameSync>,
    next_dark: bool,
    frame: u32,
    next_send: Instant,
    sending: Option<Sending>,
    /// The link's waiting slot: the newest JPEG frame encoded while another was being sent.
    ready: Option<Encoded>,
    /// Automatic quality: end of the current period, link time spent on frames in it, when
    /// the frame being sent started, and `frames_skipped` at the period's start.
    quality_due: Instant,
    link_busy: Duration,
    busy_since: Option<Instant>,
    skipped_at: u32,
    /// The frame being sent (raw: rendered here; JPEG: the encoder's file).
    pixels: Vec<u8>,
    out: [u8; MAX_DATAGRAM],

    detect_slot: Arc<detector::Slot>,
    /// The detector as a state reports it: `threshold` is the next frame's, the detect times
    /// are those since the last state (`detect_us_mean` unused here: [`Engine::detect_us`]).
    detect: DetectState,
    /// Changes with the detection settings and the mode: results of frames handed to the
    /// detector before are dropped.
    detect_epoch: u32,
    /// Detect time sum and frames since the last state.
    detect_us: (u64, u32),
    /// Automatic exposure: end of the current period, highest blob peak sent in it.
    exposure_due: Instant,
    exposure_peak: Option<u8>,
    /// A FrameBlobs' blob bytes.
    blob_bytes: Vec<u8>,
    /// The blobs' identities, as on the board: the tracker, the generation of its tracks,
    /// and a frame's kept blobs and their IDs.
    tracker: Box<DefaultTracker>,
    tracked_generation: u32,
    spots: Vec<Spot>,
    ids: Vec<u32>,
}

impl Engine {
    pub fn new(
        sock: UdpSocket,
        rx: Receiver<Event>,
        slot: Arc<encoder::Slot>,
        detect_slot: Arc<detector::Slot>,
        sensor: Arc<dyn Sensor>,
        cfg: &BoardConfig,
        mode: Mode,
    ) -> Self {
        let now = Instant::now();
        let period = Duration::from_nanos(mode.frame_ns() as u64);
        let mut engine = Self {
            rx,
            slot,
            link: Link::new(sock, &cfg.link, now),
            pacer: Pacer::new(),
            sensor,
            camera: camera::applied(&cfg.camera, &mode),
            mode,
            stream: cfg.stream,
            generation: 1,
            counters: Counters::default(),
            encoder: EncoderState {
                quality: cfg.stream.jpeg_quality,
                ..EncoderState::default()
            },
            start: now,
            timing: None,
            pps_reported: 0,
            peer: None,
            last_request: now,
            last: None,
            period,
            next_capture: now + period,
            next_sync: None,
            next_dark: false,
            frame: 0,
            next_send: now,
            sending: None,
            ready: None,
            quality_due: now + QUALITY_PERIOD,
            link_busy: Duration::ZERO,
            busy_since: None,
            skipped_at: 0,
            pixels: Vec::new(),
            out: [0; MAX_DATAGRAM],
            detect_slot,
            detect: DetectState {
                settings: cfg.detect,
                threshold: cfg.detect.threshold,
                background_median: 0,
                background_sigma: 0,
                detect_us_mean: 0,
                detect_us_max: 0,
                frames_detected: 0,
                frames_skipped: 0,
                frames_cut: 0,
                blobs_dropped: 0,
                blobs_filtered: 0,
                fault: false,
                available: true,
            },
            detect_epoch: 0,
            detect_us: (0, 0),
            exposure_due: now + EXPOSURE_PERIOD,
            exposure_peak: None,
            blob_bytes: vec![0; MAX_DATAGRAM],
            tracker: Box::default(),
            tracked_generation: 0,
            spots: Vec::new(),
            ids: Vec::new(),
        };
        engine.schedule(now);
        engine
    }

    /// The next capture after `after`: the sensor's next trigger, or one frame period later
    /// while it free-runs.
    fn schedule(&mut self, after: Instant) {
        (self.next_capture, self.next_sync, self.next_dark) = match self.sensor.trigger(after) {
            Some(t) => (t.at, Some(t.sync), t.dark),
            None => (after + self.period, None, false),
        };
    }

    pub fn run(mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            while let Ok(e) = self.rx.try_recv() {
                self.event(e);
            }
            let now = Instant::now();
            self.link.flush(now);
            if now >= self.quality_due {
                self.auto_quality(now);
            }
            if now >= self.exposure_due {
                self.auto_exposure(now);
            }
            if now >= self.next_capture {
                if now - self.next_capture > self.period * 8 {
                    // Fell far behind (the process was stopped): resume from now.
                    self.schedule(now.checked_sub(self.period).unwrap_or(now));
                    continue;
                }
                let capture = Capture {
                    number: self.frame,
                    at: self.next_capture,
                    sync: self.next_sync,
                    dark: self.next_dark,
                };
                self.frame = self.frame.wrapping_add(1);
                self.schedule(capture.at);
                self.capture(capture, now);
                continue;
            }
            if !self.active(now) {
                self.drop_frames();
            }
            let mut sent = 0;
            let mut wait_tokens = None;
            while self.sending.is_some() && sent < BURST {
                let now_us = self.start.elapsed().as_micros() as u64;
                let wait = self.pacer.wait_us(now_us, self.stream.max_kbps);
                if wait > 0 {
                    wait_tokens = Some(Duration::from_micros(wait));
                    break;
                }
                // A whole datagram's line time must be there; the unused part is given back.
                match self.link.take_datagram() {
                    None => {
                        let n = self.send_chunk();
                        self.pacer.sent(now_us, n);
                        self.link.refund(n);
                        sent += 1;
                    }
                    Some(wait) => {
                        wait_tokens = Some(wait);
                        break;
                    }
                }
            }
            if self.sending.is_some() && wait_tokens.is_none() {
                continue;
            }
            let now = Instant::now();
            let mut next = self
                .next_capture
                .min(self.quality_due)
                .min(self.exposure_due);
            if let Some(due) = self.link.next_due() {
                next = next.min(due);
            }
            let mut until = next.saturating_duration_since(now);
            if let Some(w) = wait_tokens {
                until = until.min(w);
            }
            match self.rx.recv_timeout(until.min(Duration::from_millis(20))) {
                Ok(e) => self.event(e),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Datagram(d, src) => self.handle(&d, src),
            Event::Encoded(f) => self.encoded(f),
            Event::EncodeFailed(buf) => {
                self.encoder.errors = self.encoder.errors.wrapping_add(1);
                self.slot.lock().pool.push(buf);
            }
            Event::Detected(d) => self.detected(d),
        }
    }

    /// A frame through the detector: the area filter, the IDs, the next automatic threshold,
    /// the counters, and its blobs to the host while one polls. A cut frame, as on the board:
    /// only counted, and its background moves the automatic threshold.
    fn detected(&mut self, d: Detected) {
        let Detected {
            job,
            blobs,
            lost,
            cut,
            background,
            detect_us,
            started,
            found,
            measured,
        } = d;
        if job.epoch != self.detect_epoch {
            self.detect_slot.lock().pool.push(blobs);
            return;
        }
        let det = &mut self.detect;
        let format = job.camera.format;
        if cut {
            det.frames_skipped = det.frames_skipped.wrapping_add(1);
            det.frames_cut = det.frames_cut.wrapping_add(1);
            // Too bright to count as nothing seen.
            self.exposure_peak = Some(u8::MAX);
            follow(det, format, background);
            self.detect_slot.lock().pool.push(blobs);
            return;
        }
        det.frames_detected = det.frames_detected.wrapping_add(1);
        det.detect_us_max = det.detect_us_max.max(detect_us);
        self.detect_us.0 += u64::from(detect_us);
        self.detect_us.1 += 1;
        let settings = det.settings;
        let kept = blobs.iter().filter(|b| settings.keeps(b.area));
        let filtered = blobs.len() - kept.clone().count();
        // The identities of the blobs a frame can carry, whether a host polls or not. Another
        // generation is another sensor window: its blobs are other blobs.
        if self.tracked_generation != job.generation {
            self.tracked_generation = job.generation;
            self.tracker.reset();
        }
        self.spots.clear();
        self.spots
            .extend(kept.clone().take(FRAME_BLOBS_MAX).map(|b| Spot {
                x: b.x,
                y: b.y,
                width: b.width,
                flux: b.flux,
            }));
        self.ids.clear();
        self.ids.resize(self.spots.len(), 0);
        let (w, h) = (job.camera.width, job.camera.height);
        self.tracker
            .update(job.timestamp_us, w, h, &self.spots, &mut self.ids);
        let ids = self.ids.iter().copied().chain(std::iter::repeat(0));
        let tracked = kept.clone().zip(ids).map(|(b, id)| Blob { id, ..*b });
        let (n, all) = pack_blobs(tracked, &mut self.blob_bytes);
        let sent = &self.blob_bytes[..n];
        let dropped = lost as usize + (blobs.len() - filtered) - n / BLOB_BYTES;
        det.blobs_filtered = det.blobs_filtered.wrapping_add(filtered as u32);
        det.blobs_dropped = det.blobs_dropped.wrapping_add(dropped as u32);
        follow(det, format, background);
        let now = Instant::now();
        let Some(peer) = self.peer.filter(|_| self.host_active(now)) else {
            self.detect_slot.lock().pool.push(blobs);
            return;
        };
        let sent_peak = sent
            .as_chunks::<BLOB_BYTES>()
            .0
            .iter()
            .map(|b| Blob::from_bytes(*b).peak)
            .max();
        self.exposure_peak = self.exposure_peak.max(sent_peak);
        let c = &job.camera;
        let mut flags = 0;
        if dropped > 0 || !all {
            flags |= FrameBlobs::OVERFLOW;
        }
        if job.auto {
            flags |= FrameBlobs::AUTO_THRESHOLD;
        }
        if job.capture.dark {
            flags |= FrameBlobs::DARK;
        }
        let n = FrameBlobs {
            frame: job.capture.number,
            generation: job.generation,
            timestamp_us: job.timestamp_us,
            format: c.format,
            width: c.width,
            height: c.height,
            threshold: job.threshold,
            detect_us,
            // The whole frame as one strip, detected after the capture.
            timing: DetectTiming {
                strips_lead_us: 0,
                strips_end_us: us_between(job.capture.at, found),
                published_us: us_between(job.capture.at, measured),
                queued_us: us_between(job.capture.at, now),
                measure_us: sat16(us_between(found, measured)),
                strips: 1,
                strip_lines: c.height,
                late_strips: 0,
                start_max_us: sat16(us_between(job.capture.at, started)),
                detect_max_us: sat16(us_between(started, found)),
                copy_wait_max_us: 0,
                hold_max_us: sat16(us_between(job.capture.at, found)),
                hold_budget_us: sat16(job.period_us),
            },
            flags,
            // The sensor's schedule; none when it runs free.
            sync: job.capture.sync,
            blobs: sent,
        }
        .encode(&mut self.out)
        .expect("FrameBlobs fit a datagram")
        .len();
        self.detect_slot.lock().pool.push(blobs);
        // Blobs share the line; like the answers they may overdraw the bucket.
        self.link.charge(n);
        self.transmit(n, peer);
    }

    /// One step of the automatic exposure at the end of a period (`cam::auto_exposure`), on
    /// the highest peak of the blobs sent in it. A controls change: the stream goes on.
    fn auto_exposure(&mut self, now: Instant) {
        if self.camera.auto_exposure {
            let cap = auto_exposure_cap(self.mode.line_ns(), self.mode.max_exposure_lines());
            let next = auto_exposure(
                Exposure {
                    lines: self.camera.exposure_lines,
                    gain_sixteenths: self.camera.gain_sixteenths,
                },
                self.exposure_peak,
                cap,
            );
            self.camera.exposure_lines = next.lines;
            self.camera.gain_sixteenths = next.gain_sixteenths;
        }
        self.exposure_peak = None;
        self.exposure_due = (self.exposure_due + EXPOSURE_PERIOD).max(now);
    }

    /// A JPEG file from the encoder: sent now if the link is free, else it waits in the
    /// link's slot (replacing an older waiting one, which counts as skipped).
    fn encoded(&mut self, f: Encoded) {
        self.encoder.frame_len = f.data.len() as u32;
        self.encoder.encode_us = f.encode_us;
        if f.generation != self.generation
            || self.stream.encoding != Encoding::Jpeg
            || !self.active(Instant::now())
        {
            self.slot.lock().pool.push(f.data);
            return;
        }
        if self.sending.is_some() {
            if let Some(old) = self.ready.replace(f) {
                self.counters.frames_skipped = self.counters.frames_skipped.wrapping_add(1);
                self.slot.lock().pool.push(old.data);
            }
        } else {
            self.start_jpeg(f);
        }
    }

    fn start_jpeg(&mut self, f: Encoded) {
        let old = std::mem::replace(&mut self.pixels, f.data);
        self.slot.lock().pool.push(old);
        let now = Instant::now();
        self.busy_since = Some(now);
        self.sending = Some(Sending {
            frame: f.frame,
            generation: f.generation,
            encoding: Encoding::Jpeg,
            width: f.width,
            height: f.height,
            timestamp_us: f.timestamp_us,
            captured: f.captured,
            encode: Some(f.encode),
            send_start_us: us_between(f.captured, now),
            len: self.pixels.len() as u32,
            offset: 0,
        });
    }

    /// Drops the frame being sent and the frames waiting for the encoder and the link.
    fn drop_frames(&mut self) {
        if self.sending.take().is_some()
            && let Some(t) = self.busy_since.take()
        {
            self.link_busy += t.elapsed();
        }
        let mut slot = self.slot.lock();
        slot.job = None;
        if let Some(r) = self.ready.take() {
            slot.pool.push(r.data);
        }
    }

    /// One step of the automatic quality at the end of a period (`cam::auto_quality`).
    fn auto_quality(&mut self, now: Instant) {
        if let Some(t) = self.busy_since.as_mut() {
            self.link_busy += now - *t;
            *t = now;
        }
        let skipped = self.counters.frames_skipped != self.skipped_at;
        let busy_pct = (self.link_busy.as_secs_f64() * 100.0 / QUALITY_PERIOD.as_secs_f64())
            .round()
            .min(100.0) as u8;
        if self.stream.encoding == Encoding::Jpeg && self.stream.auto_quality && self.active(now) {
            self.encoder.quality = auto_quality(
                self.encoder.quality,
                self.stream.jpeg_quality,
                skipped,
                busy_pct,
            );
        }
        self.skipped_at = self.counters.frames_skipped;
        self.link_busy = Duration::ZERO;
        self.quality_due = (self.quality_due + QUALITY_PERIOD).max(now);
    }

    /// A host polls: answers and blobs go to it.
    fn host_active(&self, now: Instant) -> bool {
        self.peer.is_some()
            && now - self.last_request < Duration::from_millis(STREAM_TIMEOUT_MS as u64)
    }

    /// Frames go to the host.
    fn active(&self, now: Instant) -> bool {
        self.stream.enabled && self.host_active(now)
    }

    fn capture(&mut self, capture: Capture, now: Instant) {
        self.counters.frames_captured = self.counters.frames_captured.wrapping_add(1);
        let at = capture.at;
        // The frame's timestamp, which its chunks and its blobs carry.
        let timestamp_us = at.saturating_duration_since(self.start).as_micros() as u64;
        if self.detect.settings.enabled && !self.detect.fault {
            let job = detector::Job {
                capture,
                generation: self.generation,
                camera: self.camera,
                timestamp_us,
                period_us: self.period.as_micros().min(u128::from(u32::MAX)) as u32,
                threshold: self.detect.threshold,
                split: detect::split(
                    self.camera.format,
                    self.detect.background_median,
                    self.detect.settings.area_bounds().0,
                ),
                auto: self.detect.settings.auto_threshold,
                epoch: self.detect_epoch,
            };
            let mut s = self.detect_slot.lock();
            if s.busy {
                self.detect.frames_skipped = self.detect.frames_skipped.wrapping_add(1);
            } else {
                (s.job, s.busy) = (Some(job), true);
            }
            drop(s);
            self.detect_slot.wake.notify_one();
        }
        if !self.active(now) {
            return;
        }
        let jpeg = self.stream.encoding == Encoding::Jpeg;
        // Raw: one frame in flight. JPEG: the encoder and the link have waiting slots.
        if !jpeg && self.sending.is_some() {
            self.counters.frames_skipped = self.counters.frames_skipped.wrapping_add(1);
            return;
        }
        if self.stream.max_fps > 0 {
            let slack = self.period / 2;
            if at + slack < self.next_send {
                return;
            }
            let interval = Duration::from_secs_f64(1.0 / self.stream.max_fps as f64);
            self.next_send = (self.next_send + interval).max(at + interval - slack);
        }
        if jpeg {
            let job = encoder::Job {
                capture,
                generation: self.generation,
                camera: self.camera,
                quality: self.encoder.quality,
                timestamp_us,
            };
            if self.slot.lock().job.replace(job).is_some() {
                self.encoder.frames_skipped = self.encoder.frames_skipped.wrapping_add(1);
            }
            self.slot.wake.notify_one();
            return;
        }
        let encoding = self.stream.encoding;
        render(
            &*self.sensor,
            &self.camera,
            encoding,
            &capture,
            &mut self.pixels,
        );
        self.sending = Some(Sending {
            frame: capture.number,
            generation: self.generation,
            encoding,
            width: self.camera.width,
            height: self.camera.height,
            timestamp_us,
            captured: at,
            encode: None,
            send_start_us: us_between(at, Instant::now()),
            len: self.pixels.len() as u32,
            offset: 0,
        });
    }

    /// Sends the next chunk of the frame being sent; returns the datagram's length.
    fn send_chunk(&mut self) -> usize {
        let (Some(s), Some(peer)) = (self.sending.as_mut(), self.peer) else {
            return 0;
        };
        let start = s.offset as usize;
        let end = (start + CHUNK_MAX).min(s.len as usize);
        let chunk = FrameChunk {
            frame: s.frame,
            generation: s.generation,
            encoding: s.encoding,
            width: s.width,
            height: s.height,
            timestamp_us: s.timestamp_us,
            frame_len: s.len,
            offset: s.offset,
            data: &self.pixels[start..end],
        };
        let n = chunk
            .encode(&mut self.out)
            .expect("a chunk fits a datagram")
            .len();
        s.offset = end as u32;
        let done = end == s.len as usize;
        let (frame, encode, start_us, captured) = (s.frame, s.encode, s.send_start_us, s.captured);
        self.transmit(n, peer);
        if done {
            self.sending = None;
            self.counters.frames_sent = self.counters.frames_sent.wrapping_add(1);
            self.timing = Some(FrameTiming {
                frame,
                encode,
                send: Span {
                    start_us,
                    end_us: us_between(captured, Instant::now()).max(start_us),
                },
            });
            if let Some(t) = self.busy_since.take() {
                self.link_busy += t.elapsed();
            }
            if let Some(next) = self.ready.take() {
                self.start_jpeg(next);
            }
        }
        n
    }

    /// Sends `out[..n]` to `to` through the link (which may lose or hold it).
    fn transmit(&mut self, n: usize, to: SocketAddr) {
        self.counters.datagrams_sent = self.counters.datagrams_sent.wrapping_add(1);
        self.link.transmit(&self.out[..n], to);
    }

    fn handle(&mut self, datagram: &[u8], src: SocketAddr) {
        let Ok(Message::Request(req)) = Message::decode(datagram) else {
            return;
        };
        let now = Instant::now();
        self.peer = Some(src);
        self.last_request = now;
        let reply = match self.last {
            Some((from, last, r)) if from == src && last == req => r,
            _ => match req.op {
                Op::GetState | Op::Poll => Ok(()),
                Op::SetCamera(c) => self.set_camera(&c, now),
                Op::SetStream(s) => self.set_stream(s, now),
                Op::SetDetect(d) => self.set_detect(d),
                Op::SetLeds(_) => Err(CamError::NoLeds),
            },
        };
        self.last = Some((src, req, reply));
        let reply = match reply {
            Ok(()) => Reply::State(self.state(now)),
            Err(e) => Reply::Error(e),
        };
        let n = Response {
            seq: req.seq,
            reply,
        }
        .encode(&mut self.out)
        .expect("a response fits a datagram")
        .len();
        // Responses share the line; they may overdraw the bucket.
        self.link.charge(n);
        self.transmit(n, src);
    }

    fn set_camera(&mut self, c: &CameraSettings, now: Instant) -> Result<(), CamError> {
        let mode = camera::validate(c, self.stream.encoding, self.sensor.triggers())?;
        let applied = camera::applied(c, &mode);
        if mode != self.mode {
            let layout = |c: &CameraSettings| (c.format, c.width, c.height, c.readout, c.origin);
            if layout(&applied) != layout(&self.camera) {
                self.generation = self.generation.wrapping_add(1);
                // The detector starts over in the new layout, from the settings (the manual
                // threshold in the new format's units).
                let settings = self
                    .detect
                    .settings
                    .for_format(self.camera.format, applied.format);
                self.restart_detection(settings);
            }
            self.mode = mode;
            self.period = Duration::from_nanos(mode.frame_ns() as u64);
            self.schedule(now);
            self.drop_frames();
        }
        self.camera = applied;
        Ok(())
    }

    /// As on the board: with the automatic threshold the threshold in use stays until the next
    /// frame chooses one.
    fn set_detect(&mut self, d: DetectSettings) -> Result<(), CamError> {
        d.check(self.camera.format)?;
        let in_use = self.detect.threshold;
        self.restart_detection(d);
        if d.auto_threshold {
            self.detect.threshold = in_use;
        }
        Ok(())
    }

    /// New detection settings: the frames handed to the detector before are dropped, the next
    /// threshold is the settings'.
    fn restart_detection(&mut self, settings: DetectSettings) {
        self.detect_epoch = self.detect_epoch.wrapping_add(1);
        let mut s = self.detect_slot.lock();
        if s.job.take().is_some() {
            s.busy = false;
        }
        drop(s);
        self.detect.settings = settings;
        self.detect.threshold = settings.threshold;
    }

    fn set_stream(&mut self, s: StreamSettings, now: Instant) -> Result<(), CamError> {
        s.check(self.camera.format, self.camera.width, self.camera.height)?;
        if s.encoding != self.stream.encoding {
            self.generation = self.generation.wrapping_add(1);
            self.drop_frames();
        }
        if !s.enabled {
            self.drop_frames();
        }
        self.stream = s;
        self.encoder.quality = s.jpeg_quality;
        self.next_send = now;
        Ok(())
    }

    /// The state; the detect times start over.
    fn state(&mut self, now: Instant) -> State {
        let (sum, n) = std::mem::take(&mut self.detect_us);
        let detect = DetectState {
            detect_us_mean: sum.checked_div(u64::from(n)).unwrap_or(0) as u32,
            ..self.detect
        };
        self.detect.detect_us_max = 0;
        let uptime = now - self.start;
        State {
            camera: self.camera,
            stream: self.stream,
            mode: camera::mode_info(&self.mode),
            generation: self.generation,
            counters: self.counters,
            encoder: self.encoder,
            uptime_us: uptime.as_micros() as u64,
            timing: self.timing,
            detect,
            ptp: self.sensor.ptp(now, uptime, &mut self.pps_reported),
            mac: self.sensor.mac(),
            imu: self.sensor.imu(now),
            chip_temp_mc: Some(super::CHIP_TEMP_MC),
            // The simulated scene lights its markers whatever is asked.
            leds: None,
        }
    }
}
