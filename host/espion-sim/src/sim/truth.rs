//! The ground truth of a run: the true rig (and its bumps), the PTP domain's events, the
//! host clock, and per frame `k` every marker's true position with its identity, each
//! board's true exposure time and what it truly saw. Serde-serializable; never on the wire.
//!
//! The truth sidecar file ([`TruthWriter`], [`read_truth`]), little-endian:
//!
//! - the magic `ESTRUTH\0` (8 bytes), then the format version ([`TRUTH_VERSION`], `u32`);
//! - records, each a `u32` length and a postcard body: first the header (configuration, true
//!   rig, wand floor pose, host clock), then one per frame ([`TruthFrame`]) in `k` order, then
//!   last the events (bumps, PTP), which are only known at the end.

use std::io::{self, Read, Write};

use espion_calib::{Camera, Intrinsics, Mac, Rig};
use nalgebra::{Isometry3, Quaternion, Translation3, UnitQuaternion};
use serde::{Deserialize, Serialize};

use super::{config::Config, ptp::PtpEvent, rig::SimCamera, scene::MarkerId, scene::WandPhase};

/// A pose (world from body): unit quaternion `[w, x, y, z]` and position, m.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pose {
    pub rotation: [f64; 4],
    pub position: [f64; 3],
}

impl From<Isometry3<f64>> for Pose {
    fn from(p: Isometry3<f64>) -> Self {
        let q = p.rotation.quaternion();
        let t = p.translation.vector;
        Self {
            rotation: [q.w, q.i, q.j, q.k],
            position: [t.x, t.y, t.z],
        }
    }
}

impl From<Pose> for Isometry3<f64> {
    fn from(p: Pose) -> Self {
        let [w, x, y, z] = p.rotation;
        Isometry3::from_parts(
            Translation3::new(p.position[0], p.position[1], p.position[2]),
            UnitQuaternion::from_quaternion(Quaternion::new(w, x, y, z)),
        )
    }
}

/// A camera's true calibration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrueCamera {
    pub mac: Mac,
    /// In the streamed window.
    pub intrinsics: Intrinsics,
    /// At full resolution.
    pub full: Intrinsics,
    pub pose: Pose,
}

impl TrueCamera {
    pub fn of(c: &SimCamera) -> Self {
        Self {
            mac: c.camera.mac,
            intrinsics: c.camera.intrinsics,
            full: c.full,
            pose: c.camera.pose.into(),
        }
    }

    /// The camera in the streamed window.
    pub fn camera(&self) -> Camera {
        Camera {
            mac: self.mac,
            intrinsics: self.intrinsics,
            pose: self.pose.into(),
        }
    }
}

/// A camera knocked out of place.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BumpEvent {
    /// True time, s (applied from the first frame at or after it).
    pub at_s: f64,
    pub board: usize,
    /// The camera's pose after it.
    pub pose: Pose,
}

/// The host's clock against true time: `host_ns = epoch_ns + t_ns · (1 + ppm · 10⁻⁶)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HostClock {
    pub epoch_ns: u64,
    pub ppm: f64,
}

impl HostClock {
    /// The host's time at true time `t_ns`.
    pub fn host_ns(&self, t_ns: f64) -> u64 {
        (self.epoch_ns as f64 + t_ns * (1.0 + self.ppm * 1e-6)).round() as u64
    }

    /// The true time at host time `host_ns`, ns.
    pub fn true_ns(&self, host_ns: u64) -> f64 {
        (host_ns as f64 - self.epoch_ns as f64) / (1.0 + self.ppm * 1e-6)
    }
}

/// A marker's true centre.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrueMarker {
    pub id: MarkerId,
    /// m, world.
    pub position: [f64; 3],
}

/// A marker a board's camera could see (in front, in the window, not occluded); `blob` says
/// whether a blob carries it (not when too dim, or dropped by the area filter or the
/// 63-blob limit).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub marker: MarkerId,
    /// Its true centre on the window, px (before the blob's noise).
    pub pixel: [f64; 2],
    /// The blob it went into: its index in this board's `FrameBlobs` as decoded
    /// (`FrameBlobs::blobs()` order, after the area filter and the 63-blob limit); `None` if
    /// no blob carries it.
    pub blob: Option<u16>,
    /// Other spots went into the same blob.
    pub merged: bool,
}

/// What became of a datagram.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Delivery {
    /// Arrived at `arrival_ns` on the host's clock; `late`: held back by the late fault.
    Arrived { arrival_ns: u64, late: bool },
    /// Lost on the way.
    Lost,
    /// Not sent: the board's link was down.
    LinkDown,
}

/// One board's frame `k`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrueBoardFrame {
    /// True time of the middle of its exposure, ns.
    pub exposure_ns: f64,
    /// Its PTP clock's error at the trigger, ns (positive: ahead, so it fired early).
    pub clock_error_ns: f64,
    /// What its `FrameSync::locked` says.
    pub locked: bool,
    /// LEDs off.
    pub dark: bool,
    pub seen: Vec<Seen>,
    /// Ambient spots lit in the frame.
    pub ambient: u16,
    /// Blobs its `FrameBlobs` carries.
    pub blobs: u16,
    pub delivery: Delivery,
}

/// Frame `k` on every board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TruthFrame {
    pub k: u64,
    /// The nominal network time of the middle of the exposure, `T(k) + L + exposure / 2`,
    /// ns: what every board's `FrameSync::capture_ns` says.
    pub capture_ns: u64,
    /// The wand's phase, if it is in the room.
    pub wand: Option<WandPhase>,
    /// Every marker's centre at true time `capture_ns`.
    pub markers: Vec<TrueMarker>,
    /// In the simulation's board order: the rig's ([`Truth::rig`]), board `i` speaking from
    /// [`board_addr`](super::board_addr)`(i)`. A host numbers boards its own way (e.g. by its
    /// first `State`): map them by MAC or address.
    pub boards: Vec<TrueBoardFrame>,
}

/// A marker in frame `k` and how many cameras truly saw it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sighting {
    pub id: MarkerId,
    /// m, world, at true time `capture_ns`.
    pub position: [f64; 3],
    /// Boards whose frame carries it in a blob (merged with other light or not; whether the
    /// datagram arrived or not).
    pub cameras: u8,
}

impl TruthFrame {
    /// Every marker of the frame with the number of cameras that truly saw it.
    pub fn sightings(&self) -> impl Iterator<Item = Sighting> + '_ {
        self.markers.iter().map(|m| Sighting {
            id: m.id,
            position: m.position,
            cameras: self
                .boards
                .iter()
                .filter(|b| b.seen.iter().any(|s| s.marker == m.id && s.blob.is_some()))
                .count() as u8,
        })
    }
}

/// The whole truth of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Truth {
    pub config: Config,
    /// The true rig at the start, in board order.
    pub rig: Vec<TrueCamera>,
    pub bumps: Vec<BumpEvent>,
    /// Where the wand lies on the floor (world from wand frame); the wand's world frame is
    /// the room's moved by it.
    pub wand_floor: Option<Pose>,
    pub ptp: Vec<PtpEvent>,
    pub host: HostClock,
    pub frames: Vec<TruthFrame>,
}

impl Truth {
    /// The true calibration at true time `t_s` (bumps applied).
    pub fn rig_at(&self, t_s: f64) -> Rig {
        let mut cameras: Vec<Camera> = self.rig.iter().map(TrueCamera::camera).collect();
        for b in self.bumps.iter().filter(|b| b.at_s <= t_s) {
            cameras[b.board].pose = b.pose.into();
        }
        Rig { cameras }
    }
}

/// The truth sidecar's version; a reader refuses any other.
pub const TRUTH_VERSION: u32 = 1;

const MAGIC: &[u8; 8] = b"ESTRUTH\0";

/// A record as written: borrows what it carries.
#[derive(Serialize)]
enum RecordOut<'a> {
    Header {
        config: &'a Config,
        rig: &'a [TrueCamera],
        wand_floor: Option<Pose>,
        host: HostClock,
    },
    Frame(&'a TruthFrame),
    Events {
        bumps: &'a [BumpEvent],
        ptp: &'a [PtpEvent],
    },
}

/// A record as read: the same layout, owned. Read one at a time, so the header's size does
/// not matter.
#[derive(Deserialize)]
#[expect(clippy::large_enum_variant, reason = "one record lives at a time")]
enum RecordIn {
    Header {
        config: Config,
        rig: Vec<TrueCamera>,
        wand_floor: Option<Pose>,
        host: HostClock,
    },
    Frame(TruthFrame),
    Events {
        bumps: Vec<BumpEvent>,
        ptp: Vec<PtpEvent>,
    },
}

/// A truth file's content error (its callers name the file).
fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

/// Writes a truth sidecar as the frames come.
pub struct TruthWriter<W: Write> {
    out: W,
    buf: Vec<u8>,
}

impl<W: Write> TruthWriter<W> {
    /// Starts a sidecar with the header of `truth` (its frames and events are not written).
    pub fn new(mut out: W, truth: &Truth) -> io::Result<Self> {
        out.write_all(MAGIC)?;
        out.write_all(&TRUTH_VERSION.to_le_bytes())?;
        let mut w = Self {
            out,
            buf: Vec::new(),
        };
        w.record(&RecordOut::Header {
            config: &truth.config,
            rig: &truth.rig,
            wand_floor: truth.wand_floor,
            host: truth.host,
        })?;
        Ok(w)
    }

    fn record(&mut self, r: &RecordOut<'_>) -> io::Result<()> {
        self.buf.clear();
        self.buf = postcard::to_extend(r, std::mem::take(&mut self.buf)).map_err(invalid)?;
        let len = u32::try_from(self.buf.len()).map_err(invalid)?;
        self.out.write_all(&len.to_le_bytes())?;
        self.out.write_all(&self.buf)
    }

    /// Writes one frame's truth.
    pub fn frame(&mut self, f: &TruthFrame) -> io::Result<()> {
        self.record(&RecordOut::Frame(f))
    }

    /// Writes the events of `truth` (its bumps and PTP events, complete at the run's end) and
    /// gives the writer back.
    pub fn finish(mut self, truth: &Truth) -> io::Result<W> {
        self.record(&RecordOut::Events {
            bumps: &truth.bumps,
            ptp: &truth.ptp,
        })?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Writes a whole truth as a sidecar.
pub fn write_truth(out: impl Write, truth: &Truth) -> io::Result<()> {
    let mut w = TruthWriter::new(out, truth)?;
    for f in &truth.frames {
        w.frame(f)?;
    }
    w.finish(truth).map(drop)
}

/// Reads a truth sidecar; one cut short after its header gives the whole frames it holds and no
/// events.
pub fn read_truth(mut input: impl Read) -> io::Result<Truth> {
    let mut head = [0u8; 12];
    input.read_exact(&mut head)?;
    if &head[..8] != MAGIC {
        return Err(invalid("not a truth file"));
    }
    let version = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
    if version != TRUTH_VERSION {
        return Err(invalid(format_args!(
            "version {version}, expected {TRUTH_VERSION}"
        )));
    }
    let mut truth: Option<Truth> = None;
    let mut body = Vec::new();
    loop {
        let mut len = [0u8; 4];
        match input.read_exact(&mut len) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
        body.resize(u32::from_le_bytes(len) as usize, 0);
        match input.read_exact(&mut body) {
            Ok(()) => {}
            // A file cut short (a run that stopped): what came before is kept.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
        let record: RecordIn = postcard::from_bytes(&body).map_err(invalid)?;
        match (record, truth.as_mut()) {
            (
                RecordIn::Header {
                    config,
                    rig,
                    wand_floor,
                    host,
                },
                None,
            ) => {
                truth = Some(Truth {
                    config,
                    rig,
                    bumps: Vec::new(),
                    wand_floor,
                    ptp: Vec::new(),
                    host,
                    frames: Vec::new(),
                });
            }
            (RecordIn::Frame(f), Some(t)) => t.frames.push(f),
            (RecordIn::Events { bumps, ptp }, Some(t)) => (t.bumps, t.ptp) = (bumps, ptp),
            _ => return Err(invalid("records out of order")),
        }
    }
    truth.ok_or_else(|| invalid("no header"))
}
