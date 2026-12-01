//! Hardware timestamps of PTP event frames, from the EMAC's DMA descriptors (`TDES6/7`,
//! `RDES6/7`) to the PTP port, matched by message type, `sequenceId` and source port
//! identity.
//!
//! - **RX:** the driver reads the stamp of every received frame that is a PTP event message
//!   (UDP to port 319 over IPv6 or IPv4) before smoltcp sees it, and keeps it under the
//!   message's [`Key`]; the PTP task takes it with [`take_rx`] when the message comes out of
//!   its socket.
//! - **TX:** the driver asks for a stamp (`TDES0` TTSE) and the completion interrupt on every
//!   PTP event frame smoltcp sends, and [`harvest_tx`] (the EMAC handler, and the PTP task)
//!   files the stamp under the frame's key once the DMA has written it; [`TX_STAMPED`] tells
//!   the PTP task. The chunk direct path never sends PTP and never asks for stamps.
//!
//! Each table keeps the latest [`SLOTS`] stamps; one that nobody took is overwritten and
//! counted ([`Counters::unclaimed`]).

use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU32, Ordering};

use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use esp32p4_emac_ptp::Timestamp;

/// UDP port of PTP event messages.
pub const EVENT_PORT: u16 = 319;
/// Stamps kept per direction.
const SLOTS: usize = 8;

/// What identifies an event message: message type, `sequenceId` and the sender's port
/// identity (a master gets Delay_Req messages from several slaves with their own sequences).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// `messageType` (0 Sync, 1 Delay_Req, 2 Pdelay_Req, 3 Pdelay_Resp).
    pub msg_type: u8,
    /// `sequenceId`.
    pub seq: u16,
    /// `sourcePortIdentity`: clock identity and port number.
    pub source: [u8; 10],
}

/// The key of a PTPv2 event message (the UDP payload); `None` for anything else.
pub fn key_of_message(msg: &[u8]) -> Option<Key> {
    if msg.len() < 34 || msg[1] & 0x0f != 2 {
        return None;
    }
    let msg_type = msg[0] & 0x0f;
    if msg_type > 3 {
        return None;
    }
    let mut source = [0; 10];
    source.copy_from_slice(&msg[20..30]);
    Some(Key {
        msg_type,
        seq: u16::from_be_bytes([msg[30], msg[31]]),
        source,
    })
}

/// The key of an Ethernet frame that carries a PTPv2 event message over UDP to
/// [`EVENT_PORT`], over IPv6 (no extension header) or IPv4; `None` for any other frame.
pub fn event_key(frame: &[u8]) -> Option<Key> {
    let udp = match frame.get(12..14)? {
        [0x86, 0xdd] if *frame.get(20)? == 17 => 54,
        [0x08, 0x00] if *frame.get(23)? == 17 => 14 + 4 * (*frame.get(14)? as usize & 0x0f),
        _ => return None,
    };
    let port = frame.get(udp + 2..udp + 4)?;
    if u16::from_be_bytes([port[0], port[1]]) != EVENT_PORT {
        return None;
    }
    key_of_message(frame.get(udp + 8..)?)
}

struct Table {
    slots: [Option<(Key, Timestamp)>; SLOTS],
    next: usize,
}

impl Table {
    const fn new() -> Self {
        Self {
            slots: [None; SLOTS],
            next: 0,
        }
    }

    fn put(&mut self, key: Key, at: Timestamp) {
        if self.slots[self.next].is_some() {
            UNCLAIMED.fetch_add(1, Ordering::Relaxed);
        }
        self.slots[self.next] = Some((key, at));
        self.next = (self.next + 1) % SLOTS;
    }

    fn take(&mut self, key: &Key) -> Option<Timestamp> {
        let slot = self
            .slots
            .iter_mut()
            .find(|s| s.is_some_and(|(k, _)| k == *key))?;
        slot.take().map(|(_, at)| at)
    }
}

static RX: Mutex<RefCell<Table>> = Mutex::new(RefCell::new(Table::new()));
static TX: Mutex<RefCell<Table>> = Mutex::new(RefCell::new(Table::new()));

/// Signalled when a TX stamp was filed.
pub static TX_STAMPED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

static TX_EVENT: AtomicU32 = AtomicU32::new(0);
static RX_EVENT: AtomicU32 = AtomicU32::new(0);
static TX_MISSING: AtomicU32 = AtomicU32::new(0);
static RX_MISSING: AtomicU32 = AtomicU32::new(0);
static UNCLAIMED: AtomicU32 = AtomicU32::new(0);

/// Counts since boot, wrapping.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counters {
    /// PTP event frames sent with a stamp request.
    pub tx_event: u32,
    /// PTP event frames received.
    pub rx_event: u32,
    /// Sent event frames the DMA returned without a stamp.
    pub tx_missing: u32,
    /// Received event frames without a stamp.
    pub rx_missing: u32,
    /// Stamps overwritten before anyone took them.
    pub unclaimed: u32,
}

/// The counters.
pub fn counters() -> Counters {
    Counters {
        tx_event: TX_EVENT.load(Ordering::Relaxed),
        rx_event: RX_EVENT.load(Ordering::Relaxed),
        tx_missing: TX_MISSING.load(Ordering::Relaxed),
        rx_missing: RX_MISSING.load(Ordering::Relaxed),
        unclaimed: UNCLAIMED.load(Ordering::Relaxed),
    }
}

/// Takes the RX stamp of the event message `msg` (a UDP payload), if the driver filed one.
pub fn take_rx(msg: &[u8]) -> Option<Timestamp> {
    let key = key_of_message(msg)?;
    critical_section::with(|cs| RX.borrow_ref_mut(cs).take(&key))
}

/// Takes the TX stamp of the event message with `key`, if it arrived.
pub fn take_tx(key: &Key) -> Option<Timestamp> {
    critical_section::with(|cs| TX.borrow_ref_mut(cs).take(key))
}

/// A latency's spread since the last [`take_latencies`], ns.
#[derive(Clone, Copy, Debug, Default)]
pub struct Spread {
    pub n: u32,
    pub min: i64,
    pub max: i64,
    pub sum: i64,
}

impl Spread {
    fn add(&mut self, v: i64) {
        if self.n == 0 {
            (self.min, self.max) = (v, v);
        }
        self.min = self.min.min(v);
        self.max = self.max.max(v);
        self.sum += v;
        self.n += 1;
    }
}

/// RX: from a frame's stamp to the driver reading it; TX: from the frame going to the DMA to
/// its stamp. Both against the PTP clock: a check that the stamps are of that clock.
static RX_LATENCY: Mutex<Cell<Spread>> = Mutex::new(Cell::new(Spread {
    n: 0,
    min: 0,
    max: 0,
    sum: 0,
}));
static TX_LATENCY: Mutex<Cell<Spread>> = Mutex::new(Cell::new(Spread {
    n: 0,
    min: 0,
    max: 0,
    sum: 0,
}));

/// `(rx, tx)` latencies since the previous call (see [`RX_LATENCY`]).
pub fn take_latencies() -> (Spread, Spread) {
    critical_section::with(|cs| (RX_LATENCY.borrow(cs).take(), TX_LATENCY.borrow(cs).take()))
}

fn add(spread: &Mutex<Cell<Spread>>, v: i64) {
    critical_section::with(|cs| {
        let mut s = spread.borrow(cs).get();
        s.add(v);
        spread.borrow(cs).set(s);
    });
}

/// Files a received event frame's stamp (`None`: the descriptor had none).
pub(super) fn rx_event(key: Key, at: Option<Timestamp>) {
    RX_EVENT.fetch_add(1, Ordering::Relaxed);
    match at {
        Some(at) => {
            if let Some(r) = crate::ptp::reader() {
                add(&RX_LATENCY, r.now().nanos_since(at));
            }
            critical_section::with(|cs| RX.borrow_ref_mut(cs).put(key, at))
        }
        None => {
            RX_MISSING.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Counts a sent event frame with a stamp request.
pub(super) fn tx_event() {
    TX_EVENT.fetch_add(1, Ordering::Relaxed);
}

/// Files a sent event frame's stamp (`None`: the DMA returned it without one) and signals
/// [`TX_STAMPED`]; `queued` is the clock's time when the frame went to the DMA.
pub(super) fn tx_done(key: Key, at: Option<Timestamp>, queued: Option<Timestamp>) {
    match at {
        Some(at) => {
            if let Some(q) = queued {
                add(&TX_LATENCY, at.nanos_since(q));
            }
            critical_section::with(|cs| TX.borrow_ref_mut(cs).put(key, at))
        }
        None => {
            TX_MISSING.fetch_add(1, Ordering::Relaxed);
        }
    }
    TX_STAMPED.signal(());
}

pub use super::eth::harvest_tx;
