//! UDP echo (RFC 862) on port [`PORT`]: every datagram goes back to its sender unchanged, up
//! to [`MAX_PAYLOAD`] bytes. The host tool `host/espion-bringup` finds the board with it (a
//! datagram to `ff02::1`, which smoltcp accepts without a group join) and soaks the link.
//!
//! A datagram goes back only if the socket's TX buffer has room at once; otherwise it is
//! dropped and counted ([`Counts::dropped`]), so a board that can't keep up shows it in its
//! own counters. The TX buffer is as large as the RX buffer, so that takes the runner falling
//! behind for a whole RX buffer.
//!
//! After [`IDLE`] without a datagram, a burst of traffic (a soak, a ramp, a `find`) ends:
//! `EVENT eth.echo` with its figures, then `eth.counters` again.

use core::cell::Cell;
use core::fmt;
use core::future::poll_fn;
use core::task::{Context, Poll};

use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_net::Stack;
use embassy_net::udp::{PacketMetadata, RecvError, UdpSocket};
use embassy_time::{Duration, Instant, with_timeout};
use static_cell::ConstStaticCell;

use crate::event;

/// The echo port (RFC 862).
pub const PORT: u16 = 7;
/// Largest payload: a 1500-byte IPv6 packet (40 bytes of IPv6 and 8 of UDP header).
pub const MAX_PAYLOAD: usize = 1452;
/// Bytes of each socket buffer (RX and TX).
const BUF_BYTES: usize = 32 * 1024;
/// Datagram slots of each socket buffer: a full buffer of 256-byte datagrams. With smaller
/// ones the slots run out first, and a datagram is dropped (counted on TX). smoltcp 0.13.1's
/// `send_to_with` panics when ring-wrap padding takes the last slot (poc-p4-stream README,
/// "The Ethernet driver", item 7); the echo sends with `poll_send_to` (smoltcp's `send_slice`),
/// which returns "buffer full" there instead.
const META: usize = BUF_BYTES / 256;
/// Quiet time that ends a burst.
const IDLE: Duration = Duration::from_secs(2);

static RX_META: ConstStaticCell<[PacketMetadata; META]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; META]);
static TX_META: ConstStaticCell<[PacketMetadata; META]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; META]);
static RX_BUF: ConstStaticCell<[u8; BUF_BYTES]> = ConstStaticCell::new([0; BUF_BYTES]);
static TX_BUF: ConstStaticCell<[u8; BUF_BYTES]> = ConstStaticCell::new([0; BUF_BYTES]);
static DATAGRAM: ConstStaticCell<[u8; MAX_PAYLOAD]> = ConstStaticCell::new([0; MAX_PAYLOAD]);

/// Echo counts since boot.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    /// Datagrams echoed.
    pub datagrams: u32,
    /// Their payload bytes.
    pub bytes: u64,
    /// Datagrams dropped for lack of TX room.
    pub dropped: u32,
    /// Datagrams not echoed for another reason: larger than [`MAX_PAYLOAD`], or a send error.
    pub refused: u32,
}

impl Counts {
    fn since(&self, earlier: &Counts) -> Counts {
        Counts {
            datagrams: self.datagrams.wrapping_sub(earlier.datagrams),
            bytes: self.bytes - earlier.bytes,
            dropped: self.dropped.wrapping_sub(earlier.dropped),
            refused: self.refused.wrapping_sub(earlier.refused),
        }
    }
}

static COUNTS: Mutex<Cell<Counts>> = Mutex::new(Cell::new(Counts {
    datagrams: 0,
    bytes: 0,
    dropped: 0,
    refused: 0,
}));

fn counts() -> Counts {
    critical_section::with(|cs| COUNTS.borrow(cs).get())
}

fn update(f: impl FnOnce(&mut Counts)) {
    critical_section::with(|cs| {
        let cell = COUNTS.borrow(cs);
        let mut c = cell.get();
        f(&mut c);
        cell.set(c);
    });
}

/// The counts and time of the previous [`rates`] call.
static LAST: Mutex<Cell<Option<(Instant, Counts)>>> = Mutex::new(Cell::new(None));

/// The counts since boot and the rates since the previous call (since boot on the first).
pub fn rates() -> Rates {
    let now = Instant::now();
    let total = counts();
    let (then, before) = critical_section::with(|cs| {
        LAST.borrow(cs)
            .replace(Some((now, total)))
            .unwrap_or((Instant::from_ticks(0), Counts::default()))
    });
    Rates {
        total,
        delta: total.since(&before),
        micros: (now - then).as_micros().max(1),
    }
}

/// See [`rates`].
pub struct Rates {
    total: Counts,
    delta: Counts,
    micros: u64,
}

impl fmt::Display for Rates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (t, d) = (&self.total, &self.delta);
        write!(
            f,
            "echo={}dg/{}B drop={} ref={} rate={}dg/s/{}kbit/s",
            t.datagrams,
            t.bytes,
            t.dropped,
            t.refused,
            u64::from(d.datagrams) * 1_000_000 / self.micros,
            d.bytes * 8_000 / self.micros
        )
    }
}

/// Spawns the echo service on `stack`. Once.
pub fn start(spawner: Spawner, stack: Stack<'static>) {
    let mut socket = UdpSocket::new(
        stack,
        RX_META.take(),
        RX_BUF.take(),
        TX_META.take(),
        TX_BUF.take(),
    );
    match socket.bind(PORT) {
        Ok(()) => spawner.spawn(task(socket).unwrap()),
        Err(e) => log::error!("eth.echo: bind to port {PORT} failed: {e:?}"),
    }
}

/// A burst in progress: when it started and the counts then.
struct Burst {
    start: Instant,
    last: Instant,
    before: Counts,
}

#[embassy_executor::task]
async fn task(socket: UdpSocket<'static>) -> ! {
    let buf = DATAGRAM.take();
    let mut burst: Option<Burst> = None;
    loop {
        let active = burst.is_some();
        let next = poll_fn(|cx| step(&socket, buf, &mut burst, cx));
        if !active {
            next.await;
        } else if with_timeout(IDLE, next).await.is_err()
            && let Some(b) = burst.take()
        {
            log_burst(&b);
            super::check_counters("after echo burst");
        }
    }
}

/// Echoes the next datagram, if one is there: back to the sender's address and port only, so
/// the reply's source is the board's own link-local address, also for a datagram sent to
/// ff02::1. Sent only if the socket's TX buffer has room now; counted either way. Not inlined,
/// so smoltcp's dequeue and enqueue stay out of the task's frame.
#[inline(never)]
fn step(
    socket: &UdpSocket<'_>,
    buf: &mut [u8],
    burst: &mut Option<Burst>,
    cx: &mut Context<'_>,
) -> Poll<()> {
    let (len, meta) = match socket.poll_recv_from(buf, cx) {
        Poll::Pending => return Poll::Pending,
        Poll::Ready(Ok(r)) => r,
        Poll::Ready(Err(RecvError::Truncated)) => {
            update(|c| c.refused = c.refused.wrapping_add(1));
            return Poll::Ready(());
        }
    };
    let now = Instant::now();
    match burst {
        Some(b) => b.last = now,
        None => {
            *burst = Some(Burst {
                start: now,
                last: now,
                before: counts(),
            })
        }
    }
    let sent = socket.poll_send_to(&buf[..len], meta.endpoint, cx);
    update(|c| match sent {
        Poll::Ready(Ok(())) => {
            c.datagrams = c.datagrams.wrapping_add(1);
            c.bytes += len as u64;
        }
        Poll::Pending => c.dropped = c.dropped.wrapping_add(1),
        Poll::Ready(Err(_)) => c.refused = c.refused.wrapping_add(1),
    });
    Poll::Ready(())
}

#[inline(never)]
fn log_burst(b: &Burst) {
    let d = counts().since(&b.before);
    let micros = (b.last - b.start).as_micros().max(1);
    event!(
        "eth.echo",
        "burst end: {} datagrams, {} B echoed in {} ms ({} kbit/s), {} dropped for TX room, {} refused",
        d.datagrams,
        d.bytes,
        micros / 1000,
        d.bytes * 8_000 / micros,
        d.dropped,
        d.refused
    );
}
