//! The soak: datagrams paced at a set rate to the board's echo service, every echo checked byte
//! for byte ([`crate::pattern`]).
//!
//! A send thread paces the datagrams; a receive thread checks the echoes and counts them; the
//! calling thread reports once a second. After the last datagram the receiver keeps listening
//! for [`Config::drain`], then every datagram that has not come back is lost.
//!
//! The rate counts UDP payload bits (the datagrams' sizes), not the Ethernet frames around them.

use std::{
    fs,
    io::{self, ErrorKind},
    net::{SocketAddr, UdpSocket},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use socket2::{Domain, Socket, Type};

use espion_server::link::addr;

use crate::pattern::{self, Corrupt, Sizes};

/// Longest soak: the bring-up tool never loads the link for longer.
pub const MAX_DURATION: Duration = Duration::from_secs(30);

/// How long the receiver keeps listening after the last datagram, by default.
pub const DRAIN: Duration = Duration::from_millis(500);

/// Send times kept for the round-trip times, by sequence number modulo this many.
const RING: usize = 1 << 18;

/// The socket's receive buffer asked for (the kernel caps it at `net.core.rmem_max`).
const RCVBUF: usize = 8 << 20;

/// How long a blocked receive waits before looking at the stop flag.
const RECV_POLL: Duration = Duration::from_millis(20);

/// Linux's `ENOBUFS`: the interface's queue is full; the datagram is sent again.
const ENOBUFS: i32 = 105;

/// One soak.
#[derive(Debug, Clone)]
pub struct Config {
    /// The echo service.
    pub addr: SocketAddr,
    /// How long datagrams are sent, at most [`MAX_DURATION`].
    pub duration: Duration,
    /// Payload rate, Mbit/s.
    pub rate_mbit: f64,
    /// Datagram sizes, drawn per datagram.
    pub sizes: Sizes,
    /// How long the echoes are waited for after the last datagram.
    pub drain: Duration,
}

/// Round-trip times.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rtt {
    pub min: Duration,
    pub mean: Duration,
    pub max: Duration,
}

/// One second of a soak.
#[derive(Debug, Clone, PartialEq)]
pub struct Interval {
    /// Seconds since the start, at the end of this interval.
    pub second: u32,
    /// Payload rate sent and received in this interval, Mbit/s.
    pub tx_mbit: f64,
    pub rx_mbit: f64,
    /// Datagrams sent and received in this interval.
    pub tx_datagrams: u64,
    pub rx_datagrams: u64,
    /// Since the start: datagrams sent more than a second ago that have not come back.
    pub lost: u64,
    /// Since the start.
    pub corrupt: u64,
    pub out_of_order: u64,
    pub duplicates: u64,
    /// Of the echoes received in this interval.
    pub rtt: Option<Rtt>,
}

/// The whole soak.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// The run id in every datagram's header.
    pub run: u32,
    /// Sending time.
    pub duration: Duration,
    /// The rate asked for, Mbit/s.
    pub rate_mbit: f64,
    pub sent: u64,
    /// Datagrams that came back, each once (corrupt ones included).
    pub received: u64,
    /// Datagrams that never came back.
    pub lost: u64,
    pub corrupt: u64,
    /// Echoes that came after one with a higher sequence number.
    pub out_of_order: u64,
    /// Echoes of a datagram that had already come back.
    pub duplicates: u64,
    /// Payload rates over the sending time, Mbit/s.
    pub tx_mbit: f64,
    pub rx_mbit: f64,
    pub rtt: Option<Rtt>,
    /// The first corrupt echo.
    pub first_corrupt: Option<Corrupt>,
    /// The address answered "port unreachable" this many times (no echo service there).
    pub refused: u64,
    /// This computer's UDP/IPv6 receive-buffer drops during the soak (all sockets:
    /// `Udp6RcvbufErrors` in `/proc/net/snmp6`); `None` where it can't be read.
    pub host_drops: Option<u64>,
    /// Why sending stopped early.
    pub send_error: Option<String>,
    /// Why receiving stopped early.
    pub recv_error: Option<String>,
}

impl Summary {
    /// PASS: something was sent, nothing stopped early, 0 corrupt and 0 lost.
    pub fn passed(&self) -> bool {
        self.reasons().is_empty()
    }

    /// Why the soak failed, one line each; empty when it passed.
    pub fn reasons(&self) -> Vec<String> {
        let mut r = Vec::new();
        if let Some(e) = &self.send_error {
            r.push(format!("sending failed: {e}"));
        }
        if let Some(e) = &self.recv_error {
            r.push(format!("receiving failed: {e}"));
        }
        if self.sent == 0 {
            r.push("nothing was sent".into());
            return r;
        }
        if self.received == 0 {
            let why = if self.refused > 0 {
                "the address answered \"port unreachable\": no echo service there"
            } else {
                "no echo came back: wrong address or interface, or the board is not running \
                 the bring-up firmware"
            };
            r.push(format!("all {} datagrams lost; {why}", self.sent));
            return r;
        }
        if self.corrupt > 0 {
            let first = self
                .first_corrupt
                .map(|c| format!("; first: {c}"))
                .unwrap_or_default();
            r.push(format!("{} corrupt{first}", self.corrupt));
        }
        if self.lost > 0 {
            let mut line = format!(
                "{} of {} lost ({:.3} %): above the rate the link sustains, or dropped \
                 (`ramp` measures the rate)",
                self.lost,
                self.sent,
                100.0 * self.lost as f64 / self.sent as f64
            );
            if let Some(d) = self.host_drops.filter(|&d| d > 0) {
                line += &format!("; this computer dropped {d} on full receive buffers");
            }
            r.push(line);
        }
        r
    }

    /// The sender reached less than 95 % of the rate asked for (this computer's limit, not
    /// the board's).
    pub fn rate_short(&self) -> bool {
        self.tx_mbit < 0.95 * self.rate_mbit
    }
}

/// Runs one soak, calling `on_interval` once a second.
pub fn run(cfg: &Config, mut on_interval: impl FnMut(&Interval)) -> io::Result<Summary> {
    if cfg.duration > MAX_DURATION || cfg.duration.is_zero() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("a soak lasts up to {} s", MAX_DURATION.as_secs()),
        ));
    }
    if !(cfg.rate_mbit.is_finite() && cfg.rate_mbit > 0.0) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "the rate must be above 0 Mbit/s",
        ));
    }
    let sock = open(cfg.addr)?;
    let rx_sock = sock.try_clone()?;
    rx_sock.set_read_timeout(Some(RECV_POLL))?;
    let host_drops_before = udp6_rcvbuf_errors();

    let shared = Shared {
        run: random_u32(),
        start: Instant::now(),
        sent: AtomicU64::new(0),
        sent_bytes: AtomicU64::new(0),
        ring: (0..RING).map(|_| AtomicU64::new(u64::MAX)).collect(),
        stop: AtomicBool::new(false),
        rx: Mutex::new(Rx::default()),
    };
    let shared = &shared;

    let send_error = thread::scope(|s| {
        let sender = s.spawn(move || send(shared, &sock, cfg));
        let receiver = s.spawn(move || receive(shared, &rx_sock));

        // Once a second: rates and counts of the second, lost counted for the datagrams sent
        // before the previous tick (a second to come back).
        let mut prev = Snapshot::default();
        let mut sent_a_second_ago = 0;
        for second in 1u32.. {
            let at = Duration::from_secs(second.into());
            if at > cfg.duration {
                break;
            }
            thread::sleep(at.saturating_sub(shared.start.elapsed()));
            let sent = shared.sent.load(Ordering::Acquire);
            let sent_bytes = shared.sent_bytes.load(Ordering::Acquire);
            let mut rx = shared.rx.lock().unwrap();
            rx.scan_to(sent_a_second_ago);
            let iv = Interval {
                second,
                tx_mbit: mbit(sent_bytes - prev.sent_bytes, Duration::from_secs(1)),
                rx_mbit: mbit(rx.bytes - prev.rx_bytes, Duration::from_secs(1)),
                tx_datagrams: sent - prev.sent,
                rx_datagrams: rx.datagrams - prev.rx_datagrams,
                lost: rx.missing,
                corrupt: rx.corrupt,
                out_of_order: rx.out_of_order,
                duplicates: rx.duplicates,
                rtt: rx.interval_rtt.take(),
            };
            prev = Snapshot {
                sent,
                sent_bytes,
                rx_bytes: rx.bytes,
                rx_datagrams: rx.datagrams,
            };
            drop(rx);
            sent_a_second_ago = sent;
            on_interval(&iv);
        }

        let send_error = sender.join().expect("sender thread").err();
        thread::sleep(cfg.drain);
        shared.stop.store(true, Ordering::Release);
        receiver.join().expect("receiver thread");
        send_error
    });

    let host_drops = host_drops_before
        .zip(udp6_rcvbuf_errors())
        .map(|(a, b)| b.saturating_sub(a));
    let sent = shared.sent.load(Ordering::Acquire);
    let sent_bytes = shared.sent_bytes.load(Ordering::Acquire);
    let rx = shared.rx.lock().unwrap();
    Ok(Summary {
        run: shared.run,
        duration: cfg.duration,
        rate_mbit: cfg.rate_mbit,
        sent,
        received: rx.unique,
        lost: sent.saturating_sub(rx.unique),
        corrupt: rx.corrupt,
        out_of_order: rx.out_of_order,
        duplicates: rx.duplicates,
        tx_mbit: mbit(sent_bytes, cfg.duration),
        rx_mbit: mbit(rx.bytes, cfg.duration),
        rtt: rx.total_rtt.get(),
        first_corrupt: rx.first_corrupt,
        refused: rx.refused,
        host_drops,
        send_error: send_error.map(|e| e.to_string()),
        recv_error: rx.error.clone(),
    })
}

/// What the soak's threads share.
struct Shared {
    run: u32,
    start: Instant,
    /// Datagrams sent so far: the next sequence number.
    sent: AtomicU64,
    sent_bytes: AtomicU64,
    /// Per sequence number modulo [`RING`]: the sequence number (high 32 bits) and its send
    /// time in µs since `start` (low 32 bits), written before the datagram leaves.
    ring: Box<[AtomicU64]>,
    stop: AtomicBool,
    rx: Mutex<Rx>,
}

impl Shared {
    fn now_us(&self) -> u32 {
        self.start.elapsed().as_micros() as u32
    }
}

#[derive(Default)]
struct Snapshot {
    sent: u64,
    sent_bytes: u64,
    rx_bytes: u64,
    rx_datagrams: u64,
}

/// The receiver's counts.
#[derive(Default)]
struct Rx {
    /// One bit per sequence number: its echo came back.
    seen: Vec<u64>,
    /// Sequence numbers that came back, each once.
    unique: u64,
    /// Every echo, its payload bytes.
    datagrams: u64,
    bytes: u64,
    corrupt: u64,
    out_of_order: u64,
    duplicates: u64,
    /// One past the highest sequence number received.
    next: u64,
    first_corrupt: Option<Corrupt>,
    refused: u64,
    error: Option<String>,
    /// Sequence numbers below this have been looked at for loss; `missing` of them had not
    /// come back (less those that came back since).
    scanned: u64,
    missing: u64,
    interval_rtt: RttAcc,
    total_rtt: RttAcc,
}

impl Rx {
    fn is_seen(&self, seq: u64) -> bool {
        self.seen
            .get((seq / 64) as usize)
            .is_some_and(|w| w >> (seq % 64) & 1 == 1)
    }

    /// Echo `seq` came back; `false` when it had already.
    fn mark(&mut self, seq: u64) -> bool {
        if self.is_seen(seq) {
            self.duplicates += 1;
            return false;
        }
        let word = (seq / 64) as usize;
        if word >= self.seen.len() {
            self.seen.resize(word + 1, 0);
        }
        self.seen[word] |= 1 << (seq % 64);
        self.unique += 1;
        if seq < self.scanned {
            self.missing -= 1;
        }
        if seq < self.next {
            self.out_of_order += 1;
        } else {
            self.next = seq + 1;
        }
        true
    }

    fn corrupt(&mut self, c: Corrupt) {
        self.corrupt += 1;
        self.first_corrupt.get_or_insert(c);
    }

    fn scan_to(&mut self, end: u64) {
        while self.scanned < end {
            if !self.is_seen(self.scanned) {
                self.missing += 1;
            }
            self.scanned += 1;
        }
    }
}

/// Round-trip times accumulated, in µs.
#[derive(Default)]
struct RttAcc {
    n: u64,
    sum: u64,
    min: u32,
    max: u32,
}

impl RttAcc {
    fn add(&mut self, us: u32) {
        if self.n == 0 || us < self.min {
            self.min = us;
        }
        self.max = self.max.max(us);
        self.sum += u64::from(us);
        self.n += 1;
    }

    fn get(&self) -> Option<Rtt> {
        let us = |v: u64| Duration::from_micros(v);
        (self.n > 0).then(|| Rtt {
            min: us(self.min.into()),
            mean: us(self.sum / self.n),
            max: us(self.max.into()),
        })
    }

    fn take(&mut self) -> Option<Rtt> {
        let r = self.get();
        *self = Self::default();
        r
    }
}

/// A UDP socket connected to `addr` (so only its datagrams come in, and its "port
/// unreachable" comes back as an error), with a large receive buffer.
fn open(addr: SocketAddr) -> io::Result<UdpSocket> {
    let sock = Socket::new(Domain::for_address(addr), Type::DGRAM, None)?;
    // Best effort: the kernel caps it, and a smaller buffer shows up as host drops.
    let _ = sock.set_recv_buffer_size(RCVBUF);
    sock.bind(&addr::local_for(addr).into())?;
    sock.connect(&addr.into())?;
    Ok(sock.into())
}

/// Sends the datagrams paced at the rate until the duration is over. A late sender catches up
/// by at most a millisecond's worth (two datagrams at least), so a stall never turns into a
/// long burst.
fn send(sh: &Shared, sock: &UdpSocket, cfg: &Config) -> io::Result<()> {
    let bytes_per_s = cfg.rate_mbit * 1e6 / 8.0;
    let max_backlog = (bytes_per_s / 1000.0).max(2.0 * cfg.sizes.max() as f64);
    let mut buf = [0u8; espion_proto::cam::MAX_DATAGRAM];
    let mut paced = 0.0_f64;
    let mut seq: u32 = 0;
    let mut bytes = 0u64;
    loop {
        let elapsed = sh.start.elapsed();
        if elapsed >= cfg.duration {
            return Ok(());
        }
        let due = elapsed.as_secs_f64() * bytes_per_s;
        paced = paced.max(due - max_backlog);
        if paced > due {
            let wait = Duration::from_secs_f64((paced - due) / bytes_per_s);
            thread::sleep(wait.min(cfg.duration - elapsed));
            continue;
        }
        let len = cfg.sizes.pick(sh.run, seq);
        let datagram = &mut buf[..len];
        pattern::fill(sh.run, seq, datagram);
        sh.ring[seq as usize % RING].store(
            u64::from(seq) << 32 | u64::from(sh.now_us()),
            Ordering::Release,
        );
        loop {
            match sock.send(datagram) {
                Ok(_) => break,
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock
                        || e.kind() == ErrorKind::Interrupted
                        || e.raw_os_error() == Some(ENOBUFS) =>
                {
                    thread::yield_now();
                }
                // An earlier datagram's "port unreachable", reported on this send: counted by
                // the receiver's side as well, this datagram goes again.
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                    sh.rx.lock().unwrap().refused += 1;
                    if sh.start.elapsed() >= cfg.duration {
                        return Ok(());
                    }
                }
                Err(e) => return Err(e),
            }
        }
        paced += len as f64;
        bytes += len as u64;
        seq = seq
            .checked_add(1)
            .ok_or_else(|| io::Error::other("sequence numbers exhausted"))?;
        sh.sent_bytes.store(bytes, Ordering::Release);
        sh.sent.store(seq.into(), Ordering::Release);
    }
}

/// Checks and counts the echoes until told to stop.
fn receive(sh: &Shared, sock: &UdpSocket) {
    let mut buf = [0u8; 2048];
    while !sh.stop.load(Ordering::Acquire) {
        let n = match sock.recv(&mut buf) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                sh.rx.lock().unwrap().refused += 1;
                continue;
            }
            Err(e) => {
                sh.rx.lock().unwrap().error = Some(e.to_string());
                return;
            }
        };
        let now = sh.now_us();
        let checked = pattern::check(sh.run, &buf[..n]);
        // A clean header naming a datagram that was never sent is corrupt too.
        let sent_tag = |seq: u32| {
            let v = sh.ring[seq as usize % RING].load(Ordering::Acquire);
            (v >> 32 == u64::from(seq)).then_some(v as u32)
        };
        let checked = checked.and_then(|seq| {
            let sent_at = sent_tag(seq);
            if sent_at.is_some() || u64::from(seq) < sh.sent.load(Ordering::Acquire) {
                Ok((seq, sent_at))
            } else {
                Err(Corrupt {
                    seq: None,
                    offset: pattern::HEADER_FIELDS_OFFSET,
                })
            }
        });
        let mut rx = sh.rx.lock().unwrap();
        rx.datagrams += 1;
        rx.bytes += n as u64;
        match checked {
            Ok((seq, sent_at)) => {
                if rx.mark(seq.into())
                    && let Some(t) = sent_at
                {
                    let rtt = now.wrapping_sub(t);
                    rx.interval_rtt.add(rtt);
                    rx.total_rtt.add(rtt);
                }
            }
            Err(c) => {
                if let Some(seq) = c.seq {
                    rx.mark(seq.into());
                }
                rx.corrupt(c);
            }
        }
    }
}

fn mbit(bytes: u64, over: Duration) -> f64 {
    bytes as f64 * 8.0 / 1e6 / over.as_secs_f64()
}

/// `Udp6RcvbufErrors` from `/proc/net/snmp6` (Linux).
fn udp6_rcvbuf_errors() -> Option<u64> {
    let text = fs::read_to_string("/proc/net/snmp6").ok()?;
    text.lines().find_map(|l| {
        let mut f = l.split_whitespace();
        (f.next()? == "Udp6RcvbufErrors").then(|| f.next()?.parse().ok())?
    })
}

/// A run id that differs between runs: std's per-process random hash keys, the time and the
/// process id.
pub(crate) fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let mut h = RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    h.write_u32(std::process::id());
    h.finish()
}

fn random_u32() -> u32 {
    random_u64() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loss_counts_late_echoes_back() {
        let mut rx = Rx::default();
        for seq in [0, 1, 3] {
            assert!(rx.mark(seq));
        }
        rx.scan_to(4);
        assert_eq!(rx.missing, 1);
        assert!(rx.mark(2));
        assert_eq!((rx.missing, rx.out_of_order), (0, 1));
        assert!(!rx.mark(2));
        assert_eq!((rx.unique, rx.duplicates), (4, 1));
    }

    #[test]
    fn rtt_accumulates() {
        let mut a = RttAcc::default();
        assert_eq!(a.get(), None);
        for us in [30, 10, 20] {
            a.add(us);
        }
        let us = Duration::from_micros;
        assert_eq!(
            a.take(),
            Some(Rtt {
                min: us(10),
                mean: us(20),
                max: us(30)
            })
        );
        assert_eq!(a.get(), None);
    }
}
