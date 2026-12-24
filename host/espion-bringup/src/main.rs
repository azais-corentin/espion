//! espion-bringup: an espion-cam board from the host. The commands of its management service
//! ([`manage`]: `update`, `logs`, `status` …), and checks of the hardware against its UDP echo
//! service on port 7 and, in the `boost-test` image, its boost on port 5010.
//!
//! - `find`: the boards on the link and their MACs.
//! - `soak`: checked datagrams at a set rate for up to 30 s; PASS or FAIL.
//! - `ramp`: short soaks at rising rates up to the first loss.
//! - `boost`: the LED boost driven from stdin while a USB meter guards the input current.

mod manage;

use std::{
    io::{self, BufRead},
    net::UdpSocket,
    process::ExitCode,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use espion_bringup::{
    addr,
    boost::{self, Guard, Limits, Phase},
    find,
    meter::{self, Meter},
    pattern::Sizes,
    plot::{Plot, Point},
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
    #[command(flatten)]
    Manage(manage::Manage),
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
    /// Drive the LED boost of a board running cam-p4's `boost-test` image (UDP 5010), with an
    /// FNIRSI FNB48S/FNB48P on the board's USB input guarding the current. Commands on stdin,
    /// one per line: `duty <fraction>` (ramps up from the present duty), `start` (steady high
    /// from shutdown, FW-8), `off`, `quit`. The first 2 s, with the boost off, make the
    /// baseline; a current above the phase's limit twice in a row turns the boost off and
    /// refuses further commands.
    Boost {
        #[command(flatten)]
        target: Target,
        /// The meter's hidraw device, `auto` to find it by its USB ID, or `none` to run
        /// without the guard.
        #[arg(long, default_value = "auto")]
        meter: String,
        /// Allowed input above the baseline while off or holding a set point, mA.
        #[arg(long, default_value_t = 40.0)]
        hold_rise_ma: f64,
        /// Allowed input above the baseline while ramping, mA.
        #[arg(long, default_value_t = 150.0)]
        ramp_rise_ma: f64,
        /// Ceiling during the first second of a `start`, mA.
        #[arg(long, default_value_t = 1600.0)]
        start_peak_ma: f64,
        /// Also serve a live plot of LED_K and the input current at this address
        /// (e.g. 127.0.0.1:8766), with buttons that send the same commands.
        #[arg(long)]
        plot: Option<std::net::SocketAddr>,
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
        Command::Manage(command) => manage::run(command),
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
        Command::Boost {
            target,
            meter,
            hold_rise_ma,
            ramp_rise_ma,
            start_peak_ma,
            plot,
        } => run_boost(
            &target,
            &meter,
            plot,
            Limits {
                hold_rise: hold_rise_ma / 1e3,
                ramp_rise: ramp_rise_ma / 1e3,
                start_peak: start_peak_ma / 1e3,
                start_window: Duration::from_secs(1),
                settle: Duration::from_millis(500),
            },
        ),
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

/// One line of the `boost` session's own output, timestamped from its start.
fn say(t0: Instant, line: &str) {
    println!("{:7.2}s  {line}", t0.elapsed().as_secs_f64());
}

fn run_boost(
    t: &Target,
    meter_arg: &str,
    plot_at: Option<std::net::SocketAddr>,
    limits: Limits,
) -> Result<ExitCode> {
    let mut addr = target(t)?;
    addr.set_port(boost::PORT);
    let sock = UdpSocket::bind(if addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })?;
    sock.connect(addr)?;
    sock.set_nonblocking(true)?;
    let meter = match meter_arg {
        "none" => None,
        "auto" => Some(Meter::open(meter::find()?)?),
        path => Some(Meter::open(path.into()).with_context(|| format!("--meter {path}"))?),
    };
    let t0 = Instant::now();
    match &meter {
        Some(m) => say(
            t0,
            &format!(
                "meter {}; baseline over the first 2 s, boost off",
                m.path.display()
            ),
        ),
        None => say(t0, "no meter: the current is NOT guarded"),
    }
    let (cmd_tx, cmds) = mpsc::channel::<String>();
    let plot = match plot_at {
        Some(at) => {
            let p = Plot::serve(at, cmd_tx.clone()).with_context(|| format!("--plot {at}"))?;
            say(t0, &format!("live plot on http://{}/", p.addr));
            Some(p)
        }
        None => None,
    };
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if cmd_tx.send(line).is_err() {
                break;
            }
        }
    });
    let send = |cmd: &str| {
        if let Err(e) = sock.send(cmd.as_bytes()) {
            eprintln!("send {cmd:?}: {e}");
        }
    };
    send("off");
    let mut guard = Guard::new(limits, t0);
    let mut aborted: Option<String> = None;
    let mut last_ping = t0;
    let mut last_print = t0;
    let mut last_reply: Option<(Instant, boost::Reply)> = None;
    let (mut sum, mut n, mut window_peak) = (0.0f64, 0u32, 0.0f64);
    let mut volts = 0.0;
    // The plot's input current: the mean since its last point.
    let (mut point_sum, mut point_n) = (0.0f64, 0u32);
    // The hard start's figures: start time, peak, charge above the baseline (A·s).
    let mut start: Option<(Instant, f64, f64)> = None;
    let mut buf = [0u8; 256];
    loop {
        // Meter samples through the guard.
        if let Some(m) = &meter {
            while let Ok(s) = m.samples.try_recv() {
                sum += s.amps;
                n += 1;
                window_peak = window_peak.max(s.amps);
                volts = s.volts;
                point_sum += s.amps;
                point_n += 1;
                if let (Some((at, peak, charge)), Some(base)) = (start.as_mut(), guard.base())
                    && s.at.saturating_duration_since(*at) < Duration::from_millis(1500)
                {
                    *peak = peak.max(s.amps);
                    *charge += (s.amps - base).max(0.0) * meter::SAMPLE_PERIOD.as_secs_f64();
                }
                if aborted.is_none()
                    && let Some(why) = guard.sample(s)
                {
                    for _ in 0..3 {
                        send("off");
                    }
                    say(t0, &format!("ABORT, boost off: {why}"));
                    aborted = Some(why);
                }
            }
        }
        // Replies move the guard's phase.
        while let Ok(len) = sock.recv(&mut buf) {
            let text = String::from_utf8_lossy(&buf[..len]);
            let Some(r) = boost::parse(&text) else {
                say(t0, &format!("unexpected reply: {text}"));
                continue;
            };
            if let Some(e) = &r.error {
                say(t0, &format!("board refused: {e}"));
            }
            let now = Instant::now();
            let starting = guard.phase() == Phase::Start
                && start.is_some_and(|(at, _, _)| at.elapsed() < limits.start_window);
            match r.state.as_str() {
                "off" => guard.set_phase(Phase::Off, now),
                "ramp" => guard.set_phase(Phase::Ramp, now),
                "on" if !starting => guard.set_phase(Phase::Hold, now),
                _ => {}
            }
            if let Some(p) = &plot {
                p.push(&Point {
                    t: t0.elapsed().as_secs_f64(),
                    state: r.state.clone(),
                    duty: f64::from(r.duty) / f64::from(boost::PERIOD),
                    target: f64::from(r.target) / f64::from(boost::PERIOD),
                    ledk_mv: r.ledk_mv,
                    pin_mv: r.pin_mv,
                    in_ma: (point_n > 0).then(|| point_sum / f64::from(point_n) * 1e3),
                    phase: format!("{:?}", guard.phase()),
                    aborted: aborted.clone(),
                });
                (point_sum, point_n) = (0.0, 0);
            }
            last_reply = Some((now, r));
        }
        // Commands.
        match cmds.try_recv() {
            Ok(line) => {
                let line = line.trim();
                let mut words = line.split_ascii_whitespace();
                match (words.next(), words.next()) {
                    (Some("quit"), _) => break,
                    (Some("off"), None) => {
                        send("off");
                        say(t0, "> off");
                    }
                    (Some("duty" | "start"), _) if aborted.is_some() => {
                        say(t0, "refused: aborted earlier; quit and look first");
                    }
                    (Some("duty" | "start"), _) if meter.is_some() && guard.base().is_none() => {
                        say(t0, "refused: the baseline is not taken yet");
                    }
                    (Some("duty"), Some(f)) => match f.parse::<f64>().ok().and_then(boost::ticks) {
                        Some(ticks) => {
                            send(&format!("duty {ticks}"));
                            guard.set_phase(Phase::Ramp, Instant::now());
                            say(t0, &format!("> duty {ticks}/{}", boost::PERIOD));
                        }
                        None => say(t0, "duty takes a fraction in (0, 1]"),
                    },
                    (Some("start"), None) => {
                        let now = Instant::now();
                        guard.set_phase(Phase::Start, now);
                        start = Some((now, 0.0, 0.0));
                        send("start");
                        say(t0, "> start (steady high from shutdown)");
                    }
                    (None, _) => {}
                    _ => say(t0, &format!("unknown command: {line}")),
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => break,
        }
        // Keep the board's watchdog fed (and the plot at 20 points a second); after an abort
        // only `off`.
        if last_ping.elapsed() >= Duration::from_millis(50) {
            last_ping = Instant::now();
            send(if aborted.is_some() { "off" } else { "ping" });
        }
        if let Some((at, peak, charge)) = start
            && at.elapsed() >= Duration::from_millis(1500)
        {
            say(
                t0,
                &format!(
                    "start: input peak {:.0} mA, {:.1} mC above the baseline in 1.5 s",
                    peak * 1e3,
                    charge * 1e3
                ),
            );
            start = None;
        }
        if last_print.elapsed() >= Duration::from_millis(500) {
            last_print = Instant::now();
            let board = match &last_reply {
                Some((at, r)) if at.elapsed() < Duration::from_secs(1) => format!(
                    "{:4} duty {:.3} target {:.3} LED_K {:5} mV",
                    r.state,
                    f64::from(r.duty) / f64::from(boost::PERIOD),
                    f64::from(r.target) / f64::from(boost::PERIOD),
                    r.ledk_mv
                ),
                _ => "no reply from the board for 1 s".into(),
            };
            let input = match (n, guard.base()) {
                (0, _) => String::new(),
                (n, base) => format!(
                    "  in {:6.1} mA (peak {:6.1}{}) at {volts:.3} V",
                    sum / f64::from(n) * 1e3,
                    window_peak * 1e3,
                    base.map(|b| format!(", base {:.1}", b * 1e3))
                        .unwrap_or_default()
                ),
            };
            say(t0, &format!("{board}{input}  [{:?}]", guard.phase()));
            (sum, n, window_peak) = (0.0, 0, 0.0);
        }
        thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..3 {
        send("off");
    }
    say(t0, "boost off, session ended");
    Ok(match aborted {
        Some(_) => ExitCode::FAILURE,
        None => ExitCode::SUCCESS,
    })
}
