//! The live session: one UDP socket talking to every board, the pipeline fed with what they
//! send, optionally every datagram recorded.
//!
//! Per board, one request in flight at a time, repeated with the same number every 200 ms
//! until answered (`docs/protocol.md`, "Transport"); a `Poll` every 250 ms keeps the board
//! sending and refreshes its state. Each answer's state is checked against what tracking
//! needs, and one change is made at a time until it holds: frames off (blobs only; or on, see
//! below), the mode the rig's calibration has for the board (else 640 × 400 binned) at 120 Hz,
//! automatic exposure, detection on. A refused change stops the set-up of that board and is
//! reported, as is a board speaking another protocol version.
//!
//! With [`Session::set_video`] the boards also send their [`Pictures`]. They share this
//! computer's link, and a board's automatic quality sees its own port only, so the session gives
//! every board the same share of the link ([`share_kbps`]) as its bandwidth limit, which the
//! board itself keeps: a board with a detailed or noisy picture lowers its quality instead of
//! taking the others' bandwidth. The shares follow the number of boards answering.
//!
//! With [`Session::set_room_light`] too, the boards are exposed for the picture instead of the
//! markers: a board's own automatic exposure stops at the LED pulse's length, which leaves a room
//! black. [`Session::finish`] gives the boards their automatic exposure back.
//!
//! [`Session::set_leds`] lights the boards' IR LEDs with their frames. A board turns them off by
//! itself when nobody asks any more; [`Session::finish`] does at once.
//!
//! A datagram counts, and is recorded, with the time the kernel received it, and a frame set closes
//! only once every datagram that arrived in its time was handled. So a session held up for a moment
//! (a computer busy with something else) loses no frames, only time.

use std::{
    collections::VecDeque,
    io,
    net::SocketAddr,
    os::fd::AsFd,
    time::{Duration, Instant},
};

use espion_proto::{
    Error as ProtoError,
    cam::{
        AUTO_EXPOSURE_TARGET, CamError, CameraSettings, DetectSettings, Encoding, Exposure, Format,
        LedSettings, MAX_DATAGRAM, Message, Op, Readout, Reply, Request, State, StreamSettings,
        auto_exposure, auto_exposure_cap, led_exposure_min,
    },
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};

use crate::{
    link::addr,
    pipeline::{Pipeline, TrackedFrame},
    record::{Direction, Record, Recorder},
    socket::Socket,
    video,
};

/// The frame rate the boards run at, mHz (`T(k)`'s 120 Hz).
const RATE_MHZ: u32 = 120_000;

/// Poll period.
const POLL: Duration = Duration::from_millis(250);
/// Repeat period of an unanswered request.
const REPEAT: Duration = Duration::from_millis(200);
/// Longest wait in one [`Session::step`].
const STEP_MAX: Duration = Duration::from_millis(10);
/// Longest one [`Session::step`] handles datagrams before it sends what is due: far more than the
/// backlog of a stall takes.
const HANDLE_MAX: Duration = Duration::from_millis(50);
/// A board that did not answer for this long is not sending: its share goes to the others.
const GONE: Duration = Duration::from_secs(3);
/// Longest wait for the boards to turn their LEDs off and take their own exposure back at the end.
const RESTORE: Duration = Duration::from_millis(500);
/// Receive buffer of the socket: the boards' pictures arrive in bursts.
const RECEIVE_BUFFER: usize = 4 << 20;

/// What pictures the boards send besides their blobs, always at most their share of the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pictures {
    #[default]
    None,
    /// To be looked at: JPEG, 60 a second at most.
    Live,
    /// Every frame, as JPEG good enough to detect its blobs again: at quality 95 a marker's centre
    /// moves by 0.01 px (simulated spots), less than the sensor's noise moves it. A board whose
    /// pictures don't fit its share lowers the quality or skips some.
    Every,
    /// The exact pixels, of as many frames as fit: about 13 a second at 640 × 400 in 28 Mbit/s.
    Exact,
}

impl Pictures {
    /// What a board is asked for, within `max_kbps`; its settings now are `now`.
    fn settings(self, now: StreamSettings, max_kbps: u32) -> StreamSettings {
        let jpeg = StreamSettings {
            enabled: true,
            encoding: Encoding::Jpeg,
            max_fps: 0,
            jpeg_quality: 95,
            auto_quality: true,
            max_kbps,
        };
        match self {
            Self::None => StreamSettings {
                enabled: false,
                ..now
            },
            Self::Live => StreamSettings {
                max_fps: 60,
                jpeg_quality: 90,
                ..jpeg
            },
            Self::Every => jpeg,
            Self::Exact => StreamSettings {
                encoding: Encoding::Raw8,
                ..jpeg
            },
        }
    }
}

/// The link's speed where the system does not say, and a board's own port, kbit/s.
const FAST_ETHERNET_KBPS: u32 = 100_000;
/// The brightness ([`video::level`]) a picture of the room is exposed for. Halfway: a bright wall
/// near white is noise around the detector's threshold, thousands of specks that cost the board its
/// blobs and some of its frames.
const ROOM_LEVEL: u8 = 130;
/// Kept free per board for its blobs (at most about 1.5 Mbit/s at 120 Hz), its states, its log
/// and an update, kbit/s.
const RESERVE_KBPS: u32 = 2_000;

/// The bandwidth each of `boards` boards may use for its pictures on a link of `link_kbps`
/// they share, kbit/s on the wire: an equal part of 90 % of the link, less [`RESERVE_KBPS`];
/// never more than its own 100 Mbit/s port gives alone.
pub fn share_kbps(link_kbps: u32, boards: usize) -> u32 {
    let boards = u32::try_from(boards.max(1)).unwrap_or(u32::MAX);
    let part = (link_kbps / 10 * 9 / boards).min(FAST_ETHERNET_KBPS / 10 * 9);
    // Never 0, which means no limit.
    part.saturating_sub(RESERVE_KBPS).max(500)
}

struct Link {
    addr: SocketAddr,
    seq: u32,
    in_flight: Option<(Op, Instant)>,
    queue: VecDeque<Op>,
    last_poll: Option<Instant>,
    /// When it last answered.
    last_answer: Option<Instant>,
    /// Its exposure may be set for the room's light, by this session or one before it.
    exposed: bool,
    /// Its LEDs were on, or asked for, when it last answered.
    lit: bool,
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
    socket: Socket,
    links: Vec<Link>,
    pipeline: Pipeline,
    /// The recording, and when it started (this session's clock, ns).
    record: Option<(Recorder, u64)>,
    buf: Vec<u8>,
    closed: Vec<TrackedFrame>,
    video: Pictures,
    room_light: bool,
    leds: bool,
    /// A decoded picture, reused.
    pixels: Vec<u8>,
}

impl Session {
    /// A session with the boards at `boards`, whose datagrams feed `pipeline`, recorded into
    /// `record` if given.
    pub fn new(
        boards: &[SocketAddr],
        pipeline: Pipeline,
        record: Option<Recorder>,
    ) -> io::Result<Self> {
        let bind: SocketAddr = if boards.iter().all(|b| b.ip().is_loopback()) {
            "[::1]:0".parse().expect("an address")
        } else {
            "[::]:0".parse().expect("an address")
        };
        let socket = Socket::bind(bind, RECEIVE_BUFFER)?;
        let links = boards
            .iter()
            .map(|&addr| Link {
                addr,
                seq: 1,
                in_flight: None,
                queue: VecDeque::from([Op::GetState]),
                last_poll: None,
                last_answer: None,
                exposed: true,
                lit: false,
                status: LinkStatus::default(),
            })
            .collect();
        Ok(Self {
            socket,
            links,
            pipeline,
            record: record.map(|r| (r, 0)),
            buf: vec![0; 65_536],
            closed: Vec::new(),
            video: Pictures::None,
            room_light: false,
            leds: false,
            pixels: Vec::new(),
        })
    }

    pub fn pipeline(&self) -> &Pipeline {
        &self.pipeline
    }

    pub fn pipeline_mut(&mut self) -> &mut Pipeline {
        &mut self.pipeline
    }

    /// What pictures the boards send (none at first). Each board follows at its next answer.
    pub fn set_video(&mut self, pictures: Pictures) {
        self.video = pictures;
    }

    /// Records every datagram from now on, pictures included, in place of a recording that ran.
    pub fn record(&mut self, r: Recorder) {
        self.record = Some((r, self.now_ns()));
    }

    /// The recording that runs.
    pub fn recorder(&self) -> Option<&Recorder> {
        self.record.as_ref().map(|(r, _)| r)
    }

    /// Ends the recording and hands it over, to be finished.
    pub fn stop_recording(&mut self) -> Option<Recorder> {
        self.record.take().map(|(r, _)| r)
    }

    /// Whether the boards are exposed for the room's light while they send pictures (off at
    /// first): a longer exposure and more gain than the markers are found best with.
    pub fn set_room_light(&mut self, on: bool) {
        self.room_light = on;
    }

    /// Whether the boards light their frames with their IR LEDs (off at first). Each board follows
    /// at its next answer.
    pub fn set_leds(&mut self, on: bool) {
        self.leds = on;
    }

    /// The boards that answered lately and are reached through the same interface as the board
    /// at `addr`, itself included.
    fn sharing(&self, addr: SocketAddr) -> usize {
        let scope = |a: SocketAddr| match a {
            SocketAddr::V6(a) => a.scope_id(),
            SocketAddr::V4(_) => 0,
        };
        self.links
            .iter()
            .filter(|l| {
                l.addr == addr
                    || scope(l.addr) == scope(addr)
                        && l.last_answer.is_some_and(|t| t.elapsed() < GONE)
            })
            .count()
    }

    /// Host clock: ns since the session started.
    pub fn now_ns(&self) -> u64 {
        self.socket.now_ns()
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
    /// closed go to `out`, their latency counted until now.
    pub fn step(&mut self, out: &mut Vec<TrackedFrame>) -> io::Result<()> {
        let now = Instant::now();
        for i in 0..self.links.len() {
            self.send_due(i, now)?;
        }
        let longest = self.pipeline.deadline().map_or(STEP_MAX, |d| {
            Duration::from_nanos(d.saturating_sub(self.now_ns())).min(STEP_MAX)
        });
        wait(&self.socket, longest)?;
        let end = Instant::now() + HANDLE_MAX;
        while let Some(r) = self.socket.receive(&mut self.buf)? {
            self.handle(r.at_ns, r.from, r.len)?;
            if Instant::now() >= end {
                break;
            }
        }
        // Not the time now: what arrived since may still be in the socket.
        self.pipeline
            .poll(self.socket.handled_ns(), &mut self.closed);
        let now = self.now_ns();
        for f in &mut self.closed {
            let since = now.saturating_sub(f.set.closed_ns) as i64;
            f.latency_ns = f.latency_ns.map(|l| l + since);
        }
        out.append(&mut self.closed);
        Ok(())
    }

    fn handle(&mut self, at: u64, from: SocketAddr, n: usize) -> io::Result<()> {
        let datagram = &self.buf[..n];
        let msg = Message::decode(datagram);
        // What waited in the socket when the recording started is not in it.
        if let Some((w, since)) = &mut self.record
            && let Some(at_ns) = at.checked_sub(*since)
        {
            w.write(Record {
                at_ns,
                direction: Direction::In,
                board: from,
                datagram: datagram.to_vec(),
            });
        }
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
            let polled = matches!(l.in_flight.take(), Some((Op::Poll, _)));
            l.seq = l.seq.wrapping_add(1);
            l.status.answered = true;
            l.last_answer = Some(Instant::now());
            match r.reply {
                Reply::State(s) => {
                    let link = addr::link_mbps(from)
                        .map_or(FAST_ETHERNET_KBPS, |m| m.saturating_mul(1000));
                    let share = share_kbps(link, self.sharing(from));
                    let stream = self.video.settings(s.stream, share);
                    let mac = espion_calib::Mac(s.mac);
                    let next = set_up(&s, self.pipeline.rig().camera(mac), stream);
                    self.links[i].status.ready = next.is_none();
                    self.links[i].lit = s.leds.is_some_and(|l| l.settings.enabled);
                    let next = next.or_else(|| set_leds(&s, self.leds));
                    // The exposure once the mode holds. For the room's light on a poll's answer
                    // only: the newest picture is then taken with the exposure `s` says.
                    let next = match next {
                        None if polled || !self.room_light => self.expose(i, &s),
                        next => next,
                    };
                    let l = &mut self.links[i];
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

    /// The next change of the exposure of link `i`'s board, whose state is `s`.
    fn expose(&mut self, i: usize, s: &State) -> Option<Op> {
        let l = &mut self.links[i];
        if self.video == Pictures::None || !self.room_light {
            let back = l.exposed && !s.camera.auto_exposure;
            l.exposed = back;
            return back.then_some(Op::SetCamera(CameraSettings {
                auto_exposure: true,
                ..s.camera
            }));
        }
        let b = self.pipeline.board(espion_calib::Mac(s.mac))?;
        let p = self.pipeline.boards()[b].picture.as_ref()?;
        if p.generation != s.generation {
            return None;
        }
        if let Err(e) = p.pixels(&mut self.pixels) {
            tracing::warn!("{}: picture {}: {e}", l.addr, p.frame);
            return None;
        }
        // The board's own rule, on the picture's brightness (its target standing for
        // [`ROOM_LEVEL`]; only a saturated picture is 255) and with the mode's whole exposure.
        let now = Exposure {
            lines: s.camera.exposure_lines,
            gain_sixteenths: s.camera.gain_sixteenths,
        };
        let level = match video::level(&self.pixels) {
            u8::MAX => u8::MAX,
            l => (u32::from(l) * u32::from(AUTO_EXPOSURE_TARGET) / u32::from(ROOM_LEVEL)).min(254)
                as u8,
        };
        let mut to = auto_exposure(now, Some(level), s.mode.max_exposure_lines);
        if s.leds.is_some_and(|l| l.settings.enabled) {
            to = to.lit(led_exposure_min(s.mode.line_ns).min(s.mode.max_exposure_lines));
        }
        if to == now && !s.camera.auto_exposure {
            return None;
        }
        l.exposed = true;
        Some(Op::SetCamera(CameraSettings {
            exposure_lines: to.lines,
            gain_sixteenths: to.gain_sixteenths,
            auto_exposure: false,
            ..s.camera
        }))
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
            // A board not there yet, or no room to send: try again at the next repeat.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return Err(e),
        }
        let at = self.now_ns();
        if let Some((w, since)) = &mut self.record {
            w.write(Record {
                at_ns: at.saturating_sub(*since),
                direction: Direction::Out,
                board: addr,
                datagram: bytes.to_vec(),
            });
        }
        Ok(())
    }

    /// Turns the boards' LEDs off, gives them the exposure back that
    /// [`set_room_light`](Self::set_room_light) took, and finishes the recording.
    pub fn finish(mut self) -> io::Result<()> {
        self.room_light = false;
        self.leds = false;
        let end = Instant::now() + RESTORE;
        let mut out = Vec::new();
        while self.links.iter().any(|l| l.exposed || l.lit) && Instant::now() < end {
            self.step(&mut out)?;
            out.clear();
        }
        if let Some((w, _)) = self.record {
            let left_out = w.finish()?.left_out;
            if left_out > 0 {
                tracing::warn!("the disk fell behind: {left_out} datagrams are not recorded");
            }
        }
        Ok(())
    }
}

/// Waits until a datagram is there, for `longest` at most. A socket's own receive timeout runs in
/// the kernel's ticks and came 1.5 to 3.7 ms late (1000 ticks a second), which a frame set
/// missing a board would close late by.
fn wait(socket: &impl AsFd, longest: Duration) -> io::Result<()> {
    let longest = Timespec::try_from(longest).map_err(io::Error::other)?;
    match poll(&mut [PollFd::new(socket, PollFlags::IN)], Some(&longest)) {
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The next change board state `s` needs for tracking, if any: its pictures as `stream` says, then the mode (`camera`'s window if calibrated, else 640 × 400
/// binned; RAW8 at 120 Hz), then detection on.
fn set_up(s: &State, camera: Option<&espion_calib::Camera>, stream: StreamSettings) -> Option<Op> {
    if s.stream != stream {
        return Some(Op::SetStream(stream));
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
            // A window triggered by the rig's schedule allows a much shorter one than the mode
            // before may have had, and a longer one would be refused.
            exposure_lines: s
                .camera
                .exposure_lines
                .min(auto_exposure_cap(s.mode.line_ns, s.mode.max_exposure_lines)),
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

/// The change that turns the LEDs of the board with state `s` on or off, if it has any and they are
/// not so already. One that stopped them after a fault keeps them off: they stay asked for.
fn set_leds(s: &State, on: bool) -> Option<Op> {
    s.leds
        .is_some_and(|l| l.settings.enabled != on)
        .then_some(Op::SetLeds(LedSettings { enabled: on }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boards_share_the_link_equally_with_room_left() {
        assert_eq!(share_kbps(100_000, 1), 88_000);
        assert_eq!(share_kbps(100_000, 3), 28_000);
        for n in 1..=40 {
            let all = n as u32 * (share_kbps(100_000, n) + RESERVE_KBPS);
            assert!(all <= 100_000, "{n} boards: {all} kbit/s");
        }
        // A fast link: each board's own port is the limit.
        assert_eq!(share_kbps(1_000_000, 3), 88_000);
        // Never 0, which would be no limit.
        assert!(share_kbps(10_000, 100) > 0);
    }
}
