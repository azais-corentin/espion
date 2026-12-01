//! The live session: one UDP socket talking to every board, the pipeline fed with what they
//! send, optionally every datagram recorded.
//!
//! Per board, one request in flight at a time, repeated with the same number every 200 ms
//! until answered (`docs/protocol.md`, "Transport"); a `Poll` every 250 ms keeps the board
//! sending and refreshes its state. Each answer's state is checked against what tracking
//! needs, and one change is made at a time until it holds: frames off (blobs only), the mode
//! the rig's calibration has for the board (else 640 × 400 binned) at 120 Hz with the board's
//! exposure and gain kept, detection on. A refused change stops the set-up of that board and
//! is reported, as is a board speaking another protocol version.

use std::{
    collections::VecDeque,
    fs::File,
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

use espion_proto::{
    Error as ProtoError,
    cam::{
        CamError, CameraSettings, DetectSettings, Format, MAX_DATAGRAM, Message, Op, Readout,
        Reply, Request, State, StreamSettings,
    },
};

use crate::{
    pipeline::{Pipeline, TrackedFrame},
    record::{Direction, Record, Writer},
};

/// The frame rate the boards run at, mHz (`T(k)`'s 120 Hz).
const RATE_MHZ: u32 = 120_000;

/// Poll period.
const POLL: Duration = Duration::from_millis(250);
/// Repeat period of an unanswered request.
const REPEAT: Duration = Duration::from_millis(200);
/// Longest wait in one [`Session::step`].
const STEP_MAX: Duration = Duration::from_millis(10);

struct Link {
    addr: SocketAddr,
    seq: u32,
    in_flight: Option<(Op, Instant)>,
    queue: VecDeque<Op>,
    last_poll: Option<Instant>,
    status: LinkStatus,
}

/// What the session knows of one board's link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkStatus {
    /// The board answered at least once.
    pub answered: bool,
    /// The board runs as tracking needs (frames off, the mode, detection on).
    pub ready: bool,
    /// The board refused a change of the set-up: the set-up stopped there.
    pub refused: Option<CamError>,
    /// The board speaks this other protocol version.
    pub version: Option<u8>,
}

/// A live session with a set of boards.
pub struct Session {
    socket: UdpSocket,
    links: Vec<Link>,
    pipeline: Pipeline,
    record: Option<Writer<File>>,
    start: Instant,
    buf: Vec<u8>,
    closed: Vec<TrackedFrame>,
}

impl Session {
    /// A session with the boards at `boards`, whose datagrams feed `pipeline`, recorded into
    /// `record` if given (its header written).
    pub fn new(
        boards: &[SocketAddr],
        pipeline: Pipeline,
        record: Option<Writer<File>>,
    ) -> io::Result<Self> {
        let bind: SocketAddr = if boards.iter().all(|b| b.ip().is_loopback()) {
            "[::1]:0".parse().expect("an address")
        } else {
            "[::]:0".parse().expect("an address")
        };
        let socket = UdpSocket::bind(bind)?;
        let links = boards
            .iter()
            .map(|&addr| Link {
                addr,
                seq: 1,
                in_flight: None,
                queue: VecDeque::from([Op::GetState]),
                last_poll: None,
                status: LinkStatus::default(),
            })
            .collect();
        Ok(Self {
            socket,
            links,
            pipeline,
            record,
            start: Instant::now(),
            buf: vec![0; 65_536],
            closed: Vec::new(),
        })
    }

    pub fn pipeline(&self) -> &Pipeline {
        &self.pipeline
    }

    pub fn pipeline_mut(&mut self) -> &mut Pipeline {
        &mut self.pipeline
    }

    /// Host clock: ns since the session started.
    pub fn now_ns(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    /// Each board's link, in the order the session was given them.
    pub fn links(&self) -> impl Iterator<Item = (SocketAddr, LinkStatus)> + '_ {
        self.links.iter().map(|l| (l.addr, l.status))
    }

    /// Queues a request for the board at `addr`.
    pub fn request(&mut self, addr: SocketAddr, op: Op) {
        if let Some(l) = self.links.iter_mut().find(|l| l.addr == addr) {
            l.queue.push_back(op);
        }
    }

    /// Sends what is due, waits a little for datagrams and handles them; the frames that
    /// closed go to `out`.
    pub fn step(&mut self, out: &mut Vec<TrackedFrame>) -> io::Result<()> {
        let now = Instant::now();
        for i in 0..self.links.len() {
            self.send_due(i, now)?;
        }
        let deadline = self
            .pipeline
            .deadline()
            .map(|d| Duration::from_nanos(d.saturating_sub(self.now_ns())))
            .unwrap_or(STEP_MAX)
            .clamp(Duration::from_micros(100), STEP_MAX);
        self.socket.set_read_timeout(Some(deadline))?;
        loop {
            match self.socket.recv_from(&mut self.buf) {
                Ok((n, from)) => {
                    let at = self.now_ns();
                    self.handle(at, from, n)?;
                    self.socket.set_nonblocking(true)?;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                // An ICMP unreachable from a board that is not there yet.
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => break,
                Err(e) => return Err(e),
            }
        }
        self.socket.set_nonblocking(false)?;
        let now = self.now_ns();
        self.pipeline.poll(now, &mut self.closed);
        out.append(&mut self.closed);
        Ok(())
    }

    fn handle(&mut self, at: u64, from: SocketAddr, n: usize) -> io::Result<()> {
        let datagram = &self.buf[..n];
        if let Some(w) = &mut self.record {
            w.write(&Record {
                at_ns: at,
                direction: Direction::In,
                board: from,
                datagram: datagram.to_vec(),
            })?;
        }
        let msg = Message::decode(datagram);
        if let Err(ProtoError::Version(v)) = msg
            && let Some(l) = self.links.iter_mut().find(|l| l.addr == from)
            && l.status.version != Some(v)
        {
            l.status.version = Some(v);
            tracing::warn!(
                "{from} speaks protocol {v}, this host {}",
                espion_proto::VERSION
            );
        }
        if let Ok(Message::Response(r)) = msg
            && let Some(i) = self.links.iter().position(|l| l.addr == from)
            && self.links[i].in_flight.is_some()
            && r.seq == self.links[i].seq
        {
            let l = &mut self.links[i];
            l.in_flight = None;
            l.seq = l.seq.wrapping_add(1);
            l.status.answered = true;
            match r.reply {
                Reply::State(s) => {
                    let next = set_up(&s, self.pipeline.rig().camera(espion_calib::Mac(s.mac)));
                    let l = &mut self.links[i];
                    l.status.ready = next.is_none();
                    if let Some(op) = next
                        && l.status.refused.is_none()
                        && l.queue.is_empty()
                    {
                        l.queue.push_back(op);
                    }
                }
                Reply::Error(e) => {
                    tracing::warn!("{from} refused a change: {e:?}");
                    l.status.refused = Some(e);
                }
            }
        }
        self.pipeline
            .receive(at, from, &self.buf[..n], &mut self.closed);
        Ok(())
    }

    fn send_due(&mut self, i: usize, now: Instant) -> io::Result<()> {
        let l = &mut self.links[i];
        let op = match l.in_flight {
            Some((op, sent)) if now.duration_since(sent) >= REPEAT => op,
            Some(_) => return Ok(()),
            None => match l.queue.pop_front() {
                Some(op) => op,
                None if l.last_poll.is_none_or(|p| now.duration_since(p) >= POLL) => {
                    l.last_poll = Some(now);
                    Op::Poll
                }
                None => return Ok(()),
            },
        };
        l.in_flight = Some((op, now));
        let addr = l.addr;
        let msg = Message::Request(Request { seq: l.seq, op });
        let mut buf = [0u8; MAX_DATAGRAM];
        let bytes = msg
            .encode(&mut buf)
            .map_err(|e| io::Error::other(format!("encoding a request: {e:?}")))?;
        match self.socket.send_to(bytes, addr) {
            Ok(_) => {}
            // A board not there yet: try again at the next repeat.
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
            Err(e) => return Err(e),
        }
        if let Some(w) = &mut self.record {
            w.write(&Record {
                at_ns: self.start.elapsed().as_nanos() as u64,
                direction: Direction::Out,
                board: addr,
                datagram: bytes.to_vec(),
            })?;
        }
        Ok(())
    }

    /// Flushes the recording.
    pub fn finish(self) -> io::Result<()> {
        if let Some(w) = self.record {
            w.finish()?;
        }
        Ok(())
    }
}

/// The next change board state `s` needs for tracking, if any: frames off, then the mode
/// (`camera`'s window if calibrated, else 640 × 400 binned; RAW8 at 120 Hz), then detection
/// on.
fn set_up(s: &State, camera: Option<&espion_calib::Camera>) -> Option<Op> {
    if s.stream.enabled {
        return Some(Op::SetStream(StreamSettings {
            enabled: false,
            ..s.stream
        }));
    }
    let (width, height) = camera.map_or((640, 400), |c| (c.intrinsics.width, c.intrinsics.height));
    // The OV9281's full window is 1280 × 800: a half-size window is binned.
    let readout = if width <= 640 && height <= 400 {
        Readout::Binned
    } else {
        Readout::Crop
    };
    // A state's origin is the one applied, so it is not compared: centred is asked for.
    let c = &s.camera;
    let mode_ok = (c.format, c.width, c.height, c.readout)
        == (Format::Raw8, width, height, readout)
        && c.rate_mhz.abs_diff(RATE_MHZ) <= 500;
    if !mode_ok {
        return Some(Op::SetCamera(CameraSettings {
            format: Format::Raw8,
            width,
            height,
            readout,
            origin: None,
            rate_mhz: RATE_MHZ,
            tolerance_mhz: 500,
            ..s.camera
        }));
    }
    if !s.detect.settings.enabled {
        return Some(Op::SetDetect(DetectSettings {
            enabled: true,
            ..s.detect.settings
        }));
    }
    None
}
