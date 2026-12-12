//! espion-bringup: the Ethernet checks of an espion-cam board running the bring-up firmware,
//! against its UDP echo service on port 7.
//!
//! - `find`: the boards on the link and their MACs.
//! - `soak`: checked datagrams at a set rate for up to 30 s; PASS or FAIL.
//! - `ramp`: short soaks at rising rates up to the first loss.

use std::{process::ExitCode, time::Duration};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use espion_bringup::{
    addr, find,
    pattern::Sizes,
    ramp::{self, Stop},
    soak::{self, Interval, Rtt, Summary},
};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the boards that answer UDP echo on port 7 of the link-local all-nodes group, each
    /// with the MAC its address is made from.
    Find {
        /// Look on this interface only; default: every interface with a link-local address.
        #[arg(long)]
        iface: Option<String>,
        /// How long to wait for answers.
        #[arg(long, default_value_t = 1000)]
        timeout_ms: u64,
    },
    /// Send checked datagrams at a set rate to a board and check every echo byte for byte.
    /// PASS: 0 corrupt and 0 lost.
    Soak {
        #[command(flatten)]
        target: Target,
        /// Sending time, seconds (at most 30).
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=30))]
        secs: u64,
        /// UDP payload rate, Mbit/s.
        #[arg(long, default_value_t = 50.0, value_parser = rate)]
        rate: f64,
        #[command(flatten)]
        sizes: SizesArg,
    },
    /// Soak for a few seconds at rising rates until a step loses or corrupts a datagram, and
    /// print the highest clean rate. At most 30 s in all.
    Ramp {
        #[command(flatten)]
        target: Target,
        /// First rate, Mbit/s.
        #[arg(long, default_value_t = 20.0, value_parser = rate)]
        start: f64,
        /// Rate added after each clean step, Mbit/s.
        #[arg(long, default_value_t = 10.0, value_parser = rate)]
        step: f64,
        /// Last rate tried, Mbit/s.
        #[arg(long, default_value_t = 90.0, value_parser = rate)]
        max: f64,
        /// Sending time of each step, seconds.
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=29))]
        secs_per_step: u64,
        #[command(flatten)]
        sizes: SizesArg,
    },
}

#[derive(clap::Args)]
struct Target {
    /// The board's echo address: `fe80::…%IF` (port 7), or `[ADDR%IF]:PORT`.
    #[arg(long)]
    addr: String,
    /// The interface of a link-local address given without one.
    #[arg(long)]
    iface: Option<String>,
}

#[derive(clap::Args)]
struct SizesArg {
    /// Datagram sizes, UDP payload bytes, drawn per datagram: MIN..MAX (both included,
    /// 20..1452) or N.
    #[arg(long, default_value_t = Sizes::default())]
    sizes: Sizes,
}

fn rate(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => Ok(v),
        _ => Err(format!("not a rate above 0 Mbit/s: {s}")),
    }
}

fn main() -> Result<ExitCode> {
    match Cli::parse().command {
        Command::Find { iface, timeout_ms } => run_find(iface.as_deref(), timeout_ms),
        Command::Soak {
            target,
            secs,
            rate,
            sizes,
        } => run_soak(&target, secs, rate, sizes.sizes),
        Command::Ramp {
            target,
            start,
            step,
            max,
            secs_per_step,
            sizes,
        } => run_ramp(&target, start, step, max, secs_per_step, sizes.sizes),
    }
}

fn run_find(iface: Option<&str>, timeout_ms: u64) -> Result<ExitCode> {
    let scopes = find::scopes(iface)?;
    if scopes.is_empty() {
        bail!("no interface has a link-local IPv6 address");
    }
    let search = find::find(&scopes, Duration::from_millis(timeout_ms))?;
    for b in &search.boards {
        let mac = match b.mac {
            Some(mac) => format!("MAC {}", addr::show_mac(mac)),
            None => "interface id not EUI-64: no MAC".into(),
        };
        println!("{}  {mac}", addr::show(b.addr.into()));
    }
    if search.boards.is_empty() {
        let icmp = match search.icmp_nodes {
            Some(n) => format!("{n} node(s) answered ICMPv6 echo; none answered on port 7"),
            None => "no unprivileged ICMPv6 socket here, so only the multicast datagram was \
                     sent, and a firewall may drop its answers"
                .into(),
        };
        eprintln!("no board found ({icmp})");
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

fn target(t: &Target) -> Result<std::net::SocketAddr> {
    addr::target(&t.addr, t.iface.as_deref()).with_context(|| format!("--addr {}", t.addr))
}

fn run_soak(t: &Target, secs: u64, rate: f64, sizes: Sizes) -> Result<ExitCode> {
    let addr = target(t)?;
    println!(
        "soak {}: {secs} s at {rate} Mbit/s, sizes {sizes} bytes",
        addr::show(addr)
    );
    let cfg = soak::Config {
        addr,
        duration: Duration::from_secs(secs),
        rate_mbit: rate,
        sizes,
        drain: soak::DRAIN,
    };
    let summary = soak::run(&cfg, print_interval)?;
    print_summary(&summary);
    Ok(if summary.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn run_ramp(
    t: &Target,
    start: f64,
    step: f64,
    max: f64,
    secs: u64,
    sizes: Sizes,
) -> Result<ExitCode> {
    let addr = target(t)?;
    if max < start {
        bail!("--max {max} is below --start {start}");
    }
    println!(
        "ramp {}: {start} to {max} Mbit/s by {step}, {secs} s a step, sizes {sizes} bytes",
        addr::show(addr)
    );
    let cfg = ramp::Config {
        addr,
        start_mbit: start,
        step_mbit: step,
        max_mbit: max,
        step: Duration::from_secs(secs),
        sizes,
        drain: soak::DRAIN,
    };
    let r = ramp::run(&cfg, |s| {
        let verdict = if s.passed() {
            "clean".to_owned()
        } else {
            format!("FAIL: {}", s.reasons().join("; "))
        };
        println!(
            "{:7.1} Mbit/s: tx {:6.2} rx {:6.2} Mbit/s, rtt {}  {verdict}",
            s.rate_mbit,
            s.tx_mbit,
            s.rx_mbit,
            show_rtt(s.rtt)
        );
        if s.rate_short() {
            println!("  this computer sent only {:.2} Mbit/s", s.tx_mbit);
        }
    })?;
    match r.stop {
        Stop::Failed => {}
        Stop::Max => println!("every rate up to {max} Mbit/s was clean"),
        Stop::TimeCap => println!(
            "stopped at the {} s cap before a step lost a datagram",
            ramp::MAX_TOTAL.as_secs()
        ),
    }
    Ok(match r.highest_clean() {
        Some(rate) => {
            println!("highest clean rate: {rate} Mbit/s");
            ExitCode::SUCCESS
        }
        None => {
            println!("highest clean rate: none (the first step failed)");
            ExitCode::FAILURE
        }
    })
}

fn show_rtt(rtt: Option<Rtt>) -> String {
    match rtt {
        Some(r) => format!(
            "{}/{}/{} µs",
            r.min.as_micros(),
            r.mean.as_micros(),
            r.max.as_micros()
        ),
        None => "-".into(),
    }
}

fn print_interval(iv: &Interval) {
    println!(
        "{:3} s  tx {:6.2} rx {:6.2} Mbit/s  {:6}/{:6} dgr  lost {}  corrupt {}  \
         out-of-order {}  dup {}  rtt min/mean/max {}",
        iv.second,
        iv.tx_mbit,
        iv.rx_mbit,
        iv.tx_datagrams,
        iv.rx_datagrams,
        iv.lost,
        iv.corrupt,
        iv.out_of_order,
        iv.duplicates,
        show_rtt(iv.rtt),
    );
}

fn print_summary(s: &Summary) {
    println!(
        "run {:08x}: sent {}, received {}, lost {}, corrupt {}, out-of-order {}, duplicates {}",
        s.run, s.sent, s.received, s.lost, s.corrupt, s.out_of_order, s.duplicates
    );
    println!(
        "tx {:.2} rx {:.2} Mbit/s over {} s, rtt min/mean/max {}",
        s.tx_mbit,
        s.rx_mbit,
        s.duration.as_secs(),
        show_rtt(s.rtt)
    );
    if let Some(c) = s.first_corrupt {
        println!("first corrupt: {c}");
    }
    if s.rate_short() {
        println!(
            "note: this computer sent only {:.2} of {} Mbit/s",
            s.tx_mbit, s.rate_mbit
        );
    }
    if s.passed() {
        println!("PASS");
    } else {
        for r in s.reasons() {
            println!("FAIL: {r}");
        }
    }
}
