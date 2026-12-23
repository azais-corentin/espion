//! Following a board's log over Ethernet, across its restarts.
//!
//! The board pushes numbered lines to whoever asked in the last 3 s. A gap in the numbers is
//! asked for again; lines that still do not come are ones the board no longer has.

use std::{
    io,
    net::SocketAddr,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use espion_proto::mgmt::{Op, Record, Refusal, Reply, ToHost, records};

use crate::client::Client;

/// The subscription is renewed this often.
const RENEW: Duration = Duration::from_millis(1000);
/// A silent board is asked this often.
const KNOCK: Duration = Duration::from_millis(200);
/// Missing lines are asked for this often, and this many times.
const AGAIN: Duration = Duration::from_millis(50);
const TRIES: u32 = 8;
/// Without an answer for this long the board counts as silent.
const SILENT: Duration = Duration::from_millis(2500);

/// What happens on a followed board.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// The lines of this boot follow: at the start, and after each restart.
    Boot(u32),
    Line(Record<'a>),
    /// The board no longer has this many lines.
    Lost(u32),
    /// The board refuses to send its log; it is asked on.
    Refused(Refusal),
    /// No answer.
    Silent,
    /// It answers again.
    Back,
}

/// Hands the board's log to `on` until `stop`: from its boot on, or from the oldest line kept.
pub fn follow(
    addr: SocketAddr,
    stop: &AtomicBool,
    mut on: impl FnMut(Event<'_>),
) -> io::Result<()> {
    let mut c = Client::open(addr)?;
    let mut boot = None;
    // The next line wanted, and how often it was asked for.
    let mut next = 0;
    let mut tries = 0;
    let mut asked = Instant::now();
    let mut due = asked;
    let mut heard = asked;
    let mut silent = false;
    let mut refused = false;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= due {
            c.send(Op::Logs { from: next });
            tries += 1;
            asked = now;
            due = now + if silent { KNOCK } else { RENEW };
        }
        if !silent && heard.elapsed() > SILENT {
            silent = true;
            on(Event::Silent);
        }
        let got = c.receive(due.min(now + KNOCK), |d| {
            if let ToHost::Response(r) = &d
                && let Reply::Refused(why) = r.reply
                && !refused
            {
                refused = true;
                on(Event::Refused(why));
            }
            if let ToHost::Log(l) = d {
                refused = false;
                if boot != Some(l.boot) {
                    boot = Some(l.boot);
                    next = 0;
                    tries = 0;
                    on(Event::Boot(l.boot));
                }
                if l.first > next {
                    if tries <= TRIES {
                        due = due.min(asked + AGAIN);
                        return Some(());
                    }
                    on(Event::Lost(l.first - next));
                    next = l.first;
                }
                for (n, r) in (l.first..).zip(records(l.records)) {
                    if n == next {
                        on(Event::Line(r));
                        next += 1;
                        tries = 0;
                    }
                }
            }
            Some(())
        })?;
        if got.is_some() {
            heard = Instant::now();
            if silent {
                silent = false;
                on(Event::Back);
            }
        }
    }
    Ok(())
}
