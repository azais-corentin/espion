//! The send task: the only sender on the camera port. Answers go first, through the
//! socket; then the `FrameBlobs` datagrams; the frame in flight (a raw frame or a JPEG file)
//! goes out chunk by chunk on the protocol's grid. Blobs and chunks go beside smoltcp ([`chunk`]):
//! `espion_proto` writes the header into a TX descriptor's buffer and PIE copies the bytes from
//! PSRAM after it. Until a frame from the peer was received (its MAC unknown), they go through the
//! socket.
//!
//! **The host's bandwidth limit** (`StreamSettings::max_kbps`): each chunk waits for its turn
//! ([`Pacer`]). Several boards share the host's link, and none of them sees the others: the
//! host gives each its share. Answers and blobs do not wait, also while a chunk does. Nor do they
//! wait behind a burst of chunks on the TX ring, which nothing overtakes: under a limit, a chunk
//! goes there only once the one before it has left ([`wire_us`]).

use core::cell::RefCell;
use core::future::{Future, poll_fn};
use core::pin::pin;
use core::sync::atomic::Ordering;

use embassy_futures::select::{Either3, select3};
use embassy_net::IpEndpoint;
use embassy_net::udp::{SendError, UdpSocket};
use embassy_time::{Instant, Timer};
use esp32p4_pie::Pie;
use espion_proto::cam::{
    CAM_PORT, CHUNK_MAX, CHUNK_OVERHEAD_MAX, FrameChunk, FrameTiming, MAX_DATAGRAM, Pacer, Span,
    WIRE_OVERHEAD,
};
use static_cell::ConstStaticCell;

use super::detect::{BLOBS_READY, BlobsRx};
use super::{JOB, Job, Outgoing, RESPONSES, SEND_BUSY_US, shared};
use crate::net::chunk;

/// The `FrameBlobs` datagram being sent, copied out of the detect side's queue.
static BLOBS_BUF: ConstStaticCell<[u8; MAX_DATAGRAM]> = ConstStaticCell::new([0; MAX_DATAGRAM]);

struct Sender {
    sock: &'static RefCell<UdpSocket<'static>>,
    pie: &'static Pie,
    blobs: BlobsRx,
    blobs_buf: &'static mut [u8; MAX_DATAGRAM],
    pacer: Pacer,
    /// When the last chunk has left the board, µs since boot.
    wire_free_us: u64,
}

/// How long a datagram of `payload` bytes is on the board's link (100 Mbit/s), µs.
const fn wire_us(payload: usize) -> u64 {
    ((payload + WIRE_OVERHEAD) as u64 * 8).div_ceil(100)
}

#[allow(
    clippy::large_stack_frames,
    reason = "a spawned task: its future lives in the task's static storage, and its poll frame \
    (1 KiB, mostly the answer taken from the channel, which holds the whole state) is on the \
    main stack, which has most of internal RAM"
)]
#[embassy_executor::task]
pub(super) async fn task(
    sock: &'static RefCell<UdpSocket<'static>>,
    pie: &'static Pie,
    blobs: BlobsRx,
) {
    let mut s = Sender {
        sock,
        pie,
        blobs,
        blobs_buf: BLOBS_BUF.take(),
        pacer: Pacer::new(),
        wire_free_us: 0,
    };
    loop {
        match select3(RESPONSES.receive(), BLOBS_READY.wait(), JOB.wait()).await {
            Either3::First(r) => s.respond(&r).await,
            Either3::Second(()) => s.send_blobs().await,
            Either3::Third(job) => s.send_frame(job).await,
        }
    }
}

/// Queues one datagram of at most [`MAX_DATAGRAM`] bytes to `to`, written by `fill` straight
/// into the socket's ring; waits for room.
///
/// The socket is shared with the control task (which only receives), so it is borrowed only
/// inside a poll: each poll builds embassy-net's `send_to_with` future afresh and polls it
/// once. A future that returns `Pending` has registered the send waker and is dropped (which
/// also sidesteps smoltcp 0.13.1's `send_to_with` panic, `poc-p4-stream` README, "The Ethernet
/// driver", item 7).
async fn send(
    sock: &RefCell<UdpSocket<'static>>,
    to: IpEndpoint,
    fill: impl Fn(&mut [u8]) -> usize,
) -> Result<(), SendError> {
    poll_fn(|cx| {
        let mut s = sock.borrow_mut();
        let fut = s.send_to_with(MAX_DATAGRAM, to, |buf| (fill(buf), ()));
        pin!(fut).poll(cx)
    })
    .await
}

fn count_datagram() {
    shared(|s| s.counters.datagrams_sent = s.counters.datagrams_sent.wrapping_add(1));
}

impl Sender {
    async fn respond(&self, r: &Outgoing) {
        let sent = send(self.sock, r.to, |buf| {
            r.response.encode(buf).map_or(0, <[u8]>::len)
        })
        .await;
        if sent.is_ok() {
            count_datagram();
        }
    }

    /// Sends the `FrameBlobs` datagrams queued, in order, while a host polls (dropped otherwise).
    async fn send_blobs(&mut self) {
        loop {
            let buf = &mut *self.blobs_buf;
            let Some(len) = self.blobs.pop_with(|o| {
                buf[..o.len].copy_from_slice(&o.datagram[..o.len]);
                o.len
            }) else {
                return;
            };
            let now = Instant::now();
            let Some(to) = shared(|s| s.peer.filter(|_| s.host_active(now))) else {
                continue;
            };
            let datagram = &self.blobs_buf[..len];
            let sent = match chunk::send(self.pie, to, CAM_PORT, |_| 0, datagram).await {
                Ok(()) => Ok(()),
                Err(chunk::NoPeer) => {
                    send(self.sock, to, |out| {
                        out[..len].copy_from_slice(datagram);
                        len
                    })
                    .await
                }
            };
            if sent.is_ok() {
                count_datagram();
            }
        }
    }

    /// Sends `job`'s chunks in order; gives up when the stream stops (new mode or encoding,
    /// stream off, no request for the timeout) or the socket refuses. The time it takes counts
    /// as the link's busy time ([`SEND_BUSY_US`]), the waits for the bandwidth limit included.
    async fn send_frame(&mut self, job: Job) {
        let start = Instant::now();
        self.send_chunks(&job, start).await;
        // No preload of the buffer may run once it goes back (`prefetch` module docs).
        crate::prefetch::settle();
        drop(job);
        SEND_BUSY_US.fetch_add(start.elapsed().as_micros() as u32, Ordering::Relaxed);
    }

    /// Waits until the bandwidth limit lets the next chunk go, and under one until the chunk before
    /// has left the board; sends answers and blobs as they come.
    #[allow(
        clippy::large_stack_frames,
        reason = "polled inside the send task's future, see `task`"
    )]
    async fn wait_turn(&mut self) {
        loop {
            while let Ok(r) = RESPONSES.try_receive() {
                self.respond(&r).await;
            }
            if BLOBS_READY.try_take().is_some() {
                self.send_blobs().await;
            }
            let kbps = shared(|s| s.stream.max_kbps);
            let now = Instant::now().as_micros();
            let mut wait = self.pacer.wait_us(now, kbps);
            if kbps != 0 {
                wait = wait.max(self.wire_free_us.saturating_sub(now));
            }
            if wait == 0 {
                return;
            }
            match select3(
                RESPONSES.receive(),
                BLOBS_READY.wait(),
                Timer::after_micros(wait),
            )
            .await
            {
                Either3::First(r) => self.respond(&r).await,
                Either3::Second(()) => self.send_blobs().await,
                Either3::Third(()) => {}
            }
        }
    }

    /// `start`: when the send task took the frame (the start of [`FrameTiming::send`]).
    #[allow(
        clippy::large_stack_frames,
        reason = "polled inside the send task's future, see `task`"
    )]
    async fn send_chunks(&mut self, job: &Job, start: Instant) {
        let mut offset = 0;
        while offset < job.len {
            self.wait_turn().await;
            let now = Instant::now();
            let to = shared(|s| s.peer.filter(|_| s.epoch == job.epoch && s.active(now)));
            let Some(to) = to else {
                give_up(job);
                return;
            };
            let n = (job.len - offset).min(CHUNK_MAX as u32) as usize;
            let body: &[u8] = if job.high_bits {
                &[]
            } else {
                &job.data[offset as usize..][..n]
            };
            let head = |buf: &mut [u8]| head(job, offset, n, buf);
            let sent = match chunk::send(self.pie, to, CAM_PORT, head, body).await {
                Ok(()) => Ok(()),
                Err(chunk::NoPeer) => {
                    send(self.sock, to, |buf| {
                        let h = head(buf);
                        self.pie.copy(&mut buf[h..h + body.len()], body);
                        h + body.len()
                    })
                    .await
                }
            };
            if sent.is_err() {
                give_up(job);
                return;
            }
            let bytes = n + CHUNK_OVERHEAD_MAX;
            self.pacer.sent(now.as_micros(), bytes);
            self.wire_free_us = now.as_micros() + wire_us(bytes);
            count_datagram();
            offset += n as u32;
            if !job.high_bits {
                // The next chunk's bytes load while this task waits.
                let rest = &job.data[offset as usize..job.len as usize];
                crate::prefetch::ahead(&rest[..rest.len().min(CHUNK_MAX)]);
            }
        }
        sent_whole(job, start);
    }
}

/// The frame in flight is not sent to its end: the next raw one may go.
fn give_up(job: &Job) {
    shared(|s| {
        if s.epoch == job.epoch {
            s.sending = false;
        }
    });
}

/// Books `job` as sent whole, with its time on the board, unless the stream moved on. Out of
/// line: it keeps the send future's poll frame small.
#[inline(never)]
fn sent_whole(job: &Job, start: Instant) {
    let after = |t: Instant| {
        t.as_micros()
            .saturating_sub(job.timestamp_us)
            .min(u64::from(u32::MAX)) as u32
    };
    let timing = FrameTiming {
        frame: job.number,
        encode: job.encode,
        send: Span {
            start_us: after(start),
            end_us: after(Instant::now()),
        },
    };
    shared(|s| {
        if s.epoch == job.epoch {
            s.sending = false;
            s.counters.frames_sent = s.counters.frames_sent.wrapping_add(1);
            s.timing = Some(timing);
        }
    });
}

/// The head of the chunk at `offset` (`n` bytes) of `job`: the chunk's header, and for a RAW10
/// frame sent as RAW8 its 8-bit pixels after it (the body is then empty). Returns its length.
fn head(job: &Job, offset: u32, n: usize, buf: &mut [u8]) -> usize {
    // RAW10 as RAW8: `data` only gives the header the chunk's length (`n` bytes of the packed
    // frame, never read as such).
    let start = if job.high_bits { 0 } else { offset as usize };
    let chunk = FrameChunk {
        frame: job.number,
        generation: job.generation,
        encoding: job.encoding,
        width: job.width,
        height: job.height,
        timestamp_us: job.timestamp_us,
        frame_len: job.len,
        offset,
        data: &job.data[start..][..n],
    };
    let Ok(h) = chunk.encode_header(buf) else {
        return 0;
    };
    if !job.high_bits {
        return h;
    }
    let packed = &job.data[offset as usize / 4 * 5..];
    let packed = &packed[..((n.div_ceil(4) + 1) * 5).min(packed.len())];
    crate::prefetch::reading(packed, || {
        high_bits(&job.data, offset as usize, &mut buf[h..h + n]);
    });
    h + n
}

/// Pixels `first..first + out.len()` of a CSI-2 packed RAW10 frame as their 8 high bits: the
/// first 4 bytes of every 5.
fn high_bits(packed: &[u8], first: usize, out: &mut [u8]) {
    let byte = |p: usize| packed[p / 4 * 5 + p % 4];
    let mut p = first;
    let mut i = 0;
    while !p.is_multiple_of(4) && i < out.len() {
        out[i] = byte(p);
        p += 1;
        i += 1;
    }
    let (groups, tail) = out[i..].as_chunks_mut::<4>();
    let src = &packed[p / 4 * 5..][..groups.len() * 5];
    for (g, s) in groups.iter_mut().zip(src.as_chunks::<5>().0) {
        *g = [s[0], s[1], s[2], s[3]];
    }
    p += 4 * groups.len();
    for o in tail.iter_mut() {
        *o = byte(p);
        p += 1;
    }
}
