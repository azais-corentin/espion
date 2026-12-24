//! The board's link: the socket, a line-rate limit (a token bucket of Ethernet bytes), loss,
//! and datagrams held back for a while ([`Late`]), sent in the order they fall due.

use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

use espion_proto::cam::{MAX_DATAGRAM, WIRE_OVERHEAD};

use super::{Late, LinkConfig};

/// Token bucket depth: datagrams the line-rate limit lets out back to back.
const BUCKET_DATAGRAMS: f64 = 8.0;

/// A datagram held back, due at `due` (`seq` keeps the order of equal instants).
struct Held {
    due: Instant,
    seq: u64,
    to: SocketAddr,
    data: Vec<u8>,
}

impl PartialEq for Held {
    fn eq(&self, other: &Self) -> bool {
        (self.due, self.seq) == (other.due, other.seq)
    }
}

impl Eq for Held {}

impl PartialOrd for Held {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Held {
    /// Reversed: the heap's top is the earliest due.
    fn cmp(&self, other: &Self) -> Ordering {
        (other.due, other.seq).cmp(&(self.due, self.seq))
    }
}

pub(super) struct Link {
    sock: UdpSocket,
    loss: f64,
    late: Option<Late>,
    rng: u64,
    /// Bytes per second of the line-rate limit.
    rate: Option<f64>,
    tokens: f64,
    refilled: Instant,
    held: BinaryHeap<Held>,
    /// Buffers of datagrams sent after being held, for reuse.
    pool: Vec<Vec<u8>>,
    seq: u64,
}

impl Link {
    pub fn new(sock: UdpSocket, cfg: &LinkConfig, now: Instant) -> Self {
        Self {
            sock,
            loss: cfg.loss.clamp(0.0, 1.0),
            late: cfg.late,
            rng: cfg.seed | 1,
            rate: cfg.mbps.map(|m| m * 1e6 / 8.0),
            tokens: 0.0,
            refilled: now,
            held: BinaryHeap::new(),
            pool: Vec::new(),
            seq: 0,
        }
    }

    /// Takes a whole datagram's line time from the bucket, or says how long until there is
    /// enough. Without a limit there always is.
    pub fn take_datagram(&mut self) -> Option<Duration> {
        let rate = self.rate?;
        let now = Instant::now();
        let cap = BUCKET_DATAGRAMS * (MAX_DATAGRAM + WIRE_OVERHEAD) as f64;
        self.tokens = (self.tokens + (now - self.refilled).as_secs_f64() * rate).min(cap);
        self.refilled = now;
        let need = (MAX_DATAGRAM + WIRE_OVERHEAD) as f64;
        if self.tokens >= need {
            self.tokens -= need;
            None
        } else {
            Some(Duration::from_secs_f64((need - self.tokens) / rate))
        }
    }

    /// Gives back the unused part of a datagram's line time taken for one of `n` bytes.
    pub fn refund(&mut self, n: usize) {
        if self.rate.is_some() {
            self.tokens += (MAX_DATAGRAM - n) as f64;
        }
    }

    /// Charges a datagram of `n` bytes sent outside the frame's pacing (answers, blobs): it
    /// may overdraw the bucket.
    pub fn charge(&mut self, n: usize) {
        if self.rate.is_some() {
            self.tokens -= (n + WIRE_OVERHEAD) as f64;
        }
    }

    /// The next draw in `0..1` (xorshift64).
    fn draw(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Sends `data` to `to`, unless the loss pattern drops it; a late one is held.
    pub fn transmit(&mut self, data: &[u8], to: SocketAddr) {
        if self.draw() < self.loss {
            return;
        }
        if let Some(late) = self.late
            && self.draw() < late.share
        {
            let hold = late.delay + late.spread.mul_f64(self.draw());
            let mut buf = self.pool.pop().unwrap_or_default();
            buf.clear();
            buf.extend_from_slice(data);
            self.seq += 1;
            self.held.push(Held {
                due: Instant::now() + hold,
                seq: self.seq,
                to,
                data: buf,
            });
            return;
        }
        // A full socket buffer on the receiver loses the datagram, as a full link would.
        let _ = self.sock.send_to(data, to);
    }

    /// Sends the held datagrams due by `now`, in the order they fall due.
    pub fn flush(&mut self, now: Instant) {
        while self.held.peek().is_some_and(|h| h.due <= now) {
            if let Some(h) = self.held.pop() {
                let _ = self.sock.send_to(&h.data, h.to);
                self.pool.push(h.data);
            }
        }
    }

    /// When the next held datagram falls due.
    pub fn next_due(&self) -> Option<Instant> {
        self.held.peek().map(|h| h.due)
    }
}
