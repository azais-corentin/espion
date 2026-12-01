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
//! - [`scene3d`], [`cameras2d`], [`health`], [`session`]: the views; [`app`]: the window.

mod a11y;
mod app;
mod calib;
mod cameras2d;
mod health;
mod orbit;
mod scene3d;
mod session;
mod stepper;
mod style;
mod truth;
mod worker;

use std::{
    fs::{self, File},
    net::{Ipv6Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use eframe::egui;
use espion_calib::Rig;
use espion_server::{
    link::find,
    pipeline::{Config, Pipeline},
    record::{self, Reader, Writer},
};
use espion_sim::sim::{
    self,
    config::WandConfig,
    live::{LiveOptions, LiveSim},
    truth::read_truth,
};

use crate::worker::{Mode, Source, View};

/// The tracked markers of the espion rig: live from the boards, or from a recording.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Args {
    /// The rig's calibration (TOML). Without it every board is uncalibrated: shown, but
    /// nothing is triangulated.
    #[arg(long)]
    rig: Option<PathBuf>,
    /// Where "Save rig" writes the calibration (default: the `--rig` file, else `rig.toml`).
    #[arg(long, value_name = "FILE")]
    rig_out: Option<PathBuf>,
    /// The boards' addresses (e.g. the simulation's `[::1]:5009,[::1]:5010`); default: every
    /// board that answers on the link-local networks.
    #[arg(long, value_delimiter = ',', conflicts_with_all = ["replay", "sim"])]
    boards: Vec<SocketAddr>,
    /// Run the simulated rig in this process and track its boards: the scenario's TOML
    /// (`espion_sim::sim::Config`), or without one the default rig with a wand session
    /// (without `--rig`) or free markers (with it).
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
    /// Record every datagram of the live session into this file.
    #[arg(long, conflicts_with = "replay")]
    record: Option<PathBuf>,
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

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    let rig = match &args.rig {
        Some(p) => Rig::load(p).with_context(|| format!("reading {}", p.display()))?,
        None => Rig::default(),
    };
    let rig_path = args
        .rig_out
        .clone()
        .or_else(|| args.rig.clone())
        .unwrap_or_else(|| PathBuf::from("rig.toml"));
    let calibrated = !rig.cameras.is_empty();
    let (source, mode) = source(args, calibrated)?;
    let shared = Arc::new(Mutex::new(View::new(mode, rig.clone())));
    let pipeline = Pipeline::new(Config::default(), rig);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("espion-viewer")
            .with_inner_size([1600.0, 1000.0]),
        ..Default::default()
    };
    eframe::run_native(
        "espion-viewer",
        options,
        Box::new(move |cc| {
            let (tx, rx) = mpsc::channel();
            let worker = worker::spawn(source, pipeline, shared.clone(), rx, cc.egui_ctx.clone())?;
            Ok(Box::new(app::App::new(shared, tx, worker, rig_path)))
        }),
    )
    .map_err(|e| anyhow!("{e}"))
}

/// The source the arguments ask for, and how the window names it.
fn source(args: Args, calibrated: bool) -> Result<(Source, Mode)> {
    if let Some(path) = args.replay {
        let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
        let reader = Reader::new(file).with_context(|| format!("reading {}", path.display()))?;
        let truth = args
            .truth
            .map(|p| {
                let f = File::open(&p).with_context(|| format!("opening {}", p.display()))?;
                read_truth(std::io::BufReader::new(f))
                    .map(Box::new)
                    .with_context(|| format!("reading {}", p.display()))
            })
            .transpose()?;
        let mode = Mode::Replay {
            file: path,
            at_ns: 0,
            paused: args.paused,
            finished: false,
        };
        return Ok((
            Source::Replay {
                reader,
                paused: args.paused,
                truth,
            },
            mode,
        ));
    }
    let record = args
        .record
        .map(|p| -> Result<_> {
            let f = File::create(&p).with_context(|| format!("creating {}", p.display()))?;
            let header = record::Header {
                protocol: espion_proto::VERSION,
                start_unix_us: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_micros() as u64),
            };
            Ok((p, Writer::new(f, header)?))
        })
        .transpose()?;
    let recording = record.as_ref().map(|(p, _)| p.clone());
    let record = record.map(|(_, w)| w);
    if let Some(scenario) = args.sim {
        let cfg = match scenario {
            Some(p) => {
                let text =
                    fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
                sim::Config::from_toml(&text).with_context(|| format!("in {}", p.display()))?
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
        };
        return Ok((Source::Sim { sim, record }, mode));
    }
    let mut boards = args.boards;
    if boards.is_empty() {
        boards = find::discover(Duration::from_millis(300))
            .context("opening the ICMPv6 discovery sockets")?;
        if boards.is_empty() {
            bail!("no board answered on the link-local networks; give --boards");
        }
    }
    tracing::info!("boards: {boards:?}");
    let mode = Mode::Live {
        boards: boards.len(),
        recording,
        simulated: false,
    };
    Ok((Source::Live { boards, record }, mode))
}
