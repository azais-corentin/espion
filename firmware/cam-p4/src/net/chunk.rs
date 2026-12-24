//! UDP datagrams sent beside smoltcp, straight onto the TX ring: the camera stream's frame
//! chunks and blobs (measurements: `firmware/poc-p4-stream/README.md`, "Measured: step 3, chunk
//! datagrams beside smoltcp").
//!
//! A datagram is a small *head* the caller writes (the chunk's header) and a *body* (a part of a
//! PSRAM frame or JPEG file, or of an internal buffer). The Ethernet, IPv6 and UDP headers, the
//! head and a PIE copy of the body go into a TX descriptor's own buffer in internal RAM: one copy
//! instead of two through smoltcp. The body is not sent from where it lies: the EMAC's DMA falls
//! behind the wire when it reads PSRAM beside the JPEG encoder.
//!
//! - **Peer.** smoltcp does not expose its neighbour cache, so the driver learns the MAC itself:
//!   every IPv6 frame addressed to the board's own MAC records its source ([`learn`], a table of
//!   [`PEERS`] entries, the oldest replaced). Multicast is left out: the other hosts' neighbour
//!   discovery and mDNS would push the board's peers out of the table. The board only sends to
//!   the source of a request, so the MAC is there; if not, [`send`] says so and the caller goes
//!   through its socket.
//! - **Checksum** (mandatory over IPv6, and the EMAC inserts none in threshold mode): the
//!   pseudo-header as scalar words, the rest by [`Pie::sum16_be`] after the copy.
//! - **Cache.** The frame is written back before its descriptor goes to the DMA.
//! - **Sharing the ring with smoltcp.** Both run in core 0's thread-mode executor and take, fill
//!   and hand over a frame's descriptor within one poll, so frames never interleave. A datagram
//!   here waits until [`RESERVE`] descriptors more than its own are free, so smoltcp always
//!   finds room.
//! - **Waiting.** The TX completion interrupt (every [`eth::IC_EVERY`]th frame) wakes the waiter.

use core::cell::Cell;
use core::future::poll_fn;
use core::task::Poll;

use critical_section::Mutex;
use embassy_net::{IpAddress, IpEndpoint, Ipv6Address};
use embassy_sync::waitqueue::AtomicWaker;
use esp32p4_pie::Pie;

use super::eth;

/// Peers remembered.
const PEERS: usize = 4;
/// Descriptors a datagram leaves free for smoltcp.
const RESERVE: usize = 4;
/// Ethernet (14), IPv6 (40) and UDP (8) headers.
const HEADERS: usize = 62;
/// Room for the head and the body after the headers.
const PAYLOAD_MAX: usize = eth::BUF_LEN - HEADERS;
/// The IPv6 hop limit smoltcp uses for UDP.
const HOP_LIMIT: u8 = 64;
const ETHERTYPE_IPV6: [u8; 2] = [0x86, 0xDD];
const NEXT_HEADER_UDP: u8 = 17;

// A sender waits only with more than `TX_DESCRIPTORS - 1 - RESERVE` descriptors in flight, one
// per frame: more than `IC_EVERY` frames, one of which asks for the interrupt that wakes it.
const _: () = assert!(eth::TX_DESCRIPTORS - 1 - RESERVE > eth::IC_EVERY as usize);

/// An IPv6 address and its MAC.
type Peer = (Ipv6Address, [u8; 6]);

/// The peers learned, most recent first.
static TABLE: Mutex<Cell<[Option<Peer>; PEERS]>> = Mutex::new(Cell::new([None; PEERS]));
/// The board's own address and MAC ([`set_source`]).
static SELF: Mutex<Cell<Option<Peer>>> = Mutex::new(Cell::new(None));

/// Woken by the TX completion interrupt: a sender waiting for room.
pub(super) static ROOM: AtomicWaker = AtomicWaker::new();

/// Sets the source MAC and IPv6 address of the datagrams sent here.
pub(super) fn set_source(mac: [u8; 6], addr: Ipv6Address) {
    critical_section::with(|cs| SELF.borrow(cs).set(Some((addr, mac))));
}

/// Records the source of a received frame if it is IPv6 and addressed to the board's own MAC
/// (called by the RX path for every frame, before smoltcp sees it).
pub(super) fn learn(frame: &[u8]) {
    if frame.len() < 14 + 40 || frame[12..14] != ETHERTYPE_IPV6 {
        return;
    }
    let mac: [u8; 6] = frame[6..12].try_into().unwrap_or_default();
    let addr = Ipv6Address::from(<[u8; 16]>::try_from(&frame[22..38]).unwrap_or_default());
    critical_section::with(|cs| {
        if SELF
            .borrow(cs)
            .get()
            .is_none_or(|(_, own)| frame[0..6] != own)
        {
            return;
        }
        let cell = TABLE.borrow(cs);
        let mut t = cell.get();
        if t[0] == Some((addr, mac)) {
            return;
        }
        let at = t
            .iter()
            .position(|e| e.is_some_and(|(a, _)| a == addr))
            .unwrap_or(PEERS - 1);
        t.copy_within(0..at, 1);
        t[0] = Some((addr, mac));
        cell.set(t);
    });
}

/// Why [`send`] did not queue the datagram: no frame from the destination was received, so its
/// MAC is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoPeer;

/// Both ends of a datagram.
struct Ends {
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src: Ipv6Address,
    dst: Ipv6Address,
    src_port: u16,
    dst_port: u16,
}

/// Both ends of a datagram to `to` from port `from`.
fn ends(to: IpEndpoint, from: u16) -> Result<Ends, NoPeer> {
    // The stack is built IPv6 only (`embassy-net` without `proto-ipv4`).
    let IpAddress::Ipv6(dst) = to.addr;
    let (own, peer) = critical_section::with(|cs| {
        let peers = TABLE.borrow(cs).get();
        (
            SELF.borrow(cs).get(),
            peers.into_iter().flatten().find(|(a, _)| *a == dst),
        )
    });
    let (src, src_mac) = own.ok_or(NoPeer)?;
    let (_, dst_mac) = peer.ok_or(NoPeer)?;
    Ok(Ends {
        src_mac,
        dst_mac,
        src,
        dst,
        src_port: from,
        dst_port: to.port,
    })
}

/// Sends one UDP datagram from port `from` to `to`: the head written by `head` (it returns the
/// length), then a copy of `body`, under the cache preload of [`crate::prefetch::reading`].
/// Waits for room on the TX ring.
pub async fn send(
    pie: &Pie,
    to: IpEndpoint,
    from: u16,
    head: impl FnOnce(&mut [u8]) -> usize,
    body: &[u8],
) -> Result<(), NoPeer> {
    let ends = ends(to, from)?;
    wait_room(1 + RESERVE).await;
    let (i, ic) = eth::tx_take();
    let addr = eth::tx_buf_addr(i);
    // SAFETY: descriptor `i` is taken (above) and its buffer is the CPU's until `tx_queue`.
    let buf = unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, eth::BUF_LEN) };
    let n = head(&mut buf[HEADERS..]).min(PAYLOAD_MAX);
    let payload = n + body.len();
    let dst = &mut buf[HEADERS + n..HEADERS + payload];
    crate::prefetch::reading(body, || pie.copy(dst, body));
    write_headers(pie, &mut buf[..HEADERS + payload], &ends);
    esp32p4_cache::write_back(addr, HEADERS + payload);
    eth::tx_queue(i, addr, HEADERS + payload, ic, false);
    Ok(())
}

/// Waits until `n` descriptors from the head are free.
async fn wait_room(n: usize) {
    poll_fn(|cx| {
        if eth::tx_room(n) {
            return Poll::Ready(());
        }
        ROOM.register(cx.waker());
        if eth::tx_room(n) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Writes the Ethernet, IPv6 and UDP headers of `frame`, whose payload is in place after them,
/// with the UDP checksum.
fn write_headers(pie: &Pie, frame: &mut [u8], e: &Ends) {
    let udp_len = (frame.len() - 54) as u16;
    frame[0..6].copy_from_slice(&e.dst_mac);
    frame[6..12].copy_from_slice(&e.src_mac);
    frame[12..14].copy_from_slice(&ETHERTYPE_IPV6);
    let ip = &mut frame[14..54];
    ip[0..4].copy_from_slice(&[0x60, 0, 0, 0]);
    ip[4..6].copy_from_slice(&udp_len.to_be_bytes());
    ip[6] = NEXT_HEADER_UDP;
    ip[7] = HOP_LIMIT;
    ip[8..24].copy_from_slice(&e.src.octets());
    ip[24..40].copy_from_slice(&e.dst.octets());
    let udp = &mut frame[54..62];
    udp[0..2].copy_from_slice(&e.src_port.to_be_bytes());
    udp[2..4].copy_from_slice(&e.dst_port.to_be_bytes());
    udp[4..6].copy_from_slice(&udp_len.to_be_bytes());
    udp[6..8].copy_from_slice(&[0, 0]);
    // The pseudo-header (both addresses, the UDP length, the next header), then the rest.
    let addresses: u32 = frame[22..54]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&w| u32::from(u16::from_be_bytes(w)))
        .sum();
    let mut sum =
        addresses + u32::from(udp_len) + u32::from(NEXT_HEADER_UDP) + pie.sum16_be(&frame[54..]);
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    // A computed 0 goes out as 0xFFFF (RFC 768; 0 means "no checksum").
    let c = match !(sum as u16) {
        0 => 0xFFFF,
        c => c,
    };
    frame[60..62].copy_from_slice(&c.to_be_bytes());
}
