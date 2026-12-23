//! Talking to one board's management service ([`espion_proto::mgmt`]): a request is repeated until
//! it is answered.

use std::{
    fmt,
    io::{self, ErrorKind},
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

use espion_proto::mgmt::{CHUNK, MAX_DATAGRAM, Op, Refusal, Reply, Request, ToHost, checks};
use espion_server::link::addr::local_for;

use crate::boards::Board;

/// A request without an answer is sent again after this long. Longer than a flash sector takes.
const RESEND: Duration = Duration::from_millis(250);
/// How long a small request is repeated before the board counts as gone.
pub const PATIENCE: Duration = Duration::from_secs(3);

/// Why a request brought nothing.
#[derive(Debug)]
pub enum Fault {
    /// The board said no.
    Refused(Refusal),
    /// No answer in time.
    Silent,
    /// An answer to something else.
    Unexpected,
    Io(io::Error),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(why) => write!(f, "refused: {why}"),
            Self::Silent => f.write_str("no answer"),
            Self::Unexpected => f.write_str("an answer that does not fit the request"),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Fault {}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// The self-test's verdicts by check.
pub type Checks = Vec<(String, espion_proto::mgmt::Verdict)>;

/// A socket to one board.
pub struct Client {
    sock: UdpSocket,
    addr: SocketAddr,
    seq: u32,
    buf: [u8; MAX_DATAGRAM],
}

impl Client {
    pub fn open(addr: SocketAddr) -> io::Result<Self> {
        let sock = UdpSocket::bind(local_for(addr))?;
        sock.connect(addr)?;
        Ok(Self {
            sock,
            addr,
            // Not the numbers of an earlier socket on the same port.
            seq: crate::soak::random_u64() as u32,
            buf: [0; MAX_DATAGRAM],
        })
    }

    /// Sends a request once; its number. A send that fails (the link is down while the board
    /// restarts) counts as lost.
    pub(crate) fn send(&mut self, op: Op<'_>) -> u32 {
        self.seq = self.seq.wrapping_add(1);
        let mut buf = [0; MAX_DATAGRAM];
        let request = Request { seq: self.seq, op };
        let datagram = request.encode(&mut buf).expect("a request fits a datagram");
        let _ = self.sock.send(datagram);
        self.seq
    }

    /// Hands each datagram that arrives before `until` to `pick`, up to its first `Some`.
    pub(crate) fn receive<T>(
        &mut self,
        until: Instant,
        mut pick: impl FnMut(ToHost<'_>) -> Option<T>,
    ) -> io::Result<Option<T>> {
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.sock.set_read_timeout(Some(left))?;
            match self.sock.recv(&mut self.buf) {
                Ok(n) => {
                    if let Some(t) = ToHost::decode(&self.buf[..n]).ok().and_then(&mut pick) {
                        return Ok(Some(t));
                    }
                }
                // Refused and unreachable: ICMP errors while the board restarts.
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock
                            | ErrorKind::TimedOut
                            | ErrorKind::Interrupted
                            | ErrorKind::ConnectionRefused
                            | ErrorKind::HostUnreachable
                            | ErrorKind::NetworkUnreachable
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Asks until answered, for `patience` at most. `take` is given the answer, unless it is a
    /// refusal.
    pub fn ask<T>(
        &mut self,
        op: Op<'_>,
        patience: Duration,
        mut take: impl FnMut(Reply<'_>) -> Option<T>,
    ) -> Result<T, Fault> {
        let deadline = Instant::now() + patience;
        let first = self.seq.wrapping_add(1);
        while Instant::now() < deadline {
            let last = self.send(op);
            let until = deadline.min(Instant::now() + RESEND);
            let answer = self.receive(until, |d| match d {
                ToHost::Response(r) if r.seq.wrapping_sub(first) <= last.wrapping_sub(first) => {
                    Some(match r.reply {
                        Reply::Refused(why) => Err(Fault::Refused(why)),
                        reply => take(reply).ok_or(Fault::Unexpected),
                    })
                }
                _ => None,
            })?;
            if let Some(answer) = answer {
                return answer;
            }
        }
        Err(Fault::Silent)
    }

    /// Asks for something answered with [`Reply::Accepted`].
    pub fn order(&mut self, op: Op<'_>, patience: Duration) -> Result<(), Fault> {
        self.ask(op, patience, |r| (r == Reply::Accepted).then_some(()))
    }

    /// Who the board is and what it runs.
    pub fn hello(&mut self, patience: Duration) -> Result<Board, Fault> {
        let addr = self.addr;
        self.ask(Op::Hello, patience, |r| match r {
            Reply::Hello(h) => Some(Board::new(addr, &h)),
            _ => None,
        })
    }

    /// Sends the flash sector `bytes` of an image, at `at`, until it is written; the end of what
    /// is.
    pub fn sector(&mut self, at: u32, bytes: &[u8], patience: Duration) -> Result<u32, Fault> {
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline {
            let first = self.seq.wrapping_add(1);
            for (i, bytes) in bytes.chunks(CHUNK).enumerate() {
                self.send(Op::Data {
                    offset: at + (i * CHUNK) as u32,
                    bytes,
                });
            }
            let sent = self.seq.wrapping_sub(first);
            let until = deadline.min(Instant::now() + RESEND);
            let answer = self.receive(until, |d| match d {
                ToHost::Response(r) => match r.reply {
                    Reply::Progress { next } if next > at => Some(Ok(next)),
                    Reply::Refused(why) if r.seq.wrapping_sub(first) <= sent => {
                        Some(Err(Fault::Refused(why)))
                    }
                    _ => None,
                },
                ToHost::Log(_) => None,
            })?;
            if let Some(answer) = answer {
                return answer;
            }
        }
        Err(Fault::Silent)
    }

    /// The self-test's verdicts so far.
    pub fn checks(&mut self) -> Result<Checks, Fault> {
        let mut all = Checks::new();
        loop {
            let first = all.len() as u8;
            let (total, part) = self.ask(Op::Checks { first }, PATIENCE, |r| match r {
                Reply::Checks { total, entries } => {
                    let part: Checks = checks(entries)
                        .map(|c| (c.id.to_owned(), c.verdict))
                        .collect();
                    Some((total, part))
                }
                _ => None,
            })?;
            let more = !part.is_empty();
            all.extend(part);
            if !more || all.len() >= usize::from(total) {
                return Ok(all);
            }
        }
    }

    /// The saved crash report's bytes; empty without one.
    pub fn crash(&mut self) -> Result<Vec<u8>, Fault> {
        let mut all = Vec::new();
        loop {
            let offset = all.len() as u16;
            let (total, part) = self.ask(Op::Crash { offset }, PATIENCE, |r| match r {
                Reply::Crash { total, bytes } => Some((total, bytes.to_vec())),
                _ => None,
            })?;
            let more = !part.is_empty();
            all.extend(part);
            if !more || all.len() >= usize::from(total) {
                return Ok(all);
            }
        }
    }
}
