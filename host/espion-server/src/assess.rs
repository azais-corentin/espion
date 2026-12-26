//! How well a wand take is seen and tracked, measured against the wand itself: rigid and of known size,
//! it says where its four balls are in every picture.
//!
//! 1. [`look`] goes through a recording's pictures: the blobs found again ([`Source`]) and, with a
//!    reference, how bright each ball's place is.
//! 2. [`Reference`]: the wand's path, from the frames two cameras or more see all of it in, each pose fitted
//!    to every view with the rig held, and followed through gaps of up to [`GAP`] frames. Kept in a
//!    file, so that a changed detector or tracker is measured against the same path.
//! 3. [`assess`] runs the pipeline and counts. A ball is **visible** in a picture when its place holds light
//!    ([`LIT`]): one hidden by a hand is nobody's fault.
//!
//! The cameras' LED rings shine into the other cameras: markers at a camera of the rig are left out of
//! the score, and counted.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    fs::File,
    io,
    net::SocketAddr,
    path::Path,
    thread,
};

use espion_calib::{
    Mac, Rig, Wand,
    ba::{self, BaCamera, BaOptions, BaView, Fixed},
    init::{agreed_wand, median},
};
use espion_proto::cam::{
    AUTO_MAX_AREA, AUTO_MIN_AREA, BLOB_BYTES, CameraSettings, FRAME_BLOBS_MAX, Format, FrameBlobs,
    FrameSync, MAX_DATAGRAM, Message, Reply, pack_blobs,
};
use espion_sim::detect::{self, FrameDetector};
use espion_vision::{
    auto,
    refine::Spot,
    track::{DefaultTracker, Params},
};
use nalgebra::{Point2, Point3};

use crate::{
    calibrate::{CalibrateOptions, Calibrator},
    pipeline::{Config, Pipeline, TrackedFrame},
    record::{Direction, Reader},
    score::{Score, Scorer, TruthMarker},
    video::{Assembler, Whole},
};

/// Longest gap in the wand's sightings its path is followed through, frames.
const GAP: u64 = 12;
/// A reference frame with a ball farther from its fit than this is left out, px.
const FIT_PX: f64 = 1.5;
/// A ball's place holds light from this pixel value on: a taped ball lit by the LEDs is far above, skin
/// and clothes below.
const LIT: u8 = 80;
/// Nearest a ball's centre may be to the picture's edge, px.
const EDGE_PX: f64 = 4.0;
/// A blob this close to a ball's place is the ball, px.
const SAME_PX: f64 = 3.0;
/// A blob farther than this from every ball is something else, px.
const OTHER_PX: f64 = 8.0;
/// A marker this close to a camera is its LED ring, m.
const LAMP_M: f64 = 0.15;
/// The frame period at 120 Hz, ns.
const PERIOD_NS: u64 = 8_333_333;

/// Whose blobs go through the pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Source {
    /// The cameras', as they sent them.
    Sent,
    /// Found again by this program's detector, in the frames the cameras sent blobs of.
    Again,
    /// Found again in every picture, those the cameras gave up on too.
    Every,
}

/// One datagram for the pipeline.
#[derive(Debug, Clone)]
pub struct Event {
    pub at_ns: u64,
    pub board: SocketAddr,
    pub datagram: Vec<u8>,
}

/// A ball's place in a picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub pixel: Point2<f64>,
    /// It holds light, and lies inside the picture.
    pub visible: bool,
}

/// A recording gone through.
#[derive(Debug, Default)]
pub struct Looked {
    /// What the pipeline gets, in order.
    pub events: Vec<Event>,
    /// The balls' places by camera and frame `k`, in the pictures the reference covers.
    pub places: HashMap<Mac, BTreeMap<u64, [Place; 4]>>,
}

/// One camera's frame: its blobs as sent, its picture, or both.
#[derive(Default)]
struct Frame {
    sent: Option<(u64, Vec<u8>)>,
    picture: Option<(u64, Whole)>,
}

struct Camera {
    mac: Option<Mac>,
    settings: Option<CameraSettings>,
    assembler: Assembler,
    frames: BTreeMap<u32, Frame>,
}

/// Goes through the recording at `path`. `own_threshold`: the blobs found again with the threshold this
/// program's detector picks from the pictures, not the cameras' (JPEG smooths the noise it is picked from).
pub fn look(
    path: &Path,
    source: Source,
    own_threshold: bool,
    reference: Option<(&Reference, &Rig)>,
) -> io::Result<Looked> {
    let mut cameras: HashMap<SocketAddr, Camera> = HashMap::new();
    let mut out = Looked::default();
    let mut reader = Reader::new(File::open(path)?)?;
    while let Some(r) = reader.next_record()? {
        if r.direction != Direction::In {
            continue;
        }
        let c = cameras.entry(r.board).or_insert_with(|| Camera {
            mac: None,
            settings: None,
            assembler: Assembler::default(),
            frames: BTreeMap::new(),
        });
        match Message::decode(&r.datagram) {
            Ok(Message::Blobs(b)) => {
                let frame = b.frame;
                c.frames.entry(frame).or_default().sent = Some((r.at_ns, r.datagram));
            }
            Ok(Message::Chunk(f)) => {
                if let Some(w) = c.assembler.chunk(&f) {
                    let frame = c.frames.entry(w.frame).or_default();
                    frame.picture = Some((r.at_ns, w));
                }
            }
            Ok(m) => {
                if let Message::Response(m) = m
                    && let Reply::State(s) = m.reply
                {
                    c.mac = Some(Mac(s.mac));
                    c.settings.get_or_insert(s.camera);
                }
                out.events.push(Event {
                    at_ns: r.at_ns,
                    board: r.board,
                    datagram: r.datagram,
                });
            }
            Err(_) => {}
        }
    }
    let done = thread::scope(|s| {
        let threads: Vec<_> = cameras
            .into_iter()
            .map(|(board, c)| s.spawn(move || c.look(board, source, own_threshold, reference)))
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().expect("a camera's thread"))
            .collect::<io::Result<Vec<_>>>()
    })?;
    for (mac, events, places) in done {
        out.events.extend(events);
        if let Some(mac) = mac {
            out.places.insert(mac, places);
        }
    }
    out.events.sort_by_key(|e| e.at_ns);
    Ok(out)
}

type CameraLooked = (Option<Mac>, Vec<Event>, BTreeMap<u64, [Place; 4]>);

impl Camera {
    fn look(
        self,
        board: SocketAddr,
        source: Source,
        own_threshold: bool,
        reference: Option<(&Reference, &Rig)>,
    ) -> io::Result<CameraLooked> {
        let mut events = Vec::new();
        let mut places = BTreeMap::new();
        let mut detector = FrameDetector::default();
        let mut tracker = Box::new(DefaultTracker::new(Params::DEFAULT));
        let (mut pixels, mut found) = (Vec::new(), Vec::new());
        // The last frame's background median, its threshold for the next, and the last frame sent.
        let (mut background, mut own) = (0, None);
        let mut last: Option<(u32, u64, Vec<u8>)> = None;
        let lens = reference
            .zip(self.mac)
            .and_then(|((r, rig), mac)| Some((r, rig.camera(mac)?)));
        for (number, f) in &self.frames {
            // The frame's place on the timeline: its own, or that of the last one sent and the frames since.
            let known = f.sent.as_ref().map(|(at, d)| (*at, d, 0)).or_else(|| {
                last.as_ref()
                    .map(|(n, at, d)| (*at, d, u64::from(number - n)))
            });
            let Some((at, datagram, ahead)) = known.filter(|k| k.2 <= GAP) else {
                continue;
            };
            let Ok(Message::Blobs(sent)) = Message::decode(datagram) else {
                continue;
            };
            let sync = sent.sync.map(|s| FrameSync {
                k: s.k + ahead,
                capture_ns: s.capture_ns + ahead * PERIOD_NS,
                ..s
            });
            let mut again = None;
            if let Some((_, w)) = &f.picture
                && let Some(settings) = self.settings
            {
                w.pixels(&mut pixels).map_err(io::Error::other)?;
                if let Some((r, camera)) = lens
                    && let Some(k) = sync.map(|s| s.k)
                    && let Some(balls) = r.balls.get(&k)
                {
                    let (width, height) = (usize::from(w.width), usize::from(w.height));
                    let place = |ball: &Point3<f64>| {
                        let pixel = camera.project(ball)?;
                        Some(Place {
                            pixel,
                            visible: brightest(&pixels, width, height, pixel) >= LIT,
                        })
                    };
                    if let [Some(a), Some(b), Some(c), Some(d)] = balls.each_ref().map(place) {
                        places.insert(k, [a, b, c, d]);
                    }
                }
                if source == Source::Every || source == Source::Again && ahead == 0 {
                    let settings = CameraSettings {
                        format: Format::Raw8,
                        width: w.width,
                        height: w.height,
                        ..settings
                    };
                    let threshold = own.filter(|_| own_threshold).unwrap_or(sent.threshold);
                    let split = detect::split(Format::Raw8, background, AUTO_MIN_AREA);
                    let b = detector
                        .find(&pixels, &settings, threshold, split)
                        .background;
                    if let Some(bg) = b {
                        background = bg.median;
                        own = Some(u16::from(auto::threshold_raw8(bg)));
                    }
                    let areas = (AUTO_MIN_AREA, AUTO_MAX_AREA);
                    detector.measure(&pixels, &settings, areas, &mut found);
                    let lost = found.len() > FRAME_BLOBS_MAX;
                    found.truncate(FRAME_BLOBS_MAX);
                    let spots: Vec<Spot> = found
                        .iter()
                        .map(|b| Spot {
                            x: b.x,
                            y: b.y,
                            width: b.width,
                            flux: b.flux,
                        })
                        .collect();
                    let mut ids = vec![0; spots.len()];
                    tracker.update(w.timestamp_us, w.width, w.height, &spots, &mut ids);
                    for (b, id) in found.iter_mut().zip(ids) {
                        b.id = id;
                    }
                    let mut bytes = [0; FRAME_BLOBS_MAX * BLOB_BYTES];
                    let (n, _) = pack_blobs(found.iter().copied(), &mut bytes);
                    let kept = sent.flags & !FrameBlobs::OVERFLOW;
                    // A dark frame is one in 120: the one after it is lit.
                    let kept = if ahead == 0 {
                        kept
                    } else {
                        kept & !FrameBlobs::DARK
                    };
                    let new = FrameBlobs {
                        frame: *number,
                        timestamp_us: w.timestamp_us,
                        threshold,
                        flags: if lost {
                            kept | FrameBlobs::OVERFLOW
                        } else {
                            kept
                        },
                        sync,
                        blobs: &bytes[..n],
                        ..sent
                    };
                    let mut buffer = [0; MAX_DATAGRAM];
                    let d = new
                        .encode(&mut buffer)
                        .map_err(|e| io::Error::other(format!("{e:?}")))?;
                    again = Some(d.to_vec());
                }
            }
            let datagram = again.or_else(|| f.sent.as_ref().map(|s| s.1.clone()));
            events.extend(datagram.map(|datagram| Event {
                at_ns: at + ahead * PERIOD_NS,
                board,
                datagram,
            }));
            if let Some((at, d)) = &f.sent {
                last = Some((*number, *at, d.clone()));
            }
        }
        Ok((self.mac, events, places))
    }
}

/// The brightest pixel within 2 px of `p`; 0 too close to the edge.
fn brightest(pixels: &[u8], width: usize, height: usize, p: Point2<f64>) -> u8 {
    let inside = |v: f64, size: usize| v >= EDGE_PX && v <= size as f64 - 1.0 - EDGE_PX;
    if !inside(p.x, width) || !inside(p.y, height) {
        return 0;
    }
    let (x, y) = (p.x.round() as usize, p.y.round() as usize);
    (y - 2..=y + 2)
        .flat_map(|y| &pixels[y * width + x - 2..=y * width + x + 2])
        .copied()
        .max()
        .unwrap_or(0)
}

/// Where the wand's balls were (LONG, ORIGIN, SHORT, SIDE; the rig's world, m), by frame `k`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reference {
    pub balls: BTreeMap<u64, [Point3<f64>; 4]>,
}

impl Reference {
    /// The path of `wand` in `events`, with the cameras where `rig` has them. An error if there is
    /// none to measure against: a camera the rig lacks, or no frame with the whole wand.
    pub fn find(events: &[Event], rig: &Rig, wand: Wand) -> io::Result<Self> {
        let mut calibrator = Calibrator::new(CalibrateOptions {
            wand,
            ..CalibrateOptions::default()
        });
        run(events, Rig::default(), |p, f| calibrator.frame(p, f));
        let session = calibrator.session();
        let cameras = session
            .cameras()
            .iter()
            .map(|c| {
                let c = rig.camera(c.mac).ok_or_else(|| {
                    io::Error::other(format!("the calibration has no camera {}", c.mac))
                })?;
                Ok(BaCamera {
                    intrinsics: c.intrinsics,
                    camera_from_rig: c.pose.inverse(),
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let (mut ks, mut wands, mut views) = (Vec::new(), Vec::new(), Vec::new());
        for f in session.frames() {
            let Some((pose, agreed)) = agreed_wand(&f, &cameras, &wand) else {
                continue;
            };
            views.extend(agreed.iter().map(|v| BaView {
                frame: wands.len(),
                camera: v.camera,
                pixels: v.pixels,
                active: true,
            }));
            ks.push(f.k);
            wands.push(pose);
        }
        let mut held = cameras;
        let fit = BaOptions {
            fixed: Fixed::ALL,
            hold_poses: true,
            huber_px: 0.5,
            max_iterations: 30,
            ..BaOptions::default()
        };
        ba::adjust(&mut held, &mut wands, &views, &wand, &fit);
        let mut good = vec![true; wands.len()];
        for (v, e) in views
            .iter()
            .zip(ba::residuals(&held, &wands, &views, &wand))
        {
            good[v.frame] &= e.iter().all(|&e| e <= FIT_PX);
        }
        let seen: Vec<(u64, [Point3<f64>; 4])> = ks
            .iter()
            .zip(&wands)
            .zip(good)
            .filter(|(_, good)| *good)
            .map(|((k, w), _)| (*k, wand.markers.map(|m| w * m)))
            .collect();
        if seen.is_empty() {
            return Err(nowhere());
        }
        Ok(Self {
            balls: followed(&seen),
        })
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let bad = |line: &str| io::Error::other(format!("not a reference line: {line}"));
        let mut balls = BTreeMap::new();
        for line in fs::read_to_string(path)?.lines().skip(1) {
            let (k, rest) = line.split_once(',').ok_or_else(|| bad(line))?;
            let v: Vec<f64> = rest
                .split(',')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .map_err(|_| bad(line))?;
            let (points, []) = v.as_chunks::<3>() else {
                return Err(bad(line));
            };
            let points: [[f64; 3]; 4] = points.try_into().map_err(|_| bad(line))?;
            balls.insert(k.parse().map_err(|_| bad(line))?, points.map(Point3::from));
        }
        if balls.is_empty() {
            return Err(nowhere());
        }
        Ok(Self { balls })
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut text = String::from(
            "k,long_x,long_y,long_z,origin_x,origin_y,origin_z,short_x,short_y,short_z,side_x,side_y,side_z\n",
        );
        for (k, balls) in &self.balls {
            text += &k.to_string();
            for v in balls.iter().flat_map(|b| b.iter()) {
                text += &format!(",{v:.6}");
            }
            text.push('\n');
        }
        fs::write(path, text)
    }
}

fn nowhere() -> io::Error {
    io::Error::other("the wand's place is known in no frame")
}

/// The path through the frames `seen`, those missing in gaps of up to [`GAP`] frames put in between
/// (cubic, from the speed on either side).
fn followed(seen: &[(u64, [Point3<f64>; 4])]) -> BTreeMap<u64, [Point3<f64>; 4]> {
    let mut path: BTreeMap<_, _> = seen.iter().copied().collect();
    // Per frame, from its neighbours if they are near.
    let speed = |i: usize, ball: usize| {
        let near = |j: usize| seen[i].0.abs_diff(seen[j].0) <= 3;
        let a = if i > 0 && near(i - 1) { i - 1 } else { i };
        let b = if i + 1 < seen.len() && near(i + 1) {
            i + 1
        } else {
            i
        };
        (a != b).then(|| (seen[b].1[ball] - seen[a].1[ball]) / (seen[b].0 - seen[a].0) as f64)
    };
    for i in 1..seen.len() {
        let ((k0, p0), (k1, p1)) = (seen[i - 1], seen[i]);
        let n = k1 - k0;
        if !(2..=GAP).contains(&n) {
            continue;
        }
        for k in k0 + 1..k1 {
            let t = (k - k0) as f64 / n as f64;
            path.insert(
                k,
                std::array::from_fn(|b| {
                    let straight = p1[b] - p0[b];
                    let v0 = speed(i - 1, b).map_or(straight, |v| v * n as f64);
                    let v1 = speed(i, b).map_or(straight, |v| v * n as f64);
                    let (t2, t3) = (t * t, t * t * t);
                    p0[b]
                        + v0 * (t3 - 2.0 * t2 + t)
                        + straight * (3.0 * t2 - 2.0 * t3)
                        + v1 * (t3 - t2)
                }),
            );
        }
    }
    path
}

/// Runs `events` through the pipeline with `rig`.
pub fn run(events: &[Event], rig: Rig, mut on: impl FnMut(&Pipeline, &TrackedFrame)) -> Pipeline {
    let mut pipeline = Pipeline::new(Config::default(), rig);
    let mut out = Vec::new();
    for e in events {
        // Between two events the sets close when their wait ends, as they do live.
        while let Some(d) = pipeline.deadline().filter(|&d| d < e.at_ns) {
            pipeline.poll(d, &mut out);
        }
        pipeline.receive(e.at_ns, e.board, &e.datagram, &mut out);
        for f in out.drain(..) {
            on(&pipeline, &f);
        }
    }
    while let Some(d) = pipeline.deadline() {
        pipeline.poll(d, &mut out);
        for f in out.drain(..) {
            on(&pipeline, &f);
        }
    }
    pipeline
}

/// One camera's blobs against the balls visible in its pictures.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sight {
    /// Pictures looked at (the reference covers them), and balls visible in them.
    pub pictures: u64,
    pub visible: u64,
    /// Visible balls of pictures without any blob list, and those missing from their frame's.
    pub no_frame: u64,
    pub no_blob: u64,
    /// Frames that arrived after their set had closed, in the whole take.
    pub late: u64,
    /// Blobs that are no ball, all frames.
    pub other: u64,
    /// Distance of the balls' blobs from their place, px: the median and what 95 % stay within.
    pub median_px: f64,
    pub p95_px: f64,
}

/// What [`assess`] found.
#[derive(Debug, Clone, Default)]
pub struct Assessment {
    pub cameras: BTreeMap<Mac, Sight>,
    /// The balls' tracking.
    pub score: Score,
    /// Sightings of markers at a camera of the rig: its LED ring.
    pub lamps: u64,
    /// Markers followed in the whole take, each counted once.
    pub tracks: u64,
    /// From a frame's capture to its set's close ([`TrackedFrame::latency_ns`]), ms: the median,
    /// what 95 % stay within, and the longest.
    pub latency_ms: [f64; 3],
}

/// Runs what was `looked` at through the pipeline with `rig` and measures it against `reference`.
pub fn assess(looked: &Looked, reference: &Reference, rig: &Rig) -> Assessment {
    let centres: Vec<Point3<f64>> = rig
        .cameras
        .iter()
        .map(espion_calib::Camera::centre)
        .collect();
    let mut a = Assessment::default();
    let mut scorer = Scorer::default();
    let mut errors: HashMap<Mac, Vec<f64>> = HashMap::new();
    let mut listed: HashMap<Mac, BTreeMap<u64, ()>> = HashMap::new();
    let mut last_id = 0;
    let mut latency = Vec::new();
    let pipeline = run(&looked.events, rig.clone(), |p, f| {
        let k = f.set.k;
        latency.extend(f.latency_ns);
        last_id = f.markers.iter().map(|m| m.id).fold(last_id, u32::max);
        let Some(balls) = reference.balls.get(&k) else {
            return;
        };
        for bf in f.set.frames.iter().filter(|f| !f.dark) {
            let mac = p.boards()[bf.board].mac;
            let Some(places) = looked.places.get(&mac).and_then(|c| c.get(&k)) else {
                continue;
            };
            listed.entry(mac).or_default().insert(k, ());
            let s = a.cameras.entry(mac).or_default();
            let blobs: Vec<Point2<f64>> = bf
                .blobs
                .iter()
                .map(|b| Point2::new(f64::from(b.x) / 256.0, f64::from(b.y) / 256.0))
                .collect();
            for place in places.iter().filter(|p| p.visible) {
                let d = blobs.iter().map(|b| (b - place.pixel).norm());
                match d.min_by(f64::total_cmp).filter(|&d| d <= SAME_PX) {
                    Some(d) => errors.entry(mac).or_default().push(d),
                    None => s.no_blob += 1,
                }
            }
            let far = |b: &&Point2<f64>| places.iter().all(|p| (*b - p.pixel).norm() > OTHER_PX);
            s.other += blobs.iter().filter(far).count() as u64;
        }
        let truth: [TruthMarker; 4] = std::array::from_fn(|i| {
            let sees = |c: &&BTreeMap<u64, [Place; 4]>| c.get(&k).is_some_and(|p| p[i].visible);
            TruthMarker {
                id: i as u32,
                pos: balls[i],
                cameras: looked.places.values().filter(sees).count() as u8,
            }
        });
        let (lamps, markers): (Vec<_>, Vec<_>) = f
            .markers
            .iter()
            .cloned()
            .partition(|m| centres.iter().any(|c| (c - m.pos).norm() < LAMP_M));
        a.lamps += lamps.len() as u64;
        scorer.frame(&truth, &markers);
    });
    for (mac, places) in &looked.places {
        let s = a.cameras.entry(*mac).or_default();
        for (k, balls) in places {
            let visible = balls.iter().filter(|p| p.visible).count() as u64;
            s.pictures += 1;
            s.visible += visible;
            if !listed.get(mac).is_some_and(|l| l.contains_key(k)) {
                s.no_frame += visible;
            }
        }
        if let Some(e) = errors.get_mut(mac) {
            s.median_px = median(e).unwrap_or(0.0);
            e.sort_by(f64::total_cmp);
            s.p95_px = e.get(e.len() * 95 / 100).copied().unwrap_or(0.0);
        }
    }
    for b in pipeline.boards() {
        a.cameras.entry(b.mac).or_default().late = b.late;
    }
    latency.sort_unstable();
    if let Some(last) = latency.len().checked_sub(1) {
        a.latency_ms = [50, 95, 100].map(|q| latency[last * q / 100] as f64 * 1e-6);
    }
    a.score = scorer.score().clone();
    a.tracks = u64::from(last_id);
    a
}

#[cfg(test)]
mod tests {
    use espion_sim::sim::{self, config::WandConfig};

    use super::*;

    /// A wave of the wand, two seconds of it; the simulation's own rig.
    fn wave() -> (Vec<Event>, Rig) {
        let mut cfg = sim::Config {
            duration_s: 2.0,
            ..sim::Config::default()
        };
        cfg.scene.markers.count = 0;
        cfg.scene.wand = Some(WandConfig::default());
        let r = sim::run(cfg).unwrap();
        let events = r.events.iter().map(|e| Event {
            at_ns: e.arrival_ns,
            board: e.source,
            datagram: e.bytes.clone(),
        });
        (events.collect(), r.truth.rig_at(0.0))
    }

    #[test]
    fn there_is_no_reference_without_the_wands_place() {
        let (events, mut rig) = wave();
        let all = Reference::find(&events, &rig, Wand::ESPION).unwrap();
        assert!(all.balls.len() > 150, "{}", all.balls.len());
        // One of the take's cameras is not in the calibration.
        let gone = rig.cameras.pop().unwrap().mac;
        let e = Reference::find(&events, &rig, Wand::ESPION).unwrap_err();
        assert!(e.to_string().contains(&gone.to_string()), "{e}");
        assert!(Reference::find(&[], &rig, Wand::ESPION).is_err());
        // One saved by a version that wrote it all the same.
        let file = std::env::temp_dir().join(format!("espion-nowhere-{}.csv", std::process::id()));
        Reference::default().save(&file).unwrap();
        let back = Reference::load(&file);
        std::fs::remove_file(&file).unwrap();
        assert!(back.is_err());
    }

    #[test]
    fn what_a_camera_missed_is_counted_by_what_it_lacks() {
        let (events, rig) = wave();
        let reference = Reference::find(&events, &rig, Wand::ESPION).unwrap();
        // Where each ball is in one camera's pictures.
        let mac = rig.cameras[0].mac;
        let camera = rig.camera(mac).unwrap();
        let mut looked = Looked {
            events,
            ..Looked::default()
        };
        let places: BTreeMap<u64, [Place; 4]> = reference
            .balls
            .range(130..)
            .filter_map(|(&k, balls)| {
                let place = |p: &Point3<f64>| {
                    let pixel = camera.project(p)?;
                    let inside =
                        (10.0..630.0).contains(&pixel.x) && (10.0..390.0).contains(&pixel.y);
                    inside.then_some(Place {
                        pixel,
                        visible: true,
                    })
                };
                let [Some(a), Some(b), Some(c), Some(d)] = balls.each_ref().map(place) else {
                    return None;
                };
                Some((k, [a, b, c, d]))
            })
            .collect();
        let pictures = places.len() as u64;
        assert!(pictures > 30, "{pictures}");
        // Its frames of ten pictures don't arrive.
        let lost: Vec<u64> = places.keys().copied().take(10).collect();
        looked.places.insert(mac, places);
        let whole = assess(&looked, &reference, &rig).cameras[&mac].clone();
        assert_eq!((whole.pictures, whole.visible), (pictures, 4 * pictures));
        assert_eq!((whole.no_frame, whole.late), (0, 0));
        assert!(whole.no_blob < pictures / 10, "{whole:?}");
        assert!(whole.median_px < 0.2, "{whole:?}");
        let own = looked
            .events
            .iter()
            .find_map(|e| match Message::decode(&e.datagram) {
                Ok(Message::Response(r)) => {
                    matches!(r.reply, Reply::State(s) if Mac(s.mac) == mac).then_some(e.board)
                }
                _ => None,
            })
            .unwrap();
        looked.events.retain(|e| {
            let k = match Message::decode(&e.datagram) {
                Ok(Message::Blobs(b)) => b.sync.map(|s| s.k),
                _ => None,
            };
            e.board != own || k.is_none_or(|k| !lost.contains(&k))
        });
        let less = assess(&looked, &reference, &rig).cameras[&mac].clone();
        assert_eq!((less.pictures, less.no_frame), (pictures, 40));
    }

    #[test]
    fn the_path_goes_through_short_gaps_only() {
        // Balls on a parabola, as a hand turning back.
        let at = |k: u64| {
            let t = k as f64 / 120.0;
            [0.0, 0.1, 0.2, 0.3].map(|x| Point3::new(x + t, 5.0 * t * t, 1.0))
        };
        let seen: Vec<_> = (0..40)
            .chain(50..80)
            .chain(100..120)
            .map(|k| (k, at(k)))
            .collect();
        let path = followed(&seen);
        assert!((40..50).all(|k| (path[&k][2] - at(k)[2]).norm() < 1e-3));
        assert!((80..100).all(|k| !path.contains_key(&k)));
        let r = Reference { balls: path };
        let file =
            std::env::temp_dir().join(format!("espion-reference-{}.csv", std::process::id()));
        r.save(&file).unwrap();
        let back = Reference::load(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(back.balls.len(), r.balls.len());
        assert!((back.balls[&45][3] - r.balls[&45][3]).norm() < 1e-5);
    }
}
