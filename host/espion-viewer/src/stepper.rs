//! A recording replayed through the pipeline at the viewer's pace: up to a time (real-time
//! play), or one tracked frame at a time (paused and stepped).
//!
//! It feeds the pipeline exactly as `espion_server::replay::replay` does (each incoming record
//! at its arrival time, the pipeline polled at that time first, every set closed at the end),
//! so the frames are the same however the replay is paced.

use std::{
    collections::VecDeque,
    io::{self, Read},
};

use espion_server::{
    pipeline::{Pipeline, TrackedFrame},
    record::{Direction, Reader, Record},
};

pub struct Stepper<R: Read> {
    reader: Reader<R>,
    pipeline: Pipeline,
    /// The next incoming record, read ahead.
    next: Option<Record>,
    /// The end was reached and the last sets closed.
    ended: bool,
    /// Arrival time of the last record fed, ns since the recording's start.
    at_ns: u64,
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
            ready: VecDeque::new(),
            closed: Vec::new(),
        })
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

    /// Every record was fed and every frame handed out.
    pub fn finished(&self) -> bool {
        self.ended && self.ready.is_empty()
    }

    /// Feeds every record that arrived by `t_ns` (and at the end of the recording closes the
    /// last sets); every frame closed goes to `out`.
    pub fn advance_to(&mut self, t_ns: u64, out: &mut Vec<TrackedFrame>) -> io::Result<()> {
        while self.next.as_ref().is_some_and(|r| r.at_ns <= t_ns) {
            self.feed()?;
        }
        if self.next.is_none() {
            self.feed()?;
        }
        out.extend(self.ready.drain(..));
        Ok(())
    }

    /// The next frame to close, feeding records until one does; `None` at the end.
    pub fn step_frame(&mut self) -> io::Result<Option<TrackedFrame>> {
        while self.ready.is_empty() {
            if !self.feed()? {
                return Ok(None);
            }
        }
        Ok(self.ready.pop_front())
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
                    9_000_000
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
        // The second board's frames 9 ms late every fifth frame missed their sets.
        assert!(s.pipeline().boards()[1].late >= 7);
    }
}
