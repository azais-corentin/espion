//! Takes: recordings kept to be used again, to work on the blob detection, the calibration or
//! anything else without the cameras. A take is a folder:
//!
//! | File | What |
//! |---|---|
//! | `recording.esrec` | every datagram, pictures included ([`crate::record`]) |
//! | `take.toml` | what was recorded and how whole it is ([`About`]) |
//! | `wand.toml` | the wand's measured size, as `--wand` takes it |
//! | `rig.toml` | the rig's calibration in use at the end, if any |
//!
//! [`read`] gives a take's frames with their blobs and pictures. [`check`] finds the blobs again in
//! the pictures and compares them with the board's. [`export`] writes plain files, for other
//! programs and for the day the protocol has moved on (a reader takes its own version only).

use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use espion_calib::{
    Mac, Rig, Wand,
    camera::{Distortion, LENS, LENS_F_PX},
};
use espion_proto::cam::{
    AUTO_MAX_AREA, AUTO_MIN_AREA, Blob, CameraSettings, Encoding, FRAME_BLOBS_MAX, Format,
    FrameBlobs, Message, Reply, SUBPIXEL, State,
};
use espion_sim::detect::{self, FrameDetector};
use serde::{Deserialize, Serialize};

use crate::{
    record::{Direction, Reader, Recorder, Written},
    session::Pictures,
    video::{Assembler, Whole},
};

pub const RECORDING: &str = "recording.esrec";
pub const ABOUT: &str = "take.toml";
pub const WAND: &str = "wand.toml";
pub const RIG: &str = "rig.toml";

/// Boards are known by their first `State`, within a poll or two: a take is looked through for them
/// this far, ns.
const NAMES_NS: u64 = 3_000_000_000;
/// Frames whose blobs or picture wait for the other: more than one is behind the other.
const PAIRING: usize = 32;
/// A board's frame counter that jumps by more started over.
const GAP: u32 = 100_000;
/// A blob found again this close to the board's is the same, px.
const SAME_PX: f64 = 2.0;

/// What a take shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// The wand waved and laid down, to calibrate from.
    Wand,
    /// Another wand session, never calibrated from: the check of a calibration.
    WandCheck,
    /// The wand moved slowly, in exact pixels: the reference for a blob's centre.
    ExactPixels,
    /// Nobody and no marker: the LEDs lit, then dark.
    EmptyRoom,
}

impl Kind {
    pub const ALL: [Self; 4] = [
        Self::Wand,
        Self::WandCheck,
        Self::ExactPixels,
        Self::EmptyRoom,
    ];

    /// Its name in a folder's.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Wand => "wand",
            Self::WandCheck => "wand-check",
            Self::ExactPixels => "exact-pixels",
            Self::EmptyRoom => "empty-room",
        }
    }

    /// The pictures it is recorded with.
    pub const fn pictures(self) -> Pictures {
        match self {
            Self::ExactPixels => Pictures::Exact,
            _ => Pictures::Every,
        }
    }
}

/// A take's description (`take.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct About {
    pub kind: Kind,
    /// When it started, UTC.
    pub date: String,
    /// `espion_proto::VERSION` of its datagrams: programs of another version don't read them.
    pub protocol: u8,
    /// Datagrams left out because the disk fell behind.
    pub left_out: u64,
    pub seconds: f64,
    /// What the calibration started from at 1280 × 800: the lens's focal length, px, and distortion.
    pub lens_f_px: f64,
    pub lens: Distortion,
    /// Each camera's; none in a take that was not finished.
    #[serde(default)]
    pub camera: Vec<CameraAbout>,
}

/// How whole a take is for one camera.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CameraAbout {
    pub mac: String,
    /// Frames with their blobs, and those missing between them (lost, or not detected on the board).
    pub frames: u64,
    pub missing: u64,
    /// Frames with the LEDs off, and those taken with the clock not locked.
    pub dark: u64,
    pub unlocked: u64,
    /// Pictures whole, cut short by a lost datagram, and whole ones whose frame has its blobs.
    pub pictures: u64,
    pub cut: u64,
    pub paired: u64,
    /// The lowest JPEG quality the board said it used.
    pub quality: Option<u8>,
}

/// Starts a take under `root`: its folder and the recorder, to be given to the session.
pub fn start(root: &Path, kind: Kind, wand: &Wand) -> io::Result<(PathBuf, Recorder)> {
    let now = SystemTime::now();
    let dir = root.join(format!("{}-{}", date(now).replace(':', ""), kind.name()));
    fs::create_dir_all(&dir)?;
    fs::write(dir.join(WAND), wand.to_toml())?;
    let about = About {
        kind,
        date: date(now),
        protocol: espion_proto::VERSION,
        left_out: 0,
        seconds: 0.0,
        lens_f_px: LENS_F_PX,
        lens: LENS,
        camera: Vec::new(),
    };
    about.save(&dir)?;
    let recorder = Recorder::create(&dir.join(RECORDING))?;
    Ok((dir, recorder))
}

/// Ends the take in `dir`: its recording closed, looked through, and described with the `rig` in use.
pub fn finish(dir: &Path, recorder: Recorder, rig: &Rig) -> io::Result<About> {
    let Written { left_out, .. } = recorder.finish()?;
    if !rig.cameras.is_empty() {
        rig.save(&dir.join(RIG)).map_err(io::Error::other)?;
    }
    let mut about = About::load(dir)?;
    let survey = survey(&dir.join(RECORDING))?;
    about.left_out = left_out;
    about.seconds = survey.seconds;
    about.camera = survey.cameras;
    about.save(dir)?;
    Ok(about)
}

impl About {
    pub fn load(dir: &Path) -> io::Result<Self> {
        toml::from_str(&fs::read_to_string(dir.join(ABOUT))?).map_err(io::Error::other)
    }

    fn save(&self, dir: &Path) -> io::Result<()> {
        let text = toml::to_string(self).map_err(io::Error::other)?;
        fs::write(dir.join(ABOUT), text)
    }
}

/// One frame's blobs, as the board sent them.
#[derive(Debug, Clone, PartialEq)]
pub struct Blobs {
    /// The board's frame number.
    pub frame: u32,
    /// Board time of the capture, µs since its boot.
    pub timestamp_us: u64,
    /// The frame's number on the rig's timeline, the same on every board for the same instant, and
    /// the network time of the middle of its light, ns; `None` without a schedule.
    pub k: Option<(u64, u64)>,
    pub locked: bool,
    pub dark: bool,
    /// Blobs were lost on the board.
    pub overflow: bool,
    pub width: u16,
    pub height: u16,
    pub threshold: u16,
    pub blobs: Vec<Blob>,
}

impl Blobs {
    fn of(f: &FrameBlobs<'_>) -> Self {
        Self {
            frame: f.frame,
            timestamp_us: f.timestamp_us,
            k: f.sync.map(|s| (s.k, s.capture_ns)),
            locked: f.sync.is_some_and(|s| s.locked),
            dark: f.flags & FrameBlobs::DARK != 0,
            overflow: f.flags & FrameBlobs::OVERFLOW != 0,
            width: f.width,
            height: f.height,
            threshold: f.threshold,
            blobs: f.blobs().collect(),
        }
    }
}

/// What a take holds, in the order it is whole.
#[derive(Debug)]
pub enum Item<'a> {
    State(&'a State),
    /// A frame: its blobs, its picture, or both.
    Frame {
        blobs: Option<Blobs>,
        picture: Option<Whole>,
    },
}

/// One camera's frames being paired.
#[derive(Default)]
struct Pairing {
    assembler: Assembler,
    /// Oldest first.
    waiting: VecDeque<(u32, Option<Blobs>, Option<Whole>)>,
}

impl Pairing {
    /// A half of `frame`; the frames that are whole, or waited long enough.
    fn add(
        &mut self,
        frame: u32,
        blobs: Option<Blobs>,
        picture: Option<Whole>,
        out: &mut Vec<(Option<Blobs>, Option<Whole>)>,
    ) {
        if let Some(i) = self.waiting.iter().position(|w| w.0 == frame) {
            let w = &mut self.waiting[i];
            w.1 = w.1.take().or(blobs);
            w.2 = w.2.take().or(picture);
            if w.1.is_some() && w.2.is_some() {
                // The earlier ones may still be waiting: each goes when it is whole.
                out.extend(self.waiting.remove(i).map(|w| (w.1, w.2)));
            }
            return;
        }
        self.waiting.push_back((frame, blobs, picture));
        if self.waiting.len() > PAIRING {
            out.extend(self.waiting.pop_front().map(|w| (w.1, w.2)));
        }
    }
}

/// Reads the recording at `path`: every state and every frame of each camera, with its arrival
/// time (ns since the start). Returns the cameras, the pictures each lost, and the last arrival.
pub fn read(
    path: &Path,
    mut on: impl FnMut(u64, Mac, Item<'_>) -> io::Result<()>,
) -> io::Result<(Vec<(Mac, u64)>, u64)> {
    // Who is who: the frames before a board's first state are its too.
    let mut names = HashMap::new();
    let mut reader = Reader::new(File::open(path)?)?;
    let protocol = reader.header().protocol;
    if protocol != espion_proto::VERSION {
        return Err(io::Error::other(format!(
            "recorded with protocol {protocol}, this program reads {}: use the version of this \
             program from then (docs/protocol.md, Changelog)",
            espion_proto::VERSION
        )));
    }
    while let Some(r) = reader.next_record()? {
        if r.at_ns > NAMES_NS {
            break;
        }
        if let Ok(Message::Response(m)) = Message::decode(&r.datagram)
            && let Reply::State(s) = m.reply
        {
            names.insert(r.board, Mac(s.mac));
        }
    }
    let mut reader = Reader::new(File::open(path)?)?;
    let mut cameras: HashMap<Mac, Pairing> =
        names.values().map(|&m| (m, Pairing::default())).collect();
    let mut last = 0;
    let mut out = Vec::new();
    while let Some(r) = reader.next_record()? {
        if r.direction != Direction::In {
            continue;
        }
        last = r.at_ns;
        let Some(&mac) = names.get(&r.board) else {
            continue;
        };
        let c = cameras.entry(mac).or_default();
        match Message::decode(&r.datagram) {
            Ok(Message::Response(m)) => {
                if let Reply::State(s) = m.reply {
                    on(r.at_ns, mac, Item::State(&s))?;
                }
            }
            Ok(Message::Blobs(f)) => c.add(f.frame, Some(Blobs::of(&f)), None, &mut out),
            Ok(Message::Chunk(f)) => {
                if let Some(w) = c.assembler.chunk(&f) {
                    c.add(w.frame, None, Some(w), &mut out);
                }
            }
            _ => {}
        }
        for (blobs, picture) in out.drain(..) {
            on(r.at_ns, mac, Item::Frame { blobs, picture })?;
        }
    }
    let mut cameras: Vec<_> = cameras.into_iter().collect();
    cameras.sort_by_key(|(m, _)| *m);
    for (mac, c) in &mut cameras {
        for (_, blobs, picture) in c.waiting.drain(..) {
            on(last, *mac, Item::Frame { blobs, picture })?;
        }
    }
    let cut = cameras.iter().map(|(m, c)| (*m, c.assembler.cut)).collect();
    Ok((cut, last))
}

struct Survey {
    seconds: f64,
    cameras: Vec<CameraAbout>,
}

/// How whole the recording at `path` is.
fn survey(path: &Path) -> io::Result<Survey> {
    let mut cameras: HashMap<Mac, (CameraAbout, Vec<u32>)> = HashMap::new();
    let (cut, last) = read(path, |_, mac, item| {
        let (c, frames) = cameras.entry(mac).or_default();
        match item {
            Item::State(s) => {
                if s.stream.enabled && s.stream.encoding == Encoding::Jpeg {
                    let q = s.encoder.quality;
                    c.quality = Some(c.quality.map_or(q, |low| low.min(q)));
                }
            }
            Item::Frame { blobs, picture } => {
                c.pictures += u64::from(picture.is_some());
                c.paired += u64::from(picture.is_some() && blobs.is_some());
                if let Some(b) = blobs {
                    c.frames += 1;
                    c.dark += u64::from(b.dark);
                    c.unlocked += u64::from(!b.locked);
                    frames.push(b.frame);
                }
            }
        }
        Ok(())
    })?;
    let cameras = cut
        .into_iter()
        .map(|(mac, cut)| {
            let (c, mut frames) = cameras.remove(&mac).unwrap_or_default();
            frames.sort_unstable();
            let missing = frames
                .windows(2)
                .map(|w| w[1] - w[0])
                .filter(|&d| d < GAP)
                .map(|d| u64::from(d.saturating_sub(1)))
                .sum();
            CameraAbout {
                mac: mac.to_string(),
                missing,
                cut,
                ..c
            }
        })
        .collect();
    Ok(Survey {
        seconds: last as f64 * 1e-9,
        cameras,
    })
}

/// One camera's blobs found again in its pictures, against the board's.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Found {
    /// Pictures looked at.
    pub pictures: u64,
    /// The board's blobs, those found again, and those the board did not have.
    pub board: u64,
    pub again: u64,
    pub extra: u64,
    /// Distance from the board's centre of the blobs found again, px: the median and what 95 % stay
    /// within.
    pub median_px: f64,
    pub p95_px: f64,
}

/// Finds the blobs of every picture of the recording at `path` again, as the board does (its own
/// detector, the threshold it used).
pub fn check(path: &Path) -> io::Result<Vec<(Mac, Found)>> {
    #[derive(Default)]
    struct Camera {
        found: Found,
        settings: Option<CameraSettings>,
        median: u8,
        offsets: Vec<f32>,
    }
    let mut detector = FrameDetector::default();
    let (mut pixels, mut again) = (Vec::new(), Vec::new());
    let mut cameras: HashMap<Mac, Camera> = HashMap::new();
    let (all, _) = read(path, |_, mac, item| {
        let c = cameras.entry(mac).or_default();
        let (b, w) = match item {
            Item::State(s) => {
                c.settings = Some(s.camera);
                return Ok(());
            }
            Item::Frame {
                blobs: Some(b),
                picture: Some(w),
            } => (b, w),
            Item::Frame { .. } => return Ok(()),
        };
        let Some(settings) = c.settings else {
            return Ok(());
        };
        w.pixels(&mut pixels).map_err(io::Error::other)?;
        let settings = CameraSettings {
            format: Format::Raw8,
            width: w.width,
            height: w.height,
            ..settings
        };
        let split = detect::split(Format::Raw8, c.median, AUTO_MIN_AREA);
        let f = detector.find(&pixels, &settings, b.threshold, split);
        if let Some(bg) = f.background {
            c.median = bg.median;
        }
        detector.measure(&pixels, &settings, &mut again);
        again.retain(|b| (AUTO_MIN_AREA..=AUTO_MAX_AREA).contains(&b.area));
        // More than a datagram holds: which ones the board left out is not known.
        if b.overflow || again.len() > FRAME_BLOBS_MAX {
            return Ok(());
        }
        c.found.pictures += 1;
        c.found.board += b.blobs.len() as u64;
        let scale = f64::from(SUBPIXEL);
        for a in &b.blobs {
            let at = |n: &Blob| {
                let d = |p: u32, q: u32| (f64::from(p) - f64::from(q)) / scale;
                d(n.x, a.x).hypot(d(n.y, a.y))
            };
            let near = (0..again.len()).min_by(|&i, &j| at(&again[i]).total_cmp(&at(&again[j])));
            if let Some(i) = near.filter(|&i| at(&again[i]) < SAME_PX) {
                c.offsets.push(at(&again[i]) as f32);
                again.swap_remove(i);
            }
        }
        c.found.extra += again.len() as u64;
        Ok(())
    })?;
    Ok(all
        .into_iter()
        .map(|(mac, _)| {
            let mut c = cameras.remove(&mac).unwrap_or_default();
            c.offsets.sort_by(f32::total_cmp);
            let at = |share: usize| {
                let i = c.offsets.len() * share / 100;
                c.offsets.get(i).copied().map_or(0.0, f64::from)
            };
            let (median_px, p95_px) = (at(50), at(95));
            let found = Found {
                again: c.offsets.len() as u64,
                median_px,
                p95_px,
                ..c.found
            };
            (mac, found)
        })
        .collect())
}

/// Writes the recording at `path` as plain files into `to`, a folder a camera: `frames.csv`,
/// `blobs.csv`, `states.jsonl` and `pictures/` (JPEG as the board sent them, exact ones as PGM).
pub fn export(path: &Path, to: &Path) -> io::Result<()> {
    struct Camera {
        dir: PathBuf,
        frames: BufWriter<File>,
        blobs: BufWriter<File>,
        states: BufWriter<File>,
    }
    let mut cameras: HashMap<Mac, Camera> = HashMap::new();
    read(path, |at_ns, mac, item| {
        if let std::collections::hash_map::Entry::Vacant(e) = cameras.entry(mac) {
            let dir = to.join(mac.to_string().replace(':', "-"));
            fs::create_dir_all(dir.join("pictures"))?;
            let new = |name| File::create(dir.join(name)).map(BufWriter::new);
            let mut c = Camera {
                frames: new("frames.csv")?,
                blobs: new("blobs.csv")?,
                states: new("states.jsonl")?,
                dir,
            };
            writeln!(
                c.frames,
                "frame,k,capture_ns,timestamp_us,locked,dark,overflow,threshold,blobs,picture"
            )?;
            writeln!(c.blobs, "frame,id,x_px,y_px,width_px,flux,area_px,peak")?;
            e.insert(c);
        }
        let c = cameras.get_mut(&mac).expect("just added");
        let (blobs, picture) = match item {
            Item::State(s) => {
                let state = serde_json::to_string(s).map_err(io::Error::other)?;
                return writeln!(c.states, "{{\"at_ns\":{at_ns},\"state\":{state}}}");
            }
            Item::Frame { blobs, picture } => (blobs, picture),
        };
        let mut name = String::new();
        if let Some(w) = &picture {
            let jpeg = w.encoding == Encoding::Jpeg;
            name = format!("{:010}.{}", w.frame, if jpeg { "jpg" } else { "pgm" });
            let mut f = File::create(c.dir.join("pictures").join(&name))?;
            if !jpeg {
                write!(f, "P5\n{} {}\n255\n", w.width, w.height)?;
            }
            f.write_all(&w.data)?;
        }
        let Some(b) = blobs else {
            let w = picture.expect("a frame has a half");
            return writeln!(c.frames, "{},,,{},,,,,,{name}", w.frame, w.timestamp_us);
        };
        let (k, at) =
            b.k.map_or_else(Default::default, |(k, t)| (k.to_string(), t.to_string()));
        writeln!(
            c.frames,
            "{},{k},{at},{},{},{},{},{},{},{name}",
            b.frame,
            b.timestamp_us,
            b.locked,
            b.dark,
            b.overflow,
            b.threshold,
            b.blobs.len()
        )?;
        let px = |v: u32| f64::from(v) / f64::from(SUBPIXEL);
        for s in &b.blobs {
            writeln!(
                c.blobs,
                "{},{},{:.4},{:.4},{:.4},{},{},{}",
                b.frame,
                s.id,
                px(s.x),
                px(s.y),
                px(s.width.into()),
                s.flux,
                s.area,
                s.peak
            )?;
        }
        Ok(())
    })?;
    for c in cameras.values_mut() {
        c.frames.flush()?;
        c.blobs.flush()?;
        c.states.flush()?;
    }
    Ok(())
}

/// A time as `2026-12-25T22:31:05Z`.
pub fn date(now: SystemTime) -> String {
    let s = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, s) = ((s / 86_400) as i64, s % 86_400);
    // Days to a civil date (Howard Hinnant's algorithm), years starting in March.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn dates_are_civil() {
        let at = |s| date(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_798_237_865), "2026-12-25T22:31:05Z");
    }
}
