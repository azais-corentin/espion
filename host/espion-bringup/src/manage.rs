//! The commands of the management service. Each is for the boards chosen with `--board`, else
//! `ESPION_BOARDS`, else the only board there is.

use std::{net::SocketAddr, path::PathBuf, process::ExitCode, sync::atomic::AtomicBool};

use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use espion_bringup::{
    addr::scope_id,
    boards::{self, Board, Chosen, Pick, Place, Store, short},
    client::{Client, Fault, PATIENCE},
    crash,
    follow::{Event, follow},
    update::{self, Image, Outcome, Timing, each},
};
use espion_proto::mgmt::{ImageState, Op, OtherSlot, PEEK_WORDS_MAX, Record, Reply, Verdict};
use espion_server::link::addr as link_addr;

#[derive(Subcommand)]
pub enum Manage {
    /// Put a firmware image on the boards, all at once. Each keeps it only if it is reached and
    /// confirmed there, and goes back to its previous image otherwise. Exit code 0: every board
    /// chosen runs it.
    Update {
        /// The ELF file of cam-p4, or an image made from it with `espflash save-image`.
        file: PathBuf,
        /// Follow the boards' logs afterwards.
        #[arg(long)]
        follow: bool,
        #[command(flatten)]
        boards: Boards,
    },
    /// Follow the boards' logs from their boot on, across restarts, until Ctrl-C.
    Logs {
        /// Print the module of each line (for `level`).
        #[arg(long)]
        modules: bool,
        #[command(flatten)]
        boards: Boards,
    },
    /// What the boards run and how they are. Exit code 0: all answered and no check failed.
    Status {
        /// List every check, not only the failed ones.
        #[arg(long)]
        checks: bool,
        #[command(flatten)]
        boards: Boards,
    },
    /// Restart the boards (this runs the self-test again) and wait for them.
    Reboot {
        /// Into the previous firmware, in the other slot.
        #[arg(long)]
        previous: bool,
        #[command(flatten)]
        boards: Boards,
    },
    /// Set how much a module logs, until the next restart.
    Level {
        /// Module path or its beginning (`cam_p4::net`), or `all`.
        module: String,
        /// off, error, warn, info, debug or trace.
        #[arg(value_parser = level)]
        level: u8,
        #[command(flatten)]
        boards: Boards,
    },
    /// Flash the status LED for 10 s.
    Identify {
        #[command(flatten)]
        boards: Boards,
    },
    /// Read memory or registers. A peripheral whose clock is off may hang the board until its
    /// watchdog restarts it.
    Peek {
        /// Address, a multiple of 4 (hexadecimal with 0x).
        #[arg(value_parser = number)]
        address: u32,
        /// 32-bit words.
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=i64::from(PEEK_WORDS_MAX)))]
        words: u16,
        #[command(flatten)]
        boards: Boards,
    },
    /// Print the saved crash report.
    Crash {
        /// Then delete it from the board.
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        boards: Boards,
    },
    /// Forget a board this computer has seen, so that `all` no longer misses it.
    Forget {
        /// The end of its MAC, 78:74.
        board: String,
    },
}

#[derive(Args)]
pub struct Boards {
    /// The end of the board's MAC (78:74), repeatable, or `all`. Default: ESPION_BOARDS, else
    /// the only board found.
    #[arg(long = "board", value_name = "MAC_END")]
    board: Vec<String>,
    /// Look on this interface only.
    #[arg(long)]
    iface: Option<String>,
    /// Look at this address only, repeatable: `[fe80::…%IF]:5011`.
    #[arg(long, conflicts_with = "iface")]
    addr: Vec<String>,
}

fn level(s: &str) -> Result<u8, String> {
    ["off", "error", "warn", "info", "debug", "trace"]
        .iter()
        .position(|l| *l == s)
        .map(|i| i as u8)
        .ok_or_else(|| "off, error, warn, info, debug or trace".into())
}

fn number(s: &str) -> Result<u32, String> {
    let digits = s.replace('_', "");
    match digits.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => digits.parse(),
    }
    .map_err(|e| e.to_string())
}

impl Boards {
    fn find(&self, store: &Store) -> Result<Chosen> {
        let env = std::env::var("ESPION_BOARDS").ok();
        let pick = Pick::new(&self.board, env.as_deref())?;
        let (place, known) = if self.addr.is_empty() {
            let scopes = match &self.iface {
                Some(name) => vec![scope_id(name)?],
                None => link_addr::link_local_interfaces(),
            };
            if scopes.is_empty() {
                bail!("no interface has a link-local IPv6 address");
            }
            (Place::Link(scopes), store.known())
        } else {
            let addrs: Result<Vec<SocketAddr>, _> =
                self.addr.iter().map(|a| link_addr::parse(a)).collect();
            (Place::At(addrs?), Vec::new())
        };
        let found = boards::search(&place, &pick, &known)?;
        if matches!(place, Place::Link(_)) {
            store.remember(&found)?;
        }
        let chosen = pick.choose(&found, &known)?;
        for m in &chosen.missing {
            println!("[{m}] missing: no answer");
        }
        if chosen.boards.is_empty() {
            bail!("no board answered");
        }
        Ok(chosen)
    }
}

pub fn run(command: Manage) -> Result<ExitCode> {
    let store = Store::open()?;
    let good = match command {
        Manage::Update {
            file,
            follow,
            boards,
        } => {
            // First, so that a bad file is told at once.
            let image = Image::load(&file, &store)?;
            let chosen = boards.find(&store)?;
            let out = update::update_all(&chosen.boards, &image, &Timing::default(), &say);
            let good = report(&chosen, &out, &store);
            if follow {
                println!("following the log, Ctrl-C ends");
                logs(&chosen.boards, false, &store);
            }
            good
        }
        Manage::Logs { modules, boards } => {
            let chosen = boards.find(&store)?;
            logs(&chosen.boards, modules, &store);
            chosen.missing.is_empty()
        }
        Manage::Status { checks, boards } => {
            let chosen = boards.find(&store)?;
            let all = each(&chosen.boards, |b| status(b, checks));
            chosen.missing.is_empty() & print(&chosen.boards, all)
        }
        Manage::Reboot { previous, boards } => {
            let chosen = boards.find(&store)?;
            let out = each(&chosen.boards, |b| {
                update::restart(b, previous, &Timing::default(), &|text| say(b, text))
            });
            report(&chosen, &out, &store)
        }
        Manage::Level {
            module,
            level,
            boards,
        } => {
            let target = if module == "all" { "" } else { &module };
            order(&boards.find(&store)?, Op::Level { target, level })
        }
        Manage::Identify { boards } => order(&boards.find(&store)?, Op::Identify),
        Manage::Peek {
            address,
            words,
            boards,
        } => {
            let chosen = boards.find(&store)?;
            let all = each(&chosen.boards, |b| Ok((peek(b, address, words)?, true)));
            chosen.missing.is_empty() & print(&chosen.boards, all)
        }
        Manage::Crash { clear, boards } => {
            let chosen = boards.find(&store)?;
            let all = each(&chosen.boards, |b| {
                let mut c = Client::open(b.addr)?;
                let text = crash::show(&c.crash()?, &store);
                if clear {
                    c.order(Op::ClearCrash, PATIENCE)?;
                }
                Ok((text.unwrap_or_else(|| "no crash report\n".into()), true))
            });
            chosen.missing.is_empty() & print(&chosen.boards, all)
        }
        Manage::Forget { board } => {
            let gone = store.forget(&board)?;
            println!("forgot {}", boards::tag(gone));
            true
        }
    };
    Ok(if good {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn say(b: &Board, text: &str) {
    println!("[{}] {text}", b.tag());
}

/// Prints each board's text; whether all are good.
fn print(boards: &[Board], all: Vec<Result<(String, bool), Fault>>) -> bool {
    let mut good = true;
    for (b, r) in boards.iter().zip(all) {
        match r {
            Ok((text, fine)) => {
                good &= fine;
                for line in text.lines() {
                    say(b, line);
                }
            }
            Err(e) => {
                good = false;
                say(b, &e.to_string());
            }
        }
    }
    good
}

fn order(chosen: &Chosen, op: Op<'_>) -> bool {
    let all = each(&chosen.boards, |b| {
        Client::open(b.addr)?.order(op, PATIENCE)?;
        Ok(("done".into(), true))
    });
    chosen.missing.is_empty() & print(&chosen.boards, all)
}

/// One line per board, after everything; whether all are good.
fn report(chosen: &Chosen, out: &[Outcome], store: &Store) -> bool {
    println!();
    for (b, o) in chosen.boards.iter().zip(out) {
        match o {
            Outcome::Good { failed } if failed.is_empty() => say(b, "OK, no check failed"),
            Outcome::Good { failed } => {
                say(b, &format!("OK, but checks failed: {}", failed.join(", ")));
            }
            Outcome::RolledBack { why, crash } => {
                say(b, "ROLLED BACK: it runs its previous firmware again");
                if let Some(why) = why {
                    say(b, why);
                }
                let text = crash.as_deref().and_then(|c| crash::show(c, store));
                match text {
                    Some(text) => {
                        for line in text.lines() {
                            say(b, line);
                        }
                    }
                    None => say(
                        b,
                        "no crash report: it lost power, was reset from outside, or its image \
                         was damaged",
                    ),
                }
            }
            Outcome::Refused(why) => say(b, &format!("REFUSED: {why}")),
            Outcome::Interrupted => say(
                b,
                "INTERRUPTED: it restarted before the new firmware was selected; nothing changed",
            ),
            Outcome::OtherBuild(build) => {
                let build = short(build);
                say(
                    b,
                    &format!("OTHER BUILD: it runs {build}, which was not sent from here"),
                );
            }
            Outcome::Lost => say(b, "LOST: no answer any more"),
            Outcome::Failed(why) => say(b, &format!("FAILED: {why}")),
        }
    }
    for m in &chosen.missing {
        println!("[{m}] MISSING");
    }
    chosen.missing.is_empty() && out.iter().all(Outcome::is_good)
}

fn status(b: &Board, list: bool) -> Result<(String, bool), Fault> {
    let mut c = Client::open(b.addr)?;
    let mut s = format!(
        "{} build {} in slot {}, {}, up {:.0} s\n",
        b.version,
        short(&b.build),
        b.slot,
        match b.state {
            ImageState::Confirmed => "confirmed".into(),
            ImageState::Unconfirmed { left_ms } =>
                format!("NOT CONFIRMED, goes back in {} s", left_ms / 1000),
        },
        f64::from(b.uptime_ms) / 1e3,
    );
    let detail = c.ask(Op::Status, PATIENCE, |r| match r {
        Reply::Status(d) => Some((
            format!(
                "power {}, last restart: {}, {} crash restarts in a row, other slot: {}{}{}\n",
                if d.poe { "PoE" } else { "USB" },
                d.reset,
                d.crashes,
                match d.other {
                    OtherSlot::Empty => "empty",
                    OtherSlot::Confirmed => "good",
                    OtherSlot::Dropped => "given up",
                },
                if d.test_build {
                    ", TEST BUILD (boost or LEDs)"
                } else {
                    ""
                },
                if d.done { "" } else { ", still booting" },
            ),
            d.done,
        )),
        _ => None,
    });
    let done = match detail {
        Ok((text, done)) => {
            s += &text;
            done
        }
        Err(Fault::Refused(_)) => true,
        Err(e) => return Err(e),
    };
    if !b.updatable {
        s += "CAN'T BE UPDATED over Ethernet: flash it over USB (tools/flash-usb.sh)\n";
    }
    if b.crash {
        s += "a crash report is saved: `crash` prints it\n";
    }
    let checks = c.checks()?;
    let count = |v| checks.iter().filter(|(_, w)| *w == v).count();
    let failed = count(Verdict::Fail);
    s += &format!(
        "self-test: {} pass, {failed} fail, {} skip, {} info\n",
        count(Verdict::Pass),
        count(Verdict::Skip),
        count(Verdict::Info),
    );
    for (id, v) in &checks {
        if list || *v == Verdict::Fail {
            s += &format!("  {id}: {v:?}\n");
        }
    }
    Ok((s, failed == 0 && done))
}

fn peek(b: &Board, address: u32, words: u16) -> Result<String, Fault> {
    let bytes = Client::open(b.addr)?.ask(Op::Peek { address, words }, PATIENCE, |r| match r {
        Reply::Peek(bytes) => Some(bytes.to_vec()),
        _ => None,
    })?;
    let mut s = String::new();
    for (i, row) in bytes.chunks(16).enumerate() {
        s += &format!("{:08x}:", address as usize + 16 * i);
        for w in row.as_chunks().0 {
            s += &format!(" {:08x}", u32::from_le_bytes(*w));
        }
        s.push('\n');
    }
    Ok(s)
}

/// Prints the boards' logs, merged, until the process ends. A crash report made meanwhile is
/// printed when its board starts again; one from before is only mentioned.
fn logs(boards: &[Board], modules: bool, store: &Store) {
    each(boards, |b| {
        let mut known = None;
        let end = follow(b.addr, &AtomicBool::new(false), |e| match e {
            Event::Line(r) => say(b, &line(&r, modules)),
            Event::Boot(_) => {
                say(b, "--- log from its boot on");
                let report = Client::open(b.addr)
                    .map_err(Fault::from)
                    .and_then(|mut c| c.crash());
                let Ok(report) = report else { return };
                match &known {
                    None if !report.is_empty() => {
                        say(b, "--- a crash report is saved: `crash` prints it");
                    }
                    Some(k) if *k != report => {
                        for line in crash::show(&report, store).iter().flat_map(|t| t.lines()) {
                            say(b, line);
                        }
                    }
                    _ => {}
                }
                known = Some(report);
            }
            Event::Lost(n) => say(b, &format!("--- {n} lines lost")),
            Event::Refused(why) => say(b, &format!("--- no log: {why}")),
            Event::Silent => say(b, "--- no answer"),
            Event::Back => say(b, "--- answers again"),
        });
        if let Err(e) = end {
            say(b, &format!("--- {e}"));
        }
    });
}

fn line(r: &Record<'_>, modules: bool) -> String {
    let level = match r.level {
        1 => "ERROR",
        2 => "WARN",
        3 => "INFO",
        4 => "DEBUG",
        _ => "TRACE",
    };
    let module = if modules {
        format!("{} ", r.target)
    } else {
        String::new()
    };
    format!(
        "{:9.3} {level} - {module}{}",
        f64::from(r.t_ms) / 1e3,
        r.text
    )
}
