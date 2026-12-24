//! The management service (`espion_proto::mgmt`, UDP [`PORT`]): firmware updates, the log, status
//! and small commands. In every build, so that every image can be replaced over Ethernet.
//!
//! One task: it answers each request before it takes the next, and sends the hosts that follow
//! the log what is new. Nothing here waits for room to send: a reply that finds none is
//! dropped (the host asks again), log lines stay in their ring. Sending logs nothing, or the log
//! would feed itself.

use core::future::poll_fn;
use core::sync::atomic::Ordering;
use core::task::Poll;

use cam_logic::ring::Cursor;
use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_futures::yield_now;
use embassy_net::udp::{PacketMetadata, UdpMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Stack};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use espion_proto::mgmt::{
    self, Check, Hello, ImageState, LOG_OVERHEAD_MAX, LOG_TIMEOUT_MS, Log, MAX_DATAGRAM, Op, PORT,
    Refusal, Reply, Request, Response, Status,
};
use static_cell::ConstStaticCell;

use crate::update::Updater;
use crate::{chip, keep, logs, peek, power, report, status_led, update, watchdog};

/// Datagrams buffered each way: a flash sector's chunks, and some.
const DATAGRAMS: usize = 8;
/// Hosts that may follow the log at once.
const SUBSCRIBERS: usize = 2;
/// A boot sequence that takes longer hangs somewhere: updates are taken all the same.
const BOOT_MAX: Duration = Duration::from_secs(10);
/// A datagram that has not left after this long waits for a host that can't be reached. A wired
/// one answers a neighbour solicitation in under 1 ms.
const STUCK: Duration = Duration::from_millis(30);

static RX_META: ConstStaticCell<[PacketMetadata; DATAGRAMS]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; DATAGRAMS]);
static TX_META: ConstStaticCell<[PacketMetadata; DATAGRAMS]> =
    ConstStaticCell::new([PacketMetadata::EMPTY; DATAGRAMS]);
static RX_BUF: ConstStaticCell<[u8; DATAGRAMS * MAX_DATAGRAM]> =
    ConstStaticCell::new([0; DATAGRAMS * MAX_DATAGRAM]);
static TX_BUF: ConstStaticCell<[u8; DATAGRAMS * MAX_DATAGRAM]> =
    ConstStaticCell::new([0; DATAGRAMS * MAX_DATAGRAM]);
static BUFFERS: ConstStaticCell<Buffers> = ConstStaticCell::new(Buffers {
    request: [0; MAX_DATAGRAM],
    body: [0; MAX_DATAGRAM],
    datagram: [0; MAX_DATAGRAM],
    waiting: [0; logs::RECORD_MAX],
});

struct Buffers {
    /// The request taken.
    request: [u8; MAX_DATAGRAM],
    /// What a reply borrows, or the log records of a datagram.
    body: [u8; MAX_DATAGRAM],
    /// The datagram sent.
    datagram: [u8; MAX_DATAGRAM],
    /// One log record.
    waiting: [u8; logs::RECORD_MAX],
}

/// A host that follows the log.
#[derive(Clone, Copy)]
struct Subscriber {
    to: IpEndpoint,
    at: Cursor,
    last: Instant,
}

struct Service {
    updater: Updater,
    boot: u32,
    reset: &'static str,
    subscribers: [Option<Subscriber>; SUBSCRIBERS],
}

/// What follows a reply.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Nothing,
    Restart,
}

/// Starts the service. `reset`: why the chip restarted.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main task; the lint adds up locals that are never live together"
)]
pub fn start(spawner: Spawner, stack: Stack<'static>, updater: Updater, reset: &'static str) {
    let service = Service {
        updater,
        boot: esp_hal::rng::Rng::new().random(),
        reset,
        subscribers: [None; SUBSCRIBERS],
    };
    spawner.spawn(task(stack, service).unwrap());
}

#[embassy_executor::task]
async fn task(stack: Stack<'static>, mut service: Service) -> ! {
    let b = BUFFERS.take();
    let (rx_meta, rx_buf) = (RX_META.take(), RX_BUF.take());
    let (tx_meta, tx_buf) = (TX_META.take(), TX_BUF.take());
    loop {
        // A new socket also forgets which address the old one waited for; closing it would not.
        let mut socket = UdpSocket::new(
            stack,
            &mut rx_meta[..],
            &mut rx_buf[..],
            &mut tx_meta[..],
            &mut tx_buf[..],
        );
        socket
            .bind(PORT)
            .expect("a new socket, a port that is not 0");
        service.serve(&mut socket, b).await;
    }
}

/// Sends if there is room now.
fn send(socket: &UdpSocket<'_>, datagram: &[u8], to: IpEndpoint) -> bool {
    let mut sent = false;
    let once = poll_fn(|cx| {
        sent = matches!(socket.poll_send_to(datagram, to, cx), Poll::Ready(Ok(())));
        Poll::Ready(())
    });
    // Ready at its first poll, by construction.
    embassy_futures::block_on(once);
    sent
}

/// Whether everything given to `socket` has left it.
fn is_sent(socket: &mut UdpSocket<'_>) -> bool {
    embassy_futures::poll_once(socket.flush()).is_ready()
}

/// The boot sequence is over (or hangs) and the link is up.
fn ready() -> bool {
    booted() && status_led::LINK_UP.load(Ordering::Relaxed)
}

fn booted() -> bool {
    report::sequence_done() || Instant::now().as_ticks() > BOOT_MAX.as_ticks()
}

impl Service {
    /// Whether the request leads to flash writes, and is not refused before them: the camera
    /// stream then stops until the restart, and core 1 with it. (An image on trial, which
    /// `Confirm` and `Reject` write for, has no stream yet.)
    #[cfg(not(feature = "boost-test"))]
    fn writes_flash(&self, datagram: &[u8], from: IpEndpoint) -> bool {
        match Request::decode(datagram).map(|r| r.op) {
            Ok(Op::Begin { size, sha256 }) => {
                booted() && self.updater.may_begin(from, size, &sha256).is_ok()
            }
            Ok(Op::Reboot {
                boot,
                previous: true,
            }) => self.same_boot(boot).is_ok() && self.updater.may_go_back().is_ok(),
            _ => false,
        }
    }

    /// Answers requests and sends the log, until a datagram is stuck in the socket: a host that
    /// does not answer neighbour solicitations (gone, or asleep on Wi-Fi) keeps back all behind
    /// it. What is dropped with the socket the hosts ask for again.
    async fn serve(&mut self, socket: &mut UdpSocket<'_>, b: &mut Buffers) {
        let mut waiting: Option<Instant> = None;
        loop {
            self.send_logs(socket, b);
            if !is_sent(socket) {
                // The network task's turn: a flash write may have kept it from sending.
                yield_now().await;
            }
            if is_sent(socket) {
                waiting = None;
            } else if waiting.get_or_insert_with(Instant::now).elapsed() > STUCK {
                return;
            }
            let next = async {
                if waiting.is_some() {
                    Timer::after(STUCK).await;
                } else if self.subscribers.iter().any(Option::is_some) {
                    // New lines, or those that found no room.
                    Timer::after(logs::LOOK).await;
                } else {
                    core::future::pending().await
                }
            };
            let Either::First(Ok((len, from))) =
                select(socket.recv_from(&mut b.request), next).await
            else {
                continue;
            };
            #[cfg(not(feature = "boost-test"))]
            if self.writes_flash(&b.request[..len], from.endpoint) {
                crate::stream::stop().await;
            }
            let (reply, after) = self.answer(len, &from, b);
            if let Some(len) = reply {
                send(socket, &b.datagram[..len], from.endpoint);
            }
            if after == After::Restart {
                // The reply, and the last lines, on their way first.
                self.send_logs(socket, b);
                let _ = with_timeout(Duration::from_millis(100), socket.flush()).await;
                Timer::after_millis(50).await;
                power::force_off();
                esp_hal::system::software_reset();
            }
        }
    }

    /// Answers the request in `b.request[..len]` into `b.datagram`: the reply's length.
    #[allow(
        clippy::large_stack_frames,
        reason = "on the main stack; the lint adds up locals that are never live together"
    )]
    fn answer(
        &mut self,
        len: usize,
        from: &UdpMetadata,
        b: &mut Buffers,
    ) -> (Option<usize>, After) {
        let datagram = &b.request[..len];
        let (seq, result) = match Request::decode(datagram) {
            Ok(r) => (r.seq, self.run(r.op, from.endpoint, &mut b.body)),
            // An operation of a newer host; anything else is not for this service.
            Err(_) => match mgmt::sequence(datagram) {
                Some(seq) => (seq, Err(Refusal::Unsupported)),
                None => return (None, After::Nothing),
            },
        };
        let (reply, after) = match result {
            Ok(Some(done)) => done,
            Ok(None) => return (None, After::Nothing),
            Err(why) => (Reply::Refused(why), After::Nothing),
        };
        let len = Response { seq, reply }
            .encode(&mut b.datagram)
            .map(<[u8]>::len);
        (len.ok(), after)
    }

    /// Runs one operation. `None`: no answer yet (a sector is not whole).
    #[allow(
        clippy::large_stack_frames,
        reason = "on the main stack; the lint adds up locals that are never live together"
    )]
    fn run<'b>(
        &mut self,
        op: Op<'_>,
        from: IpEndpoint,
        body: &'b mut [u8],
    ) -> Result<Option<(Reply<'b>, After)>, Refusal> {
        let mut after = After::Nothing;
        let reply = match op {
            Op::Hello => Reply::Hello(self.hello()),
            Op::Begin { size, sha256 } => {
                if !booted() {
                    return Err(Refusal::NotReady);
                }
                Reply::Progress {
                    next: self.updater.begin(from, size, &sha256)?,
                }
            }
            Op::Data { offset, bytes } => match self.updater.data(from, offset, bytes)? {
                Some(next) => Reply::Progress { next },
                None => return Ok(None),
            },
            Op::Finish { boot } => {
                self.same_boot(boot)?;
                self.updater.finish(from)?;
                after = After::Restart;
                Reply::Accepted
            }
            Op::Confirm { build } => {
                same_build(&build)?;
                if !ready() {
                    return Err(Refusal::NotReady);
                }
                self.updater.confirm()?;
                Reply::Accepted
            }
            Op::Reject { build } => {
                same_build(&build)?;
                self.updater.reject()?;
                after = After::Restart;
                Reply::Accepted
            }
            Op::Reboot { boot, previous } => {
                self.same_boot(boot)?;
                if previous {
                    self.updater.previous()?;
                }
                log::info!("mgmt: restart asked for by the host");
                after = After::Restart;
                Reply::Accepted
            }
            Op::Status => Reply::Status(Status {
                reset: self.reset,
                poe: power::on_poe(),
                done: report::sequence_done(),
                other: self.updater.other(),
                crashes: keep::crashes(),
                test_build: cfg!(feature = "boost-test"),
            }),
            Op::Checks { first } => {
                let (total, len) = checks(first, body);
                Reply::Checks {
                    total,
                    entries: &body[..len],
                }
            }
            Op::Logs { from: seq } => {
                self.subscribe(from, seq)?;
                Reply::Accepted
            }
            Op::Level { target, level } => {
                let level = log::LevelFilter::iter()
                    .nth(usize::from(level))
                    .ok_or(Refusal::Argument)?;
                if !logs::set_level(target, level) {
                    return Err(Refusal::Argument);
                }
                Reply::Accepted
            }
            Op::Identify => {
                status_led::identify();
                Reply::Accepted
            }
            Op::Peek { address, words } => {
                if words > mgmt::PEEK_WORDS_MAX {
                    return Err(Refusal::Argument);
                }
                let len = peek::read(address, words, body)?;
                Reply::Peek(&body[..len])
            }
            Op::Crash { offset } => {
                let room = mgmt::CHUNK.min(body.len());
                let (total, n) = keep::report(usize::from(offset), &mut body[..room]);
                Reply::Crash {
                    total: total as u16,
                    bytes: &body[..n],
                }
            }
            Op::ClearCrash => {
                keep::clear_report();
                Reply::Accepted
            }
        };
        Ok(Some((reply, after)))
    }

    fn hello(&self) -> Hello<'static> {
        Hello {
            mac: chip::mac(),
            build: update::build(),
            version: env!("CAM_P4_GIT"),
            slot: self.updater.running() as u8,
            state: match watchdog::trial_left() {
                Some(left_ms) => ImageState::Unconfirmed { left_ms },
                None => ImageState::Confirmed,
            },
            boot: self.boot,
            uptime_ms: Instant::now().as_millis() as u32,
            ready: ready(),
            updatable: self.updater.updatable(),
            slot_size: espion_ota::layout::SLOT_SIZE,
            crash: keep::report(0, &mut []).0 > 0,
        }
    }

    fn same_boot(&self, boot: u32) -> Result<(), Refusal> {
        if boot == self.boot {
            Ok(())
        } else {
            Err(Refusal::Stale)
        }
    }

    /// Adds `to` to the log's followers, or renews it. A host that renews only moves its place
    /// when it asks for lines before it (they were lost on the way).
    fn subscribe(&mut self, to: IpEndpoint, seq: u32) -> Result<(), Refusal> {
        let now = Instant::now();
        let alive =
            |s: &Subscriber| now - s.last < Duration::from_millis(u64::from(LOG_TIMEOUT_MS));
        let slot = self
            .subscribers
            .iter()
            .position(|s| s.is_some_and(|s| s.to == to))
            .or_else(|| {
                self.subscribers
                    .iter()
                    .position(|s| !s.as_ref().is_some_and(alive))
            })
            .ok_or(Refusal::Busy)?;
        let at = match &self.subscribers[slot] {
            Some(s) if s.to == to && s.at.seq.wrapping_sub(seq) > u32::MAX / 2 => s.at,
            Some(s) if s.to == to && s.at.seq == seq => s.at,
            _ => logs::cursor(seq),
        };
        self.subscribers[slot] = Some(Subscriber { to, at, last: now });
        Ok(())
    }

    /// Sends each follower the lines it has not got, as far as there is room.
    fn send_logs(&mut self, socket: &UdpSocket<'_>, b: &mut Buffers) {
        for slot in &mut self.subscribers {
            let Some(s) = slot else { continue };
            if s.last.elapsed() > Duration::from_millis(u64::from(LOG_TIMEOUT_MS)) {
                *slot = None;
                continue;
            }
            while logs::has(s.at) {
                let Some((first, len, next)) = gather(s.at, b) else {
                    break;
                };
                let log = Log {
                    boot: self.boot,
                    first,
                    records: &b.body[..len],
                };
                let Ok(datagram) = log.encode(&mut b.datagram) else {
                    break;
                };
                if !send(socket, datagram, s.to) {
                    break;
                }
                s.at = next;
            }
        }
    }
}

/// Fills `b.body` with the records from `at` on that fit a datagram: the first one's number, the
/// bytes and the place after them.
fn gather(mut at: Cursor, b: &mut Buffers) -> Option<(u32, usize, Cursor)> {
    let room = MAX_DATAGRAM - LOG_OVERHEAD_MAX;
    let mut first = None;
    let mut len = 0;
    while let Some((seq, n, next)) = logs::read(at, &mut b.waiting) {
        // Consecutive records only: the datagram carries the first one's number.
        if len + n > room || (first.is_some() && seq != at.seq) {
            break;
        }
        first.get_or_insert(seq);
        b.body[len..len + n].copy_from_slice(&b.waiting[..n]);
        len += n;
        at = next;
    }
    Some((first?, len, at))
}

/// The self-test's verdicts from `first` on, as many as fit: their total and the bytes.
fn checks(first: u8, body: &mut [u8]) -> (u8, usize) {
    let room = body.len() - 16;
    let mut len = 0;
    let mut total = 0u8;
    let mut full = false;
    report::each(|id, verdict| {
        let i = total;
        total = total.saturating_add(1);
        if i < first || full {
            return;
        }
        let verdict = match verdict {
            report::Verdict::Pass => mgmt::Verdict::Pass,
            report::Verdict::Fail => mgmt::Verdict::Fail,
            report::Verdict::Skip => mgmt::Verdict::Skip,
            report::Verdict::Info => mgmt::Verdict::Info,
        };
        match mgmt::append(&Check { id, verdict }, &mut body[..room], len) {
            Some(n) => len = n,
            None => full = true,
        }
    });
    (total, len)
}

fn same_build(build: &[u8; 32]) -> Result<(), Refusal> {
    if *build == update::build() {
        Ok(())
    } else {
        Err(Refusal::Stale)
    }
}
