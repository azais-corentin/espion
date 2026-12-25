//! espion-viewer: the tracking pipeline of `espion-server` run in the window's process, live
//! with the boards or on a recording, shown as a 3D view of the room, a panel per camera and the
//! boards' and pipeline's health.
//!
//! - [`worker`]: the pipeline's thread (a live session, the embedded simulation, or a replay
//!   at the window's pace) and the view it hands the window.
//! - [`stepper`]: a recording fed to the pipeline up to a time, or one frame at a time.
//! - [`calib`]: the wand session, its solution and the upkeep, on the pipeline's thread.
//! - [`truth`]: a simulated session's ground truth, its frame and the live scores.
//! - [`orbit`]: the 3D view's camera and its projection.
//! - [`theme`], [`widgets`], [`fmt`]: the look, the viewer's own controls, the figures'
//!   formats; [`ident`]: each camera's number, colour and status; [`history`]: the counters
//!   over the last seconds.
//! - [`scene3d`], [`cameras2d`], [`health`], [`session`]: the views; [`app`]: the window.

mod a11y;
mod app;
mod calib;
mod cameras2d;
mod fmt;
mod health;
mod history;
mod ident;
mod orbit;
mod recordings;
mod scene3d;
mod session;
mod stepper;
mod takes;
mod theme;
mod truth;
mod widgets;
mod worker;

use std::{
    fs::{self, File},
    io,
    net::{Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
};

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use eframe::egui;
use espion_calib::{Rig, Wand, file as calib_file, wand::WandError};
use espion_server::{
    link::find,
    pipeline::{Config, Pipeline},
    record::{Reader, Recorder},
};
use espion_sim::sim::{
    self,
    config::WandConfig,
    live::{LiveOptions, LiveSim},
    truth::read_truth,
};

use crate::worker::{Mode, Record, Source, View};

/// The tracked markers of the espion rig: live from the boards, or from a recording.
#[derive(Debug, Parser)]
#[command(
    version,
    about = "Live viewer of the espion rig: tracked markers in 3D, each camera's blobs, \
             calibration and health",
    long_about = None
)]
struct Args {
    /// The rig's calibration (TOML). Without it every board is uncalibrated: shown, but
    /// nothing is triangulated.
    #[arg(long)]
    rig: Option<PathBuf>,
    /// Where "Save rig" writes the calibration (default: the `--rig` file, else `rig.toml`).
    #[arg(long, value_name = "FILE")]
    rig_out: Option<PathBuf>,
    /// The wand's measured size (TOML, `hardware/wand/wand-24cm.toml`); default: the 40 cm wand,
    /// the simulation's.
    #[arg(long, value_name = "FILE", conflicts_with = "sim")]
    wand: Option<PathBuf>,
    /// The boards' addresses (e.g. the simulation's `[::1]:5009,[::1]:5010`); default: every
    /// board that answers on the link-local networks.
    #[arg(long, value_delimiter = ',', conflicts_with_all = ["replay", "sim"])]
    boards: Vec<SocketAddr>,
    /// Run the simulated rig in this process and track its boards: the scenario file (TOML,
    /// as `espion-sim` takes it), or without one the default rig with a wand session
    /// (without `--rig`) or moving markers (with it).
    #[arg(long, value_name = "SCENARIO", num_args = 0..=1, conflicts_with = "replay")]
    sim: Option<Option<PathBuf>>,
    /// Replay this recording instead of talking to the boards.
    #[arg(long)]
    replay: Option<PathBuf>,
    /// The replayed session's ground truth (`.estruth`), for the overlay and the scores.
    #[arg(long, value_name = "FILE", requires = "replay")]
    truth: Option<PathBuf>,
    /// Start the replay paused (then play or step it frame by frame).
    #[arg(long, requires = "replay")]
    paused: bool,
    /// Record the whole live session into this file, in place of takes.
    #[arg(long, conflicts_with_all = ["replay", "takes"])]
    record: Option<PathBuf>,
    /// Where the takes recorded from the window go, a folder each (default: `espion-recordings` in
    /// the home folder).
    #[arg(long, value_name = "FOLDER", conflicts_with = "replay")]
    takes: Option<PathBuf>,
}

/// The scenario of `--sim` without a file: the default rig with dark frames and two static
/// ambient spots per camera; uncalibrated (`wand`), the wand session (waved, laid on the floor,
/// left there) and no free markers, since the wand search wants the wand alone in the room;
/// calibrated, the free markers.
fn default_scenario(wand: bool) -> sim::Config {
    let mut c = sim::Config::default();
    c.faults.dark_every = 30;
    c.faults.ambient_static = 2;
    if wand {
        c.scene.markers.count = 0;
        c.scene.wand = Some(WandConfig::default());
    }
    c
}

/// The log's filter without `RUST_LOG`: the viewer's own news, the graphics stack's errors only.
const LOG_FILTER: &str =
    "info,wgpu_core=error,wgpu_hal=error,naga=error,egui_system_font_provider=error,eframe=warn";

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| LOG_FILTER.into()),
        )
        .init();
    let args = Args::parse();
    let rig = match &args.rig {
        Some(p) => Rig::load(p).map_err(|e| match e {
            calib_file::Error::Io(e) => file_error("--rig", p, "cannot open", e),
            e => file_error("--rig", p, "invalid", e),
        })?,
        None => Rig::default(),
    };
    let wand = match &args.wand {
        Some(p) => Wand::load(p).map_err(|e| match e {
            WandError::Io(e) => file_error("--wand", p, "cannot open", e),
            e => file_error("--wand", p, "invalid", e),
        })?,
        None => Wand::ESPION,
    };
    let rig_path = args
        .rig_out
        .clone()
        .or_else(|| args.rig.clone())
        .unwrap_or_else(|| PathBuf::from("rig.toml"));
    let calibrated = !rig.cameras.is_empty();
    // The file the pipeline's rig came from, as the window names it.
    let rig_file = args
        .rig
        .as_ref()
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()));
    let (source, mode) = source(args, calibrated)?;
    let shared = Arc::new(Mutex::new(View::new(mode, rig.clone())));
    let pipeline = Pipeline::new(Config::default(), rig);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("espion-viewer")
            .with_inner_size([1600.0, 1000.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "espion-viewer",
        options,
        Box::new(move |cc| {
            let (tx, rx) = mpsc::channel();
            let worker = worker::spawn(
                source,
                pipeline,
                rig_file,
                wand,
                shared.clone(),
                rx,
                cc.egui_ctx.clone(),
            )?;
            Ok(Box::new(app::App::new(shared, tx, worker, rig_path)))
        }),
    )
    .map_err(|e| anyhow!("{e}"))
}

/// A file option's error, naming the option and its file the same way for every option:
/// `--replay x.esrec: cannot open (No such file or directory)`, `--rig x.toml: invalid (line
/// 3, column 5: invalid string)`.
fn file_error(
    option: &str,
    path: &Path,
    what: &str,
    cause: impl std::fmt::Display,
) -> anyhow::Error {
    let cause = cause.to_string();
    // The system's message without its code.
    let cause = match cause.rsplit_once(" (os error ") {
        Some((message, code)) if code.ends_with(')') => message.to_owned(),
        _ => brief_toml(&cause).unwrap_or(cause),
    };
    anyhow!("{option} {}: {what} ({cause})", path.display())
}

/// A TOML error's position and the first line of its message, without the excerpt of the
/// file it shows below (`None` when `cause` is not one).
fn brief_toml(cause: &str) -> Option<String> {
    let mut lines = cause.lines();
    let (_, at) = lines.next()?.split_once("TOML parse error at ")?;
    // The excerpt ends with the line of the caret under the place; the message follows.
    let message = lines
        .skip_while(|l| !(l.trim_start().starts_with('|') && l.contains('^')))
        .nth(1)
        .map(str::trim)
        .filter(|m| !m.is_empty());
    Some(match message {
        Some(m) => format!("{at}: {m}"),
        None => at.to_owned(),
    })
}

/// How reading a file failed, as [`file_error`] says it: "invalid" when its content is not
/// what the option takes, "cannot open" when it is not there to read.
fn read_failure(e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => "invalid",
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::IsADirectory => {
            "cannot open"
        }
        _ => "cannot read",
    }
}

/// The source the arguments ask for, and how the window names it.
fn source(args: Args, calibrated: bool) -> Result<(Source, Mode)> {
    if let Some(path) = args.replay {
        let file =
            File::open(&path).map_err(|e| file_error("--replay", &path, "cannot open", e))?;
        let reader =
            Reader::new(file).map_err(|e| file_error("--replay", &path, read_failure(&e), e))?;
        let duration_ns = stepper::duration_ns(&path)
            .map_err(|e| file_error("--replay", &path, read_failure(&e), e))?;
        let truth = args
            .truth
            .map(|p| {
                let f = File::open(&p).map_err(|e| file_error("--truth", &p, "cannot open", e))?;
                read_truth(io::BufReader::new(f))
                    .map(Box::new)
                    .map_err(|e| file_error("--truth", &p, read_failure(&e), e))
            })
            .transpose()?;
        let mode = Mode::Replay {
            file: path.clone(),
            at_ns: 0,
            frame_sets: 0,
            duration_ns,
            paused: args.paused,
            finished: false,
            speed: 1.0,
            looping: false,
        };
        return Ok((
            Source::Replay {
                file: path,
                reader,
                duration_ns,
                paused: args.paused,
                truth,
            },
            mode,
        ));
    }
    let record = args
        .record
        .map(|p| -> Result<_> {
            let r =
                Recorder::create(&p).map_err(|e| file_error("--record", &p, "cannot create", e))?;
            Ok((p, r))
        })
        .transpose()?;
    let recording = record.as_ref().map(|(p, _)| p.clone());
    let record = match record {
        Some((_, r)) => Record::Whole(r),
        None => Record::Takes(match args.takes {
            Some(p) => p,
            None => std::env::home_dir()
                .context("no home folder: give --takes")?
                .join("espion-recordings"),
        }),
    };
    if let Some(scenario) = args.sim {
        let cfg = match scenario {
            Some(p) => {
                let text = fs::read_to_string(&p)
                    .map_err(|e| file_error("--sim", &p, read_failure(&e), e))?;
                let cfg = sim::Config::from_toml(&text)
                    .map_err(|e| file_error("--sim", &p, "invalid", e))?;
                cfg.check()
                    .map_err(|e| file_error("--sim", &p, "invalid", e))?;
                cfg
            }
            None => default_scenario(!calibrated),
        };
        let sim = LiveSim::start(
            cfg,
            LiveOptions {
                bind: (Ipv6Addr::LOCALHOST, 0).into(),
                seconds: None,
                truth: None,
            },
        )
        .context("starting the simulation")?;
        tracing::info!("simulated boards: {:?}", sim.addrs());
        let mode = Mode::Live {
            boards: sim.addrs().len(),
            recording,
            simulated: true,
            discovered: false,
        };
        return Ok((Source::Sim { sim, record }, mode));
    }
    let mut boards = args.boards;
    let discovered = boards.is_empty();
    if discovered {
        boards = find::discover().context("opening the ICMPv6 discovery sockets")?;
        if boards.is_empty() {
            bail!("no board answered on the link-local networks; give --boards");
        }
    }
    tracing::info!("boards: {boards:?}");
    let mode = Mode::Live {
        boards: boards.len(),
        recording,
        simulated: false,
        discovered,
    };
    Ok((Source::Live { boards, record }, mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toml_error_is_told_in_one_line() {
        let e = Rig::from_toml("version = 1\nb = [\n").expect_err("unclosed");
        let e = file_error("--rig", Path::new("rig.toml"), "invalid", e);
        assert_eq!(
            e.to_string(),
            "--rig rig.toml: invalid (line 2, column 6: unclosed array, expected `]`)"
        );
    }
}
