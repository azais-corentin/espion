//! `espion-sim`: the simulated rig from the command line.
//!
//! - `run`: the boards live on `[::1]:5009..` in real time, until `quit` (or `--seconds`).
//!   Commands on stdin: `bump N`, `failover S`, `quit`.
//! - `record`: the deterministic session as fast as possible, written as an espion-server
//!   recording (`.esrec`) and its truth sidecar.

use std::{
    fs::File,
    io::{self, BufRead, BufWriter},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use clap::{Args, Parser, Subcommand};
use espion_calib::Mac;
use espion_sim::sim::{
    Config, Simulation,
    esrec::EsrecWriter,
    live::{LiveOptions, LiveSim},
    truth::TruthWriter,
};

#[derive(Parser)]
#[command(about = "Simulated espion camera boards seeing a simulated scene")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the boards live on UDP in real time.
    Run(RunArgs),
    /// Write the simulated session as a recording, as fast as possible.
    Record(RecordArgs),
}

#[derive(Args)]
struct Common {
    /// The scenario (TOML, `espion_sim::sim::Config`); defaults otherwise.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Length of the run, s (`run`: until `quit`; `record`: the scenario's `duration_s`).
    #[arg(long)]
    seconds: Option<f64>,
    /// Write the truth sidecar here.
    #[arg(long)]
    truth: Option<PathBuf>,
    /// Write the true calibration at the start here (`espion_calib::Rig` TOML).
    #[arg(long)]
    rig_out: Option<PathBuf>,
    /// Write what is known before calibration here: the nominal lens and the placements.
    #[arg(long)]
    nominal_rig_out: Option<PathBuf>,
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    common: Common,
    /// Board `i` listens on this address's port + `i`.
    #[arg(long, default_value = "[::1]:5009")]
    bind: SocketAddr,
}

#[derive(Args)]
struct RecordArgs {
    #[command(flatten)]
    common: Common,
    /// The recording.
    #[arg(long)]
    out: PathBuf,
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("espion-sim: {e}");
        std::process::exit(1);
    }
}

fn other(e: impl ToString) -> io::Error {
    io::Error::other(e.to_string())
}

fn create(path: &Path) -> io::Result<BufWriter<File>> {
    File::create(path)
        .map(BufWriter::new)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// The scenario, and the rig files it asks for.
fn prepare(c: &Common) -> io::Result<Config> {
    let mut cfg = match &c.config {
        Some(p) => Config::from_toml(&std::fs::read_to_string(p)?).map_err(other)?,
        None => Config::default(),
    };
    if let Some(s) = c.seconds {
        cfg.duration_s = s;
    }
    if c.rig_out.is_some() || c.nominal_rig_out.is_some() {
        let sim = Simulation::new(cfg.clone()).map_err(other)?;
        if let Some(p) = &c.rig_out {
            std::fs::write(p, sim.rig().rig().to_toml().map_err(other)?)?;
        }
        if let Some(p) = &c.nominal_rig_out {
            let rig = sim.rig().nominal(&cfg.rig);
            std::fs::write(p, rig.to_toml().map_err(other)?)?;
        }
    }
    Ok(cfg)
}

fn run(cli: Cli) -> io::Result<()> {
    match cli.command {
        Command::Run(a) => live(a),
        Command::Record(a) => record(a),
    }
}

fn live(a: RunArgs) -> io::Result<()> {
    let cfg = prepare(&a.common)?;
    let truth = match &a.common.truth {
        Some(p) => Some(Box::new(create(p)?) as Box<dyn io::Write + Send>),
        None => None,
    };
    let sim = LiveSim::start(
        cfg,
        LiveOptions {
            bind: a.bind,
            seconds: a.common.seconds,
            truth,
        },
    )?;
    for (i, (addr, mac)) in sim.addrs().iter().zip(sim.macs()).enumerate() {
        eprintln!("board {i}: {addr}, MAC {}", Mac(*mac));
    }
    eprintln!("commands: bump N, failover S, quit");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    // stdin closed (a background run): on until the end, or a signal.
    let mut input = true;
    loop {
        if sim.finished() {
            break;
        }
        if !input {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let line = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(l) => l,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                input = false;
                continue;
            }
        };
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["quit" | "q"] => break,
            ["bump", n] => match n.parse() {
                Ok(b) => match sim.bump(b) {
                    Ok(()) => eprintln!("bumped board {b} at frame {}", sim.now_k()),
                    Err(e) => eprintln!("{e}"),
                },
                Err(_) => eprintln!("bump N: N is a board index"),
            },
            ["failover", s] => match s.parse::<f64>() {
                Ok(s) if s >= 0.0 => {
                    sim.failover(s);
                    eprintln!("grandmaster down for {s} s from frame {}", sim.now_k());
                }
                _ => eprintln!("failover S: S is the outage in seconds"),
            },
            [] => {}
            _ => eprintln!("commands: bump N, failover S, quit"),
        }
    }
    sim.stop()
}

fn record(a: RecordArgs) -> io::Result<()> {
    let cfg = prepare(&a.common)?;
    let mut events = Simulation::new(cfg).map_err(other)?.into_events();
    let mut rec = EsrecWriter::new(create(&a.out)?, events.sim().host_clock())?;
    let mut truth = match &a.common.truth {
        Some(p) => Some(TruthWriter::new(
            create(p)?,
            &events.sim().truth(Vec::new()),
        )?),
        None => None,
    };
    let mut n = 0u64;
    while let Some(e) = events.next() {
        rec.event(&e)?;
        n += 1;
        for f in events.take_truth() {
            if let Some(t) = truth.as_mut() {
                t.frame(&f)?;
            }
        }
    }
    rec.finish()?;
    let frames = events.sim().next_k();
    let remaining = events.take_truth();
    let whole = events.into_truth();
    if let Some(mut t) = truth {
        for f in &remaining {
            t.frame(f)?;
        }
        t.finish(&whole)?;
    }
    eprintln!(
        "{n} datagrams of {frames} frames written to {}",
        a.out.display()
    );
    Ok(())
}
