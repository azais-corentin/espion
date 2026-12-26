//! The tracking pipeline: datagrams in, tracked markers out.
//!
//! It is driven by events, `(arrival time on the host's clock, source address, datagram)`, and
//! by the passing of time ([`Pipeline::poll`]), so the live session, a replayed recording and
//! the simulation's datagram stream go through exactly the same code.
//!
//! A board is known by its MAC, learnt from its `State` (the answer to a poll); its frames
//! before that are counted and dropped. Its camera comes from the rig's calibration by MAC.
//! Frames without a [`FrameSync`](espion_proto::cam::FrameSync) (a board without PTP) cannot be
//! grouped and are not tracked; the board's newest blobs and its pictures ([`crate::video`]) are
//! there to be shown all the same.

use std::{collections::HashMap, net::SocketAddr, sync::Arc};

use espion_calib::{Mac, Rig};
use espion_proto::cam::{Blob, FrameBlobs, ImuState, Message, PtpState, Reply, State};

use crate::{
    ambient::Ambient,
    group::{BoardFrame, FrameSet, GroupStats, Grouper, Pushed},
    reconstruct::{self, Point, Reconstructor},
    track3d::{self, Marker, Tracker},
    video::{Picture, Spots, Video, VideoHealth},
};

/// How the pipeline runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Longest wait for a board's frame after its capture, ns. Each board's own wait
    /// ([`crate::group`]) is shorter while its frames arrive sooner.
    pub wait_max_ns: u64,
    /// A board that sent no frame for this long is not waited for, ns.
    pub silent_ns: u64,
    pub reconstruct: reconstruct::Params,
    pub track: track3d::Params,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            wait_max_ns: 18_000_000,
            silent_ns: 500_000_000,
            reconstruct: reconstruct::Params::default(),
            track: track3d::Params::default(),
        }
    }
}

/// One board's health.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BoardHealth {
    pub mac: Mac,
    pub addr: Option<SocketAddr>,
    /// The rig's calibration has its camera.
    pub calibrated: bool,
    /// Its last `State`.
    pub state: Option<State>,
    /// Frames received.
    pub frames: u64,
    /// Frames missing from the board's frame counter: those it had no time to find the blobs of
    /// (its `DetectState::frames_skipped`), and lost datagrams.
    pub lost: u64,
    /// Frames arrived after their set closed.
    pub late: u64,
    pub duplicate: u64,
    /// Frames on another timeline than the rig's: the board has not joined yet (not used).
    pub astray: u64,
    /// Frames taken while the board's clock was not locked (not used).
    pub unlocked: u64,
    /// Frames with the LEDs off (not used for markers).
    pub dark: u64,
    /// Frames whose blobs overflowed on the board.
    pub overflow: u64,
    /// Frames whose size is not the calibrated camera's (not used).
    pub size_mismatch: u64,
    /// Frames without a frame sync (no PTP; not used).
    pub unsynced: u64,
    /// Its last frame's transit above the smallest transit of any board in the clock map's
    /// window ([`crate::clock`]), ns.
    pub transit_ns: i64,
    /// Its blobs' reprojection error in the triangulated points, px, smoothed over ~1 s.
    pub reprojection_px: f64,
    /// The bump counter moved since its baseline (the pipeline's first sight of it, the last
    /// [`Pipeline::set_rig`] or [`Pipeline::clear_bump`]): the camera may have moved.
    pub bumped: bool,
    /// Ambient IR spots learnt from its dark frames.
    pub ambient: Ambient,
    /// Lit blobs masked as ambient.
    pub masked: u64,
    /// Its newest frame's blobs, grouped or not, while it sends.
    pub spots: Option<Arc<Spots>>,
    /// Its newest picture, while it sends any.
    pub picture: Option<Arc<Picture>>,
    pub video: VideoHealth,
    bumps0: Option<u32>,
    last_counter: Option<u32>,
    /// Arrival of its last frame, if that was on the rig's timeline: only such a board's next
    /// frame can be waited for.
    grouped_ns: Option<u64>,
}

impl BoardHealth {
    pub fn ptp(&self) -> Option<&PtpState> {
        self.state.as_ref().and_then(|s| s.ptp.as_ref())
    }

    pub fn imu(&self) -> Option<&ImuState> {
        self.state.as_ref().and_then(|s| s.imu.as_ref())
    }

    /// The bump counter now is the baseline: not bumped.
    fn rebaseline_bumps(&mut self) {
        let now = self.imu().map(|imu| imu.bumps);
        self.bumps0 = now;
        self.bumped = false;
    }
}

/// What the pipeline counted besides the boards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Health {
    pub group: GroupStats,
    /// Frames from an address whose board has not said its MAC yet.
    pub unknown: u64,
    /// Datagrams that did not decode.
    pub malformed: u64,
    /// Confirmed tracks ended.
    pub tracks_ended: u64,
}

/// One frame of output.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedFrame {
    /// The frames of the boards, as grouped.
    pub set: FrameSet,
    /// Network time of the frame (mid-exposure), ns: the earliest locked board's.
    pub t_ns: u64,
    /// From the frame's capture to its set's close, ns, network time placed on the host's
    /// clock by [`NetClock`](crate::clock::NetClock) (short by the smallest one-way transit, which stays unknown);
    /// `None` before the first frame of a locked board. From a live session: until
    /// [`Session::step`](crate::session::Session::step) hands it out.
    pub latency_ns: Option<i64>,
    /// The points reconstructed.
    pub points: Vec<Point>,
    /// The confirmed markers.
    pub markers: Vec<Marker>,
}

/// The pipeline.
pub struct Pipeline {
    config: Config,
    rig: Rig,
    boards: Vec<BoardHealth>,
    /// The boards' pictures, in the same numbering.
    videos: Vec<Video>,
    by_addr: HashMap<SocketAddr, usize>,
    grouper: Grouper,
    recon: Reconstructor,
    tracker: Tracker,
    health: Health,
    closed: Vec<FrameSet>,
}

impl Pipeline {
    pub fn new(config: Config, rig: Rig) -> Self {
        Self {
            grouper: Grouper::new(config.wait_max_ns),
            recon: Reconstructor::new(config.reconstruct.clone()),
            tracker: Tracker::new(config.track.clone()),
            config,
            rig,
            boards: Vec::new(),
            videos: Vec::new(),
            by_addr: HashMap::new(),
            health: Health::default(),
            closed: Vec::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn rig(&self) -> &Rig {
        &self.rig
    }

    /// A new calibration: every known board's camera is looked up again, and every board's
    /// bump counter is its new baseline (a knock before the calibration is in it).
    pub fn set_rig(&mut self, rig: Rig) {
        self.rig = rig;
        for (i, b) in self.boards.iter_mut().enumerate() {
            let cam = self.rig.camera(b.mac).cloned();
            b.calibrated = cam.is_some();
            self.recon.set_camera(i, cam);
            b.rebaseline_bumps();
        }
    }

    /// The operator checked the camera of the board with this MAC after a knock: its bump
    /// counter now is its new baseline. `false` when no board has that MAC.
    pub fn clear_bump(&mut self, mac: Mac) -> bool {
        let Some(i) = self.board(mac) else {
            return false;
        };
        self.boards[i].rebaseline_bumps();
        true
    }

    /// The boards, in the pipeline's numbering (order of first `State`).
    pub fn boards(&self) -> &[BoardHealth] {
        &self.boards
    }

    pub fn health(&self) -> Health {
        Health {
            group: self.grouper.stats(),
            tracks_ended: self.tracker.ended(),
            ..self.health
        }
    }

    /// The board with this MAC, if known.
    pub fn board(&self, mac: Mac) -> Option<usize> {
        self.boards.iter().position(|b| b.mac == mac)
    }

    /// The reconstruction's camera of a board.
    pub fn camera(&self, board: usize) -> Option<&espion_calib::Camera> {
        self.recon.camera(board)
    }

    /// A datagram from `from`, arrived at `at_ns` (host clock): the sets due by then close
    /// first, then the datagram is taken, then the sets it completed close; the frames closed go
    /// to `out`. Live, a replay and the simulation's event stream all feed the pipeline this
    /// way, with [`poll`](Self::poll) when time passes without a datagram. Neither may be given a
    /// time while a datagram that arrived before it is still to come.
    pub fn receive(
        &mut self,
        at_ns: u64,
        from: SocketAddr,
        datagram: &[u8],
        out: &mut Vec<TrackedFrame>,
    ) {
        self.poll(at_ns, out);
        self.ingest(at_ns, from, datagram);
        self.poll(at_ns, out);
    }

    fn ingest(&mut self, at_ns: u64, from: SocketAddr, datagram: &[u8]) {
        match Message::decode(datagram) {
            Ok(Message::Response(r)) => {
                if let Reply::State(s) = r.reply {
                    self.state(from, s);
                }
            }
            Ok(Message::Blobs(b)) => self.blobs(at_ns, from, &b),
            Ok(Message::Chunk(c)) => {
                if let Some(&i) = self.by_addr.get(&from) {
                    self.videos[i].chunk(at_ns, &c, datagram.len());
                    self.boards[i].picture = self.videos[i].picture().cloned();
                }
            }
            Ok(_) => {}
            Err(_) => self.health.malformed += 1,
        }
    }

    fn state(&mut self, from: SocketAddr, s: State) {
        let mac = Mac(s.mac);
        let i = match self.board(mac) {
            Some(i) => i,
            None => {
                let cam = self.rig.camera(mac).cloned();
                self.boards.push(BoardHealth {
                    mac,
                    calibrated: cam.is_some(),
                    ..BoardHealth::default()
                });
                self.videos.push(Video::default());
                let i = self.boards.len() - 1;
                self.recon.set_camera(i, cam);
                i
            }
        };
        let b = &mut self.boards[i];
        if let Some(old) = b.addr.filter(|a| *a != from) {
            self.by_addr.remove(&old);
        }
        b.addr = Some(from);
        self.by_addr.insert(from, i);
        if let Some(imu) = s.imu {
            match b.bumps0 {
                None => b.bumps0 = Some(imu.bumps),
                Some(n) if n != imu.bumps => b.bumped = true,
                Some(_) => {}
            }
        }
        b.state = Some(s);
    }

    fn blobs(&mut self, at_ns: u64, from: SocketAddr, f: &FrameBlobs<'_>) {
        let Some(&i) = self.by_addr.get(&from) else {
            self.health.unknown += 1;
            return;
        };
        let b = &mut self.boards[i];
        b.frames += 1;
        if let Some(last) = b.last_counter {
            let gap = f.frame.wrapping_sub(last);
            if (2..1 << 16).contains(&gap) {
                b.lost += u64::from(gap - 1);
            }
        }
        b.last_counter = Some(f.frame);
        if f.flags & FrameBlobs::OVERFLOW != 0 {
            b.overflow += 1;
        }
        self.videos[i].blobs(Spots {
            frame: f.frame,
            width: f.width,
            height: f.height,
            blobs: f.blobs().collect(),
            dark: f.flags & FrameBlobs::DARK != 0,
            at_ns,
        });
        b.spots = self.videos[i].spots().cloned();
        let Some(sync) = f.sync else {
            b.unsynced += 1;
            b.grouped_ns = None;
            return;
        };
        let dark = f.flags & FrameBlobs::DARK != 0;
        let blobs: Vec<Blob> = f.blobs().collect();
        let ambient = if dark {
            b.dark += 1;
            b.ambient.dark(sync.k, &blobs);
            Vec::new()
        } else {
            let m = b.ambient.mask(sync.k, &blobs);
            b.masked += m.iter().filter(|m| **m).count() as u64;
            m
        };
        if !sync.locked {
            b.unlocked += 1;
        }
        let size_ok = self
            .recon
            .camera(i)
            .is_none_or(|c| (c.intrinsics.width, c.intrinsics.height) == (f.width, f.height));
        if !size_ok {
            b.size_mismatch += 1;
        }
        // The board queued the datagram `queued_us` after the frame's end (its last rows read
        // out): what is left of the arrival is the network's transit.
        let end_ns = b.state.as_ref().map_or(0, frame_end_ns);
        let sent_ns = sync.capture_ns + end_ns + u64::from(f.timing.queued_us) * 1_000;
        let frame = BoardFrame {
            board: i,
            k: sync.k,
            capture_ns: sync.capture_ns,
            locked: sync.locked && size_ok,
            dark,
            overflow: f.flags & FrameBlobs::OVERFLOW != 0,
            blobs,
            ambient,
            arrival_ns: at_ns,
        };
        let pushed = self.grouper.push(frame, sent_ns);
        let b = &mut self.boards[i];
        match pushed {
            Pushed::Added => {}
            Pushed::Late => b.late += 1,
            Pushed::Duplicate => b.duplicate += 1,
            Pushed::Astray => b.astray += 1,
            Pushed::Restarted => self.tracker.restart(),
        }
        b.grouped_ns = (pushed != Pushed::Astray).then_some(at_ns);
        let clock = self.grouper.clock();
        if pushed != Pushed::Astray {
            b.transit_ns = clock.host_ns(sent_ns).map_or(0, |h| at_ns as i64 - h);
        }
        let silent = self.config.silent_ns;
        self.grouper.set_expected(
            self.boards
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    b.grouped_ns
                        .is_some_and(|t| at_ns.saturating_sub(t) < silent)
                })
                .map(|(i, _)| i),
        );
    }

    /// When the pipeline next needs [`poll`](Self::poll) without a datagram (host clock ns).
    pub fn deadline(&self) -> Option<u64> {
        self.grouper.deadline()
    }

    /// The frames that close by `now_ns`, reconstructed and tracked, into `out`.
    pub fn poll(&mut self, now_ns: u64, out: &mut Vec<TrackedFrame>) {
        for (v, b) in self.videos.iter_mut().zip(&mut self.boards) {
            v.tick(now_ns);
            if v.picture().is_none() {
                b.picture = None;
            }
            if v.spots().is_none() {
                b.spots = None;
            }
            b.video = v.health();
        }
        self.closed.clear();
        self.grouper.poll(now_ns, &mut self.closed);
        let clock = self.grouper.clock();
        for set in self.closed.drain(..) {
            let t_ns = set
                .frames
                .iter()
                .filter(|f| f.locked)
                .map(|f| f.capture_ns)
                .min()
                .unwrap_or_else(|| set.frames.iter().map(|f| f.capture_ns).min().unwrap_or(0));
            let predictions = self.tracker.predict(t_ns);
            let points = self.recon.reconstruct(&set, &predictions);
            for p in &points {
                for (v, r) in p.views.iter().zip(&p.residuals) {
                    let h = &mut self.boards[v.board].reprojection_px;
                    *h += (r - *h) / 120.0;
                }
            }
            let markers = self.tracker.update(t_ns, &points);
            out.push(TrackedFrame {
                latency_ns: clock.host_ns(t_ns).map(|h| set.closed_ns as i64 - h),
                set,
                t_ns,
                points,
                markers,
            });
        }
    }
}

/// From the middle of a frame's exposure to its end (the last rows read out) in the board's
/// mode, ns: half the exposure, then the window's rows at one line period each. On the board
/// the frame's end is the last strip's DMA block end, as near as it bounds it.
fn frame_end_ns(s: &State) -> u64 {
    let line = u64::from(s.mode.line_ns);
    u64::from(s.camera.exposure_lines) * line / 2 + u64::from(s.camera.height) * line
}
