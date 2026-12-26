//! espion-server: the tracking pipeline on the command line.
//!
//! - `run`: a live session with the boards (found on the link, or the addresses given), the
//!   markers tracked with the rig's calibration, optionally recorded.
//! - `replay`: a recording through the same pipeline; with the simulation's truth, scored.
//! - `assess`: a wand take's detection and tracking measured against the wand.
//! - `check`: a take's blobs found again in its pictures; `export`: a take as plain files.
//! - `calibrate`: a wand session (live or from a recording) solved into the rig's calibration.

use std::{fs::File, net::SocketAddr, path::PathBuf, time::Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use espion_calib::{Rig, Wand};
use espion_server::{
    assess::{self, Reference, Source},
    link::find,
    pipeline::{Config, Pipeline, TrackedFrame},
    record::{Reader, Recorder},
    replay::replay,
    score::{Scorer, truth_markers},
    session::Session,
    take,
};
use espion_sim::sim::truth::read_truth;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Track the markers live.
    Run {
        /// The rig's calibration (TOML).
        #[arg(long)]
        rig: PathBuf,
        /// The boards' addresses (e.g. the simulation's `[::1]:5009,[::1]:5010`); default:
        /// every board that answers on the link-local networks.
        #[arg(long, value_delimiter = ',')]
        boards: Vec<SocketAddr>,
        /// Record every datagram into this file.
        #[arg(long)]
        record: Option<PathBuf>,
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<f64>,
    },
    /// Replay a recording.
    Replay {
        recording: PathBuf,
        /// The rig's calibration (TOML).
        #[arg(long)]
        rig: PathBuf,
        /// At the recorded pace instead of as fast as possible.
        #[arg(long)]
        realtime: bool,
        /// The simulated session's truth (`.estruth`, from `espion-sim record`): the markers
        /// are scored against it.
        #[arg(long)]
        truth: Option<PathBuf>,
        /// The truth of the simulated wand session the rig was calibrated from: its floor
        /// wand places the calibrated world in the simulated room, so the truth is scored in
        /// the rig's world. Without it the rig is taken to be in the room's frame (the true
        /// rig, `espion-sim record --rig-out`).
        #[arg(long, requires = "truth")]
        world_from: Option<PathBuf>,
    },
    /// Find a take's blobs again in its pictures and compare them with the cameras'.
    Check {
        /// The take's folder, or a recording with pictures.
        take: PathBuf,
    },
    /// Measure how well a wand take is seen and tracked, against the wand itself.
    Assess {
        /// The take's folder.
        take: PathBuf,
        /// The rig's calibration (TOML); default: the take's own.
        #[arg(long)]
        rig: Option<PathBuf>,
        /// Whose blobs to track.
        #[arg(long, value_enum, default_value = "again")]
        blobs: Source,
        /// Find blobs again with the threshold picked from the pictures, not the cameras'.
        #[arg(long)]
        own_threshold: bool,
        /// The wand's path to measure against; written if there is no such file yet. Default: found
        /// anew, from the same blobs.
        #[arg(long, value_name = "FILE")]
        reference: Option<PathBuf>,
    },
    /// Write a take as plain files: a folder a camera with its pictures, frames.csv, blobs.csv and
    /// states.jsonl.
    Export {
        /// The take's folder, or a recording.
        take: PathBuf,
        /// The folder to write into.
        #[arg(long)]
        out: PathBuf,
    },
    /// Calibrate the rig with the T wand: wave it through the room until every camera's image
    /// is covered, then lay it on the floor and keep it still.
    Calibrate {
        /// The boards' addresses (live); default: every board that answers on the link-local
        /// networks.
        #[arg(long, value_delimiter = ',')]
        boards: Vec<SocketAddr>,
        /// Calibrate from this recording (all of it) instead of live.
        #[arg(long)]
        replay: Option<PathBuf>,
        /// The wand's measured size (TOML, `hardware/wand/wand-24cm.toml`); default: the 40 cm wand.
        #[arg(long, value_name = "FILE")]
        wand: Option<PathBuf>,
        /// Where to write the calibration (TOML).
        #[arg(long)]
        out: PathBuf,
        /// Live: stop after this many seconds even if the session is not complete.
        #[arg(long)]
        seconds: Option<f64>,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    match Cli::parse().command {
        Command::Run {
            rig,
            boards,
            record,
            seconds,
        } => run(&rig, boards, record, seconds),
        Command::Check { take } => check(&recording(take)),
        Command::Assess {
            take,
            rig,
            blobs,
            own_threshold,
            reference,
        } => measure(&take, rig, blobs, own_threshold, reference),
        Command::Export { take, out } => {
            let r = recording(take);
            take::export(&r, &out).with_context(|| format!("exporting {}", r.display()))
        }
        Command::Replay {
            recording,
            rig,
            realtime,
            truth,
            world_from,
        } => {
            let rig = Rig::load(&rig).with_context(|| format!("reading {}", rig.display()))?;
            let truth = truth.map(|p| load_truth(&p)).transpose()?.map(|t| {
                t.frames
                    .into_iter()
                    .map(|f| (f.k, f))
                    .collect::<std::collections::HashMap<_, _>>()
            });
            let world_from_room = match world_from {
                Some(p) => {
                    let floor: nalgebra::Isometry3<f64> = load_truth(&p)?
                        .wand_floor
                        .with_context(|| format!("{}: no wand on the floor", p.display()))?
                        .into();
                    // The calibrated world's origin is on the floor under the wand's ORIGIN
                    // marker: the wand frame lowered by the sphere's radius.
                    let room_from_world = nalgebra::Isometry3::from_parts(
                        (floor.translation.vector
                            - nalgebra::Vector3::z() * espion_calib::Wand::ESPION.diameter / 2.0)
                            .into(),
                        floor.rotation,
                    );
                    room_from_world.inverse()
                }
                None => nalgebra::Isometry3::identity(),
            };
            let mut pipeline = Pipeline::new(Config::default(), rig);
            let file = File::open(&recording)
                .with_context(|| format!("opening {}", recording.display()))?;
            let mut reader = Reader::new(file)?;
            let mut report = Report::default();
            let mut scorer = Scorer::default();
            replay(&mut reader, &mut pipeline, realtime, |p, f| {
                report.frame(p, f, f.set.closed_ns);
                // The first second: the boards' states arrive and the tracks confirm.
                if let Some(t) = truth.as_ref().and_then(|t| t.get(&f.set.k))
                    && f.set.k >= 120
                {
                    let mut markers = truth_markers(t);
                    for m in &mut markers {
                        m.pos = world_from_room * m.pos;
                    }
                    scorer.frame(&markers, &f.markers);
                }
            })?;
            report.print(&pipeline);
            if truth.is_some() {
                tracing::info!("score: {}", scorer.score().summary());
            }
            Ok(())
        }
        Command::Calibrate {
            boards,
            replay,
            wand,
            out,
            seconds,
        } => calibrate::command(boards, replay, wand.as_deref(), &out, seconds),
    }
}

/// The `calibrate` subcommand.
mod calibrate {
    use std::{fs::File, net::SocketAddr, path::Path, path::PathBuf, time::Instant};

    use anyhow::{Context, Result, bail};
    use espion_calib::{Rig, Wand};
    use espion_server::{
        calibrate::{CalibrateOptions, Calibrator, Progress},
        link::find,
        pipeline::{Config, Pipeline},
        record::Reader,
        replay::replay,
        session::Session,
    };

    pub fn command(
        mut boards: Vec<SocketAddr>,
        recording: Option<PathBuf>,
        wand: Option<&Path>,
        out: &Path,
        seconds: Option<f64>,
    ) -> Result<()> {
        let mut opts = CalibrateOptions::default();
        if let Some(path) = wand {
            opts.wand = Wand::load(path).with_context(|| format!("reading {}", path.display()))?;
        }
        let mut cal = Calibrator::new(opts);
        let mut pipeline = Pipeline::new(Config::default(), Rig::default());
        let mut last_print = 0;
        if let Some(path) = recording {
            let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
            let mut reader = Reader::new(file)?;
            replay(&mut reader, &mut pipeline, false, |p, f| {
                cal.frame(p, f);
                let s = f.set.closed_ns / 1_000_000_000;
                if s != last_print {
                    last_print = s;
                    print(&cal.progress());
                }
            })?;
        } else {
            if boards.is_empty() {
                boards = find::discover().context("opening the ICMPv6 discovery sockets")?;
                if boards.is_empty() {
                    bail!("no board answered on the link-local networks; give --boards");
                }
            }
            tracing::info!("boards: {boards:?}");
            let mut session = Session::new(&boards, pipeline, None)?;
            session.set_leds(true);
            let start = Instant::now();
            let mut frames = Vec::new();
            loop {
                session.step(&mut frames)?;
                for f in frames.drain(..) {
                    cal.frame(session.pipeline(), &f);
                }
                let s = start.elapsed().as_secs();
                if s != last_print {
                    last_print = s;
                    let p = cal.progress();
                    print(&p);
                    if p.ready() {
                        tracing::info!("the images are covered and the wand lay still: solving");
                        break;
                    }
                }
                if seconds.is_some_and(|max| start.elapsed().as_secs_f64() >= max) {
                    tracing::warn!("time is up before the session was complete: solving");
                    break;
                }
            }
        }
        let progress = cal.progress();
        print(&progress);
        let solution = cal.solve().context("solving the rig")?;
        let r = &solution.report;
        tracing::info!(
            "solved: {} frames ({} used, {} views dropped), reprojection RMS {:.3} px, per \
             camera {:.3?} px",
            r.frames,
            r.selected,
            r.outliers,
            r.ba.rms_px,
            r.ba.camera_rms_px
        );
        if let Ok(w) = &solution.world {
            tracing::info!(
                "world frame from the floor wand (frames {}..{}); gravity against the floor {}",
                w.floor_frames.0,
                w.floor_frames.1,
                w.disagreement_deg
                    .map_or("unknown".into(), |d| format!("{d:.2}°"))
            );
        }
        for w in &r.warnings {
            tracing::warn!("{w}");
        }
        solution
            .rig
            .save(out)
            .with_context(|| format!("writing {}", out.display()))?;
        tracing::info!("wrote {}", out.display());
        Ok(())
    }

    fn print(p: &Progress) {
        tracing::info!(
            "{} wand frames; floor {}; covered {}",
            p.frames,
            if p.floor { "yes" } else { "no" },
            if p.covered { "yes" } else { "no" }
        );
        for c in &p.cameras {
            tracing::info!(
                "  {}: wand in {} of {} frames, coverage {:.0} %, still {:.1} s{}",
                c.mac,
                c.stats.found,
                c.stats.frames,
                100.0 * c.coverage,
                c.still_s,
                c.rms_px
                    .map_or(String::new(), |r| format!(", rms {r:.3} px"))
            );
        }
    }
}

/// The recording of a take given by its folder, or the file itself.
fn recording(take: PathBuf) -> PathBuf {
    if take.is_dir() {
        take.join(take::RECORDING)
    } else {
        take
    }
}

fn measure(
    folder: &std::path::Path,
    rig: Option<PathBuf>,
    blobs: Source,
    own_threshold: bool,
    file: Option<PathBuf>,
) -> Result<()> {
    let recording = folder.join(take::RECORDING);
    let rig = rig.unwrap_or_else(|| folder.join(take::RIG));
    let rig = Rig::load(&rig).with_context(|| format!("reading {}", rig.display()))?;
    let reading = || format!("reading {}", recording.display());
    let reference = match file.as_ref().filter(|f| f.exists()) {
        Some(f) => Reference::load(f).with_context(|| format!("reading {}", f.display()))?,
        None => {
            let path = folder.join(take::WAND);
            let wand = Wand::load(&path).with_context(|| format!("reading {}", path.display()))?;
            let all = assess::look(&recording, Source::Every, own_threshold, None);
            let r = Reference::find(&all.with_context(reading)?.events, &rig, wand)
                .context("finding the wand's path")?;
            if let Some(f) = &file {
                r.save(f)
                    .with_context(|| format!("writing {}", f.display()))?;
            }
            r
        }
    };
    let looked = assess::look(&recording, blobs, own_threshold, Some((&reference, &rig)))
        .with_context(reading)?;
    let a = assess::assess(&looked, &reference, &rig);
    let share = |n: u64, of: u64| 100.0 * n as f64 / of.max(1) as f64;
    println!(
        "the wand's place is known in {} frames",
        reference.balls.len()
    );
    for (mac, s) in &a.cameras {
        println!(
            "{mac}: {} balls visible in {} pictures; missed {:.2} % (frame not sent or late {:.2} %, \
             not among its blobs {:.2} %); {} frames late in the whole take; {:.2} other blobs a \
             picture; centres {:.3} px off in the median, 95 % within {:.3} px",
            s.visible,
            s.pictures,
            share(s.no_frame + s.no_blob, s.visible),
            share(s.no_frame, s.visible),
            share(s.no_blob, s.visible),
            s.late,
            s.other as f64 / s.pictures.max(1) as f64,
            s.median_px,
            s.p95_px
        );
    }
    println!("tracking: {}", a.score.summary());
    println!(
        "{} markers in the whole take; {} sightings of a camera's own LEDs",
        a.tracks, a.lamps
    );
    let [median, p95, max] = a.latency_ms;
    println!(
        "capture to triangulation: {median:.1} ms in the median, 95 % within {p95:.1} ms, {max:.1} ms \
         at most"
    );
    Ok(())
}

fn check(recording: &std::path::Path) -> Result<()> {
    let found =
        take::check(recording).with_context(|| format!("checking {}", recording.display()))?;
    for (mac, f) in found {
        println!(
            "{mac}: {} pictures, {} blobs of the camera's, {} found again ({:.2} %), {} more; their \
             centres {:.4} px apart in the median, 95 % within {:.4} px",
            f.pictures,
            f.board,
            f.again,
            100.0 * f.again as f64 / f.board.max(1) as f64,
            f.extra,
            f.median_px,
            f.p95_px
        );
    }
    Ok(())
}

fn run(
    rig: &std::path::Path,
    mut boards: Vec<SocketAddr>,
    record: Option<PathBuf>,
    seconds: Option<f64>,
) -> Result<()> {
    let rig = Rig::load(rig).with_context(|| format!("reading {}", rig.display()))?;
    if boards.is_empty() {
        boards = find::discover().context("opening the ICMPv6 discovery sockets")?;
        if boards.is_empty() {
            bail!("no board answered on the link-local networks; give --boards");
        }
    }
    tracing::info!("boards: {boards:?}");
    let record = record
        .map(|p| Recorder::create(&p).with_context(|| format!("creating {}", p.display())))
        .transpose()?;
    let mut session = Session::new(&boards, Pipeline::new(Config::default(), rig), record)?;
    session.set_leds(true);
    let start = Instant::now();
    let mut out = Vec::new();
    let mut report = Report::default();
    while seconds.is_none_or(|s| start.elapsed().as_secs_f64() < s) {
        session.step(&mut out)?;
        let now = session.now_ns();
        for f in out.drain(..) {
            report.frame(session.pipeline(), &f, now);
        }
    }
    report.print(session.pipeline());
    session.finish()?;
    Ok(())
}

/// Once-a-second figures.
#[derive(Default)]
struct Report {
    second: Option<u64>,
    frames: u64,
    markers: u64,
    latency_max_ns: i64,
}

impl Report {
    fn frame(&mut self, p: &Pipeline, f: &TrackedFrame, now_ns: u64) {
        let s = now_ns / 1_000_000_000;
        if self.second.is_some_and(|x| x != s) {
            self.print(p);
            *self = Self::default();
        }
        self.second = Some(s);
        self.frames += 1;
        self.markers += f.markers.len() as u64;
        if let Some(l) = f.latency_ns {
            self.latency_max_ns = self.latency_max_ns.max(l);
        }
    }

    fn print(&self, p: &Pipeline) {
        let h = p.health();
        tracing::info!(
            "{} frames, {:.1} markers/frame, sets complete {} incomplete {} late {}, capture to triangulation max {:.1} ms",
            self.frames,
            self.markers as f64 / self.frames.max(1) as f64,
            h.group.complete,
            h.group.incomplete,
            h.group.late,
            self.latency_max_ns as f64 * 1e-6,
        );
        for b in p.boards() {
            tracing::info!(
                "  {} {}: frames {} lost {} late {} unlocked {} dark {} reproj {:.2} px{}",
                b.mac,
                if b.calibrated { "cal" } else { "uncal" },
                b.frames,
                b.lost,
                b.late,
                b.unlocked,
                b.dark,
                b.reprojection_px,
                if b.bumped { " BUMPED" } else { "" },
            );
        }
    }
}

/// A simulated session's truth file.
fn load_truth(p: &std::path::Path) -> Result<espion_sim::sim::truth::Truth> {
    let f = File::open(p).with_context(|| format!("opening {}", p.display()))?;
    read_truth(std::io::BufReader::new(f)).with_context(|| format!("reading {}", p.display()))
}
