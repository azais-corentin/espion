//! A recording replayed through the pipeline at the viewer's pace: up to a time (real-time
//! play), one tracked frame at a time (paused and stepped), or as fast as possible to a time or
//! a frame (a seek, in slices so the caller keeps answering), from where it is or from the
//! start again ([`Stepper::rewind`]).
//!
//! It feeds the pipeline exactly as `espion_server::replay::replay` does (each incoming record
//! at its arrival time, the pipeline polled at that time first, every set closed at the end),
//! so the frames are the same however the replay is paced.

use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
    time::{Duration, Instant},
};

use espion_server::{
    pipeline::{Pipeline, TrackedFrame},
    record::{Direction, Reader, Record},
};

/// Records fed between two looks at a seek's deadline.
const SEEK_CHECK: u32 = 32;

/// Where a seek goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Every record that arrived by this time (ns since the recording's start) fed, as
    /// [`Stepper::advance_to`] leaves it.
    Time(u64),
    /// This many frames handed out since the start, as [`Stepper::step_frame`] leaves it.
    Frame(u64),
}

pub struct Stepper<R: Read> {
    reader: Reader<R>,
    pipeline: Pipeline,
    /// The next incoming record, read ahead.
    next: Option<Record>,
    /// The end was reached and the last sets closed.
    ended: bool,
    /// Arrival time of the last record fed, ns since the recording's start.
    at_ns: u64,
    /// Frames handed out since the start.
    handed: u64,
    /// Frames closed and not handed out yet.
    ready: VecDeque<TrackedFrame>,
    closed: Vec<TrackedFrame>,
}

impl<R: Read> Stepper<R> {
    pub fn new(mut reader: Reader<R>, pipeline: Pipeline) -> io::Result<Self> {
        let next = next_incoming(&mut reader)?;
        Ok(Self {
            reader,
            pipeline,
            next,
            ended: false,
            at_ns: 0,
            handed: 0,
            ready: VecDeque::new(),
            closed: Vec::new(),
        })
    }

    /// Starts over: `reader` reads the recording from its start, into a fresh pipeline on the
    /// current one's configuration and rig (a calibration applied meanwhile is kept).
    pub fn rewind(&mut self, reader: Reader<R>) -> io::Result<()> {
        let pipeline = Pipeline::new(self.pipeline.config().clone(), self.pipeline.rig().clone());
        *self = Self::new(reader, pipeline)?;
        Ok(())
    }

    pub fn pipeline(&self) -> &Pipeline {
        &self.pipeline
    }

    pub fn pipeline_mut(&mut self) -> &mut Pipeline {
        &mut self.pipeline
    }

    /// Arrival time of the last record fed, ns since the recording's start.
    pub fn at_ns(&self) -> u64 {
        self.at_ns
    }

    /// Arrival time of the next record, if any is left.
    pub fn next_ns(&self) -> Option<u64> {
        self.next.as_ref().map(|r| r.at_ns)
    }

    /// Frames handed out since the start.
    pub fn frames(&self) -> u64 {
        self.handed
    }

    /// Every record was fed and every frame handed out.
    pub fn finished(&self) -> bool {
        self.ended && self.ready.is_empty()
    }

    /// `target` lies behind where the stepper is: reaching it takes a [`Self::rewind`] first.
    pub fn behind(&self, target: Target) -> bool {
        match target {
            Target::Time(t) => t < self.at_ns,
            Target::Frame(n) => n < self.handed,
        }
    }

    /// Feeds every record that arrived by `t_ns` (and at the end of the recording closes the
    /// last sets); every frame closed goes to `out`.
    pub fn advance_to(&mut self, t_ns: u64, out: &mut Vec<TrackedFrame>) -> io::Result<()> {
        self.seek(Target::Time(t_ns), None, out).map(|_| ())
    }

    /// The next frame to close, feeding records until one does; `None` at the end.
    pub fn step_frame(&mut self) -> io::Result<Option<TrackedFrame>> {
        while self.ready.is_empty() {
            if !self.feed()? {
                return Ok(None);
            }
        }
        self.handed += 1;
        Ok(self.ready.pop_front())
    }

    /// Goes forward to `target` as fast as possible, every frame handed out to `out`; with a
    /// `deadline`, stops once it passed and returns `false` (call again to go on). `true` once
    /// the target (or the end of the recording) is reached. A target behind the stepper is
    /// reached at once.
    pub fn seek(
        &mut self,
        target: Target,
        deadline: Option<Instant>,
        out: &mut Vec<TrackedFrame>,
    ) -> io::Result<bool> {
        let mut fed = 0u32;
        loop {
            match target {
                Target::Time(t) => {
                    if !self.next.as_ref().is_some_and(|r| r.at_ns <= t) {
                        if self.next.is_none() {
                            self.feed()?;
                        }
                        self.hand_out(out);
                        return Ok(true);
                    }
                    self.feed()?;
                }
                Target::Frame(n) => {
                    if self.handed >= n {
                        return Ok(true);
                    }
                    match self.step_frame()? {
                        Some(f) => out.push(f),
                        None => return Ok(true),
                    }
                }
            }
            fed += 1;
            if fed.is_multiple_of(SEEK_CHECK) && deadline.is_some_and(|d| Instant::now() >= d) {
                if let Target::Time(_) = target {
                    self.hand_out(out);
                }
                return Ok(false);
            }
        }
    }

    /// Every frame closed goes to `out`.
    fn hand_out(&mut self, out: &mut Vec<TrackedFrame>) {
        self.handed += self.ready.len() as u64;
        out.extend(self.ready.drain(..));
    }

    /// Feeds the next record, or at the end closes the last sets; `false` when nothing was
    /// left.
    fn feed(&mut self) -> io::Result<bool> {
        match self.next.take() {
            Some(r) => {
                self.pipeline
                    .receive(r.at_ns, r.board, &r.datagram, &mut self.closed);
                self.at_ns = r.at_ns;
                self.next = next_incoming(&mut self.reader)?;
            }
            None if !self.ended => {
                // The sets still open close when their wait ends, as they would have live.
                while let Some(d) = self.pipeline.deadline() {
                    self.pipeline.poll(d, &mut self.closed);
                }
                self.ended = true;
            }
            None => return Ok(false),
        }
        self.ready.extend(self.closed.drain(..));
        Ok(true)
    }
}

/// The next record from the boards (the host's own requests are skipped).
fn next_incoming<R: Read>(reader: &mut Reader<R>) -> io::Result<Option<Record>> {
    while let Some(r) = reader.next_record()? {
        if r.direction == Direction::In {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

/// The replay's clock: the recording's time running at `speed` times real time from
/// `origin`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    /// The recording's time `origin.1` (ns) at the instant `origin.0`.
    origin: (Instant, u64),
    speed: f64,
}

impl Clock {
    /// The recording's time `at_ns` now, running at `speed`.
    pub fn new(at_ns: u64, speed: f64, now: Instant) -> Self {
        Self {
            origin: (now, at_ns),
            speed,
        }
    }

    /// The recording's time at `now`, ns.
    pub fn at(&self, now: Instant) -> u64 {
        let real = now.saturating_duration_since(self.origin.0).as_nanos() as f64;
        self.origin.1 + (real * self.speed) as u64
    }

    /// The recording's time is `at_ns` at `now`.
    pub fn set(&mut self, at_ns: u64, now: Instant) {
        self.origin = (now, at_ns);
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Runs at `speed` from `now` on, the recording's time going on from where it is.
    pub fn set_speed(&mut self, speed: f64, now: Instant) {
        self.origin = (now, self.at(now));
        self.speed = speed;
    }

    /// Real time from `now` until the recording's time reaches `t_ns`.
    pub fn until(&self, t_ns: u64, now: Instant) -> Duration {
        let left = t_ns.saturating_sub(self.at(now));
        Duration::from_nanos((left as f64 / self.speed).ceil() as u64)
    }
}

/// Bytes of a recording's header and of a record's length, arrival and direction (the layout
/// of `espion_server::record`).
const FILE_HEAD: u64 = 6 + 2 + 1 + 8;
const RECORD_LEN: u64 = 4;
const RECORD_AT_DIR: usize = 8 + 1;

/// How long the recording at `path` plays: the arrival time of its last incoming record, ns
/// since its start (0 without one). Reads each record's head only.
pub fn duration_ns(path: &Path) -> io::Result<u64> {
    last_incoming_ns(BufReader::new(File::open(path)?))
}

/// The arrival time of the last incoming record of a recording (checked by `Reader::new`
/// already), skipping the datagrams; a record cut short by the end of the file ends it, as it
/// does for `Reader`.
fn last_incoming_ns<R: Read + Seek>(mut input: BufReader<R>) -> io::Result<u64> {
    let end = input.seek(SeekFrom::End(0))?;
    let mut pos = input.seek(SeekFrom::Start(FILE_HEAD))?;
    let mut last = 0;
    let mut head = [0u8; RECORD_AT_DIR];
    while pos + RECORD_LEN + RECORD_AT_DIR as u64 <= end {
        let mut len = [0u8; RECORD_LEN as usize];
        input.read_exact(&mut len)?;
        let len = u64::from(u32::from_le_bytes(len));
        if len < RECORD_AT_DIR as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("record of {len} bytes"),
            ));
        }
        pos += RECORD_LEN + len;
        if pos > end {
            break;
        }
        input.read_exact(&mut head)?;
        if head[8] == 0 {
            last = u64::from_le_bytes(head[..8].try_into().expect("8 bytes"));
        }
        // Within the buffer when the datagram is: no system call.
        input.seek_relative((len - RECORD_AT_DIR as u64) as i64)?;
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use espion_calib::Rig;
    use espion_proto::cam::{
        Blob, CameraSettings, Counters, DetectSettings, DetectState, DetectTiming, EncoderState,
        Encoding, Format, FrameBlobs, FrameSync, MAX_DATAGRAM, Message, ModeInfo, Op, Readout,
        Reply, Request, Response, SUBPIXEL, State, StreamSettings, TestPattern, pack_blobs,
    };
    use espion_server::{
        pipeline::Config,
        record::{Header, Writer},
        replay::replay,
    };

    use super::*;

    fn state(mac: u8) -> State {
        State {
            camera: CameraSettings {
                format: Format::Raw8,
                width: 640,
                height: 400,
                readout: Readout::Binned,
                origin: None,
                rate_mhz: 120_000,
                tolerance_mhz: 500,
                exposure_lines: 100,
                gain_sixteenths: 16,
                test_pattern: TestPattern::Off,
                auto_exposure: false,
            },
            stream: StreamSettings {
                enabled: false,
                encoding: Encoding::Raw8,
                max_fps: 0,
                jpeg_quality: 90,
                auto_quality: false,
                max_kbps: 0,
            },
            mode: ModeInfo {
                sensor_clock_mhz: 80,
                exceeds_datasheet_clock: false,
                hts: 728,
                vts: 457,
                psv: true,
                frame_rate_mhz: 120_000,
                rate_error_mhz: 0,
                max_exposure_lines: 440,
                line_ns: 18_200,
                frame_bytes: 256_000,
            },
            generation: 1,
            counters: Counters::default(),
            encoder: EncoderState::default(),
            uptime_us: 0,
            timing: None,
            detect: DetectState {
                settings: DetectSettings::DEFAULT,
                threshold: 40,
                background_median: 10,
                background_sigma: 1,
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
            ptp: None,
            mac: [2, 0, 0, 0, 0, mac],
            imu: None,
            chip_temp_mc: None,
            leds: None,
        }
    }

    /// Two boards answering a poll, then 40 frames each at 120 Hz, one of them a little late
    /// every fifth frame and missing every seventh, with a host request between.
    fn recording() -> Vec<u8> {
        let boards: [SocketAddr; 2] =
            ["[::1]:5009".parse().unwrap(), "[::1]:5010".parse().unwrap()];
        let mut w = Writer::new(
            Vec::new(),
            Header {
                protocol: espion_proto::VERSION,
                start_unix_us: 0,
            },
        )
        .unwrap();
        let mut buf = [0u8; MAX_DATAGRAM];
        let mut put = |w: &mut Writer<Vec<u8>>, at_ns, direction, board, m: Message<'_>| {
            let datagram = m.encode(&mut buf).unwrap().to_vec();
            w.write(&Record {
                at_ns,
                direction,
                board,
                datagram,
            })
            .unwrap();
        };
        for (i, &b) in boards.iter().enumerate() {
            let req = Request {
                seq: 1,
                op: Op::Poll,
            };
            put(&mut w, 0, Direction::Out, b, Message::Request(req));
            let resp = Response {
                seq: 1,
                reply: Reply::State(state(i as u8 + 1)),
            };
            put(
                &mut w,
                1_000 + i as u64,
                Direction::In,
                b,
                Message::Response(resp),
            );
        }
        let mut blob_bytes = vec![0u8; MAX_DATAGRAM];
        let mut records = Vec::new();
        for k in 1..=40u64 {
            let t = k * 8_333_333;
            for (i, &b) in boards.iter().enumerate() {
                if i == 1 && k % 7 == 0 {
                    continue;
                }
                let blobs = (0..2).map(|j| Blob {
                    id: j + 1,
                    x: (100 + 50 * j + k as u32) * SUBPIXEL,
                    y: 200 * SUBPIXEL,
                    width: 384,
                    flux: 5000,
                    area: 12,
                    peak: 200,
                });
                let (n, _) = pack_blobs(blobs, &mut blob_bytes);
                let delay = if i == 1 && k % 5 == 0 {
                    25_000_000
                } else {
                    400_000
                };
                let fb = FrameBlobs {
                    frame: k as u32,
                    generation: 1,
                    timestamp_us: t / 1000,
                    format: Format::Raw8,
                    width: 640,
                    height: 400,
                    threshold: 40,
                    detect_us: 500,
                    timing: DetectTiming {
                        strips_lead_us: 0,
                        strips_end_us: 0,
                        published_us: 0,
                        queued_us: 0,
                        measure_us: 0,
                        strips: 1,
                        strip_lines: 400,
                        late_strips: 0,
                        start_max_us: 0,
                        detect_max_us: 0,
                        copy_wait_max_us: 0,
                        hold_max_us: 0,
                        hold_budget_us: 0,
                    },
                    flags: 0,
                    sync: Some(FrameSync {
                        k,
                        capture_ns: t,
                        locked: true,
                    }),
                    blobs: &blob_bytes[..n],
                };
                let mut d = [0u8; MAX_DATAGRAM];
                records.push((t + delay + i as u64, b, fb.encode(&mut d).unwrap().to_vec()));
            }
        }
        records.sort_by_key(|r| r.0);
        for (at_ns, board, datagram) in records {
            w.write(&Record {
                at_ns,
                direction: Direction::In,
                board,
                datagram,
            })
            .unwrap();
        }
        w.finish().unwrap()
    }

    fn pipeline() -> Pipeline {
        Pipeline::new(Config::default(), Rig::default())
    }

    /// What `espion_server::replay` makes of the recording.
    fn replayed(bytes: &[u8]) -> Vec<TrackedFrame> {
        let mut frames = Vec::new();
        let mut p = pipeline();
        replay(&mut Reader::new(bytes).unwrap(), &mut p, false, |_, f| {
            frames.push(f.clone())
        })
        .unwrap();
        frames
    }

    #[test]
    fn stepping_frame_by_frame_gives_the_replays_frames() {
        let bytes = recording();
        let want = replayed(&bytes);
        assert!(want.len() >= 38, "{} frames", want.len());
        assert!(want.iter().any(|f| !f.set.complete));
        let mut s = Stepper::new(Reader::new(bytes.as_slice()).unwrap(), pipeline()).unwrap();
        let mut got = Vec::new();
        while let Some(f) = s.step_frame().unwrap() {
            // One frame per step, closed by a record already fed.
            assert!(f.set.closed_ns <= s.at_ns() || s.next_ns().is_none());
            got.push(f);
        }
        assert!(s.finished());
        assert_eq!(got, want);
        assert_eq!(s.step_frame().unwrap(), None);
    }

    #[test]
    fn advancing_in_time_gives_the_same_frames_and_stops_at_the_time() {
        let bytes = recording();
        let want = replayed(&bytes);
        let mut s = Stepper::new(Reader::new(bytes.as_slice()).unwrap(), pipeline()).unwrap();
        let mut got = Vec::new();
        let mut t = 0;
        while !s.finished() {
            t += 3_000_000;
            s.advance_to(t, &mut got).unwrap();
            assert!(s.at_ns() <= t);
            if let Some(next) = s.next_ns() {
                assert!(next > t, "record at {next} not fed by {t}");
            }
            assert!(
                s.next_ns().is_none() || got.iter().all(|f| f.set.closed_ns <= t),
                "a frame closed after {t}"
            );
        }
        assert_eq!(got, want);
        // The boards' figures as the replay left them.
        let mut p = pipeline();
        replay(
            &mut Reader::new(bytes.as_slice()).unwrap(),
            &mut p,
            false,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(s.pipeline().boards(), p.boards());
        assert_eq!(s.pipeline().health(), p.health());
        // The second board's frames 25 ms late every fifth frame missed their sets.
        assert!(s.pipeline().boards()[1].late >= 7);
    }

    #[test]
    fn stepping_back_gives_exactly_the_frame_before() {
        let bytes = recording();
        let want = replayed(&bytes);
        let mut s = Stepper::new(Reader::new(bytes.as_slice()).unwrap(), pipeline()).unwrap();
        for f in &want[..20] {
            assert_eq!(s.step_frame().unwrap().as_ref(), Some(f));
        }
        // Back from the 20th: from the start again, up to the 19th.
        s.rewind(Reader::new(bytes.as_slice()).unwrap()).unwrap();
        let mut out = Vec::new();
        assert!(s.seek(Target::Frame(19), None, &mut out).unwrap());
        assert_eq!(out, want[..19]);
        assert_eq!(s.frames(), 19);
        // Stepping on gives the frame stepped back from, then the rest.
        assert_eq!(s.step_frame().unwrap().as_ref(), Some(&want[19]));
        s.advance_to(u64::MAX, &mut out).unwrap();
        assert!(s.finished());
        assert_eq!(s.frames(), want.len() as u64);
        // Back from the end: the last frame but one.
        let n = want.len() as u64 - 1;
        assert!(s.behind(Target::Frame(n)));
        s.rewind(Reader::new(bytes.as_slice()).unwrap()).unwrap();
        out.clear();
        assert!(s.seek(Target::Frame(n), None, &mut out).unwrap());
        assert_eq!(out.last(), want.iter().rev().nth(1));
        assert!(!s.finished());
    }

    #[test]
    fn seeking_back_then_forward_in_slices_equals_straight_play() {
        let bytes = recording();
        let want = replayed(&bytes);
        let mut s = Stepper::new(Reader::new(bytes.as_slice()).unwrap(), pipeline()).unwrap();
        let mut out = Vec::new();
        s.advance_to(300_000_000, &mut out).unwrap();
        let back = Target::Time(250_000_000);
        assert!(s.behind(back));
        s.rewind(Reader::new(bytes.as_slice()).unwrap()).unwrap();
        out.clear();
        // A deadline already passed: one slice per call.
        let mut slices = 0;
        while !s.seek(back, Some(Instant::now()), &mut out).unwrap() {
            slices += 1;
        }
        assert!(slices >= 1);
        assert!(s.at_ns() <= 250_000_000);
        assert!(s.next_ns().is_some_and(|n| n > 250_000_000));
        // As far as the same time played straight.
        let mut straight =
            Stepper::new(Reader::new(bytes.as_slice()).unwrap(), pipeline()).unwrap();
        let mut played = Vec::new();
        straight.advance_to(250_000_000, &mut played).unwrap();
        assert_eq!(out, played);
        assert_eq!(s.frames(), played.len() as u64);
        // Then forward past the end.
        while !s
            .seek(Target::Time(u64::MAX), Some(Instant::now()), &mut out)
            .unwrap()
        {}
        assert!(s.finished());
        assert_eq!(out, want);
        straight.advance_to(u64::MAX, &mut played).unwrap();
        assert_eq!(s.pipeline().boards(), straight.pipeline().boards());
        assert_eq!(s.pipeline().health(), straight.pipeline().health());
    }

    #[test]
    fn the_clock_runs_at_its_speed_and_keeps_its_time_when_the_speed_changes() {
        let t0 = Instant::now();
        let mut c = Clock::new(1_000, 2.0, t0);
        assert_eq!(c.at(t0 + Duration::from_millis(500)), 1_000 + 1_000_000_000);
        let t1 = t0 + Duration::from_secs(1);
        c.set_speed(0.25, t1);
        assert_eq!(c.speed(), 0.25);
        assert_eq!(c.at(t1), 1_000 + 2_000_000_000);
        assert_eq!(c.at(t1 + Duration::from_secs(4)), 1_000 + 3_000_000_000);
        assert_eq!(c.until(1_000 + 2_500_000_000, t1), Duration::from_secs(2));
        assert_eq!(c.until(0, t1), Duration::ZERO);
        c.set(5, t1);
        assert_eq!(c.at(t1 + Duration::from_secs(4)), 5 + 1_000_000_000);
    }

    #[test]
    fn the_duration_is_the_last_incoming_records_arrival_even_when_cut_short() {
        /// The last incoming record's arrival, as `Reader` reads the recording.
        fn last_read(bytes: &[u8]) -> u64 {
            let mut r = Reader::new(bytes).unwrap();
            let mut last = 0;
            while let Some(rec) = r.next_record().unwrap() {
                if rec.direction == Direction::In {
                    last = rec.at_ns;
                }
            }
            last
        }
        let bytes = recording();
        let full = last_incoming_ns(BufReader::new(io::Cursor::new(&bytes))).unwrap();
        assert!(full > 40 * 8_333_333);
        assert_eq!(full, last_read(&bytes));
        let cut = &bytes[..bytes.len() - 5];
        let short = last_incoming_ns(BufReader::new(io::Cursor::new(cut))).unwrap();
        assert!(short < full);
        assert_eq!(short, last_read(cut));
    }
}
