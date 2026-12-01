//! statime 0.4 as an ordinary clock on the EMAC's PTP clock, over UDP/IPv6 to the link-local
//! PTP group `ff02::181` (event port 319, general port 320), end-to-end delay, two-step.
//!
//! One embassy task owns the port: it waits for a message on either socket, a TX stamp
//! ([`stamp::TX_STAMPED`]) or the earliest of statime's timers and the BMCA tick, hands the
//! event to statime and carries out the actions it returns. Event messages are matched to
//! their hardware stamps by type, `sequenceId` and source port identity ([`stamp`]). Once a
//! second it publishes a [`Status`] and logs it.

use core::cell::Cell;

use critical_section::Mutex;
use embassy_executor::raw::TaskStorage;
use embassy_futures::select::{Either4, select4};
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Ipv6Address, Stack};
use embassy_time::{Duration, Instant, Timer};
use esp32p4_emac_ptp::{Clock, Timestamp};
use log::{error, info, warn};
use static_cell::StaticCell;
use statime::PtpInstance;
use statime::config::{
    AcceptAnyMaster, ClockIdentity, DelayMechanism, InstanceConfig, PortConfig, PtpMinorVersion,
    SdoId, TimePropertiesDS, TimeSource,
};
use statime::filters::{KalmanConfiguration, KalmanFilter};
use statime::observability::port::PortState;
use statime::port::{
    InBmca, NoForwardedTLVs, Port, PortAction, PortActionIterator, Running, TimestampContext,
};
use statime::time::{Interval, Time};

use crate::cpu;
use crate::net::stamp::{self, Key};

/// The link-local PTP group (IEEE 1588-2019 annex E: `FF0X:0:0:0:0:0:0:181`, scope 2).
pub const GROUP: Ipv6Address = Ipv6Address::new(0xff02, 0, 0, 0, 0, 0, 0, 0x181);
/// Event messages (Sync, Delay_Req).
const EVENT_PORT: u16 = stamp::EVENT_PORT;
/// General messages (Announce, Follow_Up, Delay_Resp).
const GENERAL_PORT: u16 = 320;
/// `priority1`; `priority2` is the same (docs/timing.md: every board advertises 128).
pub const PRIORITY: u8 = 128;
/// log₂ of the Announce interval (1 s), and of the Sync and Delay_Req intervals (1/8 s).
const LOG_ANNOUNCE: i8 = 0;
const LOG_SYNC: i8 = -3;
const LOG_DELAY_REQ: i8 = -3;
/// Announce intervals without an Announce before the port leaves its master.
const ANNOUNCE_RECEIPT_TIMEOUT: u8 = 3;
/// A sent event message whose stamp has not come after this long is given up.
const STAMP_TIMEOUT: Duration = Duration::from_secs(1);
/// Bytes of a PTP message buffer (an Announce is 64, a Delay_Resp 54).
const MSG_LEN: usize = 256;

type Filter = KalmanFilter;
type Instance = PtpInstance<Filter>;
type Rng = esp_hal::rng::Rng;
type RunPort = Port<'static, Running, AcceptAnyMaster, Rng, Clock, Filter>;
type BmcaPort = Port<'static, InBmca, AcceptAnyMaster, Rng, Clock, Filter>;

static INSTANCE: StaticCell<Instance> = StaticCell::new();

/// What the port reports once a second.
#[derive(Clone, Copy, Debug)]
pub struct Status {
    /// The port's state.
    pub port: PortState,
    /// The grandmaster's clock identity (this board's own when it is the grandmaster).
    pub grandmaster: [u8; 8],
    /// Offset from the master and mean path delay, ns (slave or uncalibrated only).
    pub offset_ns: Option<i64>,
    pub mean_delay_ns: Option<i64>,
    /// Rate set on the clock against its nominal rate, ppb.
    pub freq_ppb: i32,
    /// Clock steps since boot.
    pub steps: u32,
    /// Event messages sent whose stamp never came, received ones without a stamp.
    pub tx_unmatched: u32,
    pub rx_unmatched: u32,
    /// Most cycles one statime call took (its handling of one event or timer), since boot.
    pub max_call_cycles: u32,
}

static STATUS: Mutex<Cell<Option<Status>>> = Mutex::new(Cell::new(None));

/// The latest [`Status`]; `None` before the first second.
pub fn status() -> Option<Status> {
    critical_section::with(|cs| STATUS.borrow(cs).get())
}

/// Payload bytes of each socket ring: room for 11 of the smallest PTP messages (44 bytes).
const RING: usize = 512;
/// Metadata slots of each ring: more than the datagrams the payload ring can hold (smoltcp
/// 0.13 can panic in `send_to_with` when the metadata runs out first: README, "The Ethernet
/// driver", item 7).
const META: usize = RING / 44 + 1;

/// Socket buffers: metadata and payload, RX and TX, for each of the two sockets.
struct Buffers {
    meta: [[PacketMetadata; META]; 4],
    data: [[u8; RING]; 4],
}

/// PSRAM the port takes: its task's storage (the future holds statime's 11 KiB port) and the
/// socket buffers. Internal RAM can't spare them in the stream build: there the main stack
/// gets what the statics leave, and the task's poll needs a frame of about 16 KiB besides
/// (statime moves its port by value at every BMCA round).
pub const PSRAM_LEN: usize = 64 * 1024;

/// Starts the port task with `clock` on `stack`, its storage and buffers in `psram`
/// ([`PSRAM_LEN`] bytes, sharing no cache line with a DMA buffer); `mac` gives the clock
/// identity (EUI-64).
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot: the task storage and the buffers pass through it into PSRAM"
)]
#[inline(never)]
pub fn start(
    spawner: embassy_executor::Spawner,
    stack: Stack<'static>,
    clock: Clock,
    mac: [u8; 6],
    mut psram: &'static mut [u8],
) {
    let buffers = place(
        &mut psram,
        Buffers {
            meta: [[PacketMetadata::EMPTY; META]; 4],
            data: [[0; RING]; 4],
        },
    );
    let storage = place(&mut psram, TaskStorage::new());
    match storage.spawn(|| task(stack, clock, mac, buffers)) {
        Ok(token) => spawner.spawn(token),
        Err(e) => error!("ptp: task not started: {e:?}"),
    }
}

/// Moves `value` into the front of `mem` (aligned) and leaves `mem` the rest.
///
/// # Panics
///
/// If `mem` is too short: [`PSRAM_LEN`] is sized for what [`start`] places.
fn place<T>(mem: &mut &'static mut [u8], value: T) -> &'static mut T {
    let m = core::mem::take(mem);
    let at = m.as_ptr().align_offset(align_of::<T>());
    let (head, rest) = m.split_at_mut(at + size_of::<T>());
    *mem = rest;
    let p = head[at..].as_mut_ptr().cast::<T>();
    // SAFETY: `p` is aligned for `T` and has `size_of::<T>()` bytes of `mem`, which is
    // `'static`, exclusive, and handed out once.
    unsafe {
        p.write(value);
        &mut *p
    }
}

/// statime's timers.
#[derive(Clone, Copy)]
enum Tmr {
    Announce,
    Sync,
    DelayReq,
    AnnounceReceipt,
    FilterUpdate,
}

const TIMERS: usize = 5;

/// A sent event message waiting for its stamp.
struct Pending {
    key: Key,
    context: TimestampContext,
    sent: Instant,
}

struct Io<'a> {
    event: UdpSocket<'a>,
    general: UdpSocket<'a>,
    timers: [Option<Instant>; TIMERS],
    pending: [Option<Pending>; 4],
    tx_unmatched: u32,
    rx_unmatched: u32,
    max_call: u32,
}

impl Io<'_> {
    /// Carries out statime's actions.
    #[allow(
        clippy::large_stack_frames,
        reason = "its state is part of the port task's future, in PSRAM; its poll is inside the \
        task's measured frame (see `task`)"
    )]
    async fn handle(&mut self, actions: PortActionIterator<'_>) {
        for action in actions {
            match action {
                PortAction::SendEvent { context, data, .. } => {
                    let Some(key) = stamp::key_of_message(data) else {
                        warn!("ptp: statime sent an event message that is not one");
                        continue;
                    };
                    if let Err(e) = self
                        .event
                        .send_to(data, IpEndpoint::new(GROUP.into(), EVENT_PORT))
                        .await
                    {
                        warn!("ptp: event send: {e:?}");
                        continue;
                    }
                    let slot = match self.pending.iter_mut().find(|p| p.is_none()) {
                        Some(s) => s,
                        None => {
                            // The oldest gives way.
                            self.tx_unmatched += 1;
                            let oldest = self
                                .pending
                                .iter_mut()
                                .min_by_key(|p| p.as_ref().map(|p| p.sent))
                                .unwrap();
                            *oldest = None;
                            oldest
                        }
                    };
                    *slot = Some(Pending {
                        key,
                        context,
                        sent: Instant::now(),
                    });
                }
                PortAction::SendGeneral { data, .. } => {
                    if let Err(e) = self
                        .general
                        .send_to(data, IpEndpoint::new(GROUP.into(), GENERAL_PORT))
                        .await
                    {
                        warn!("ptp: general send: {e:?}");
                    }
                }
                PortAction::ResetAnnounceTimer { duration } => self.arm(Tmr::Announce, duration),
                PortAction::ResetSyncTimer { duration } => self.arm(Tmr::Sync, duration),
                PortAction::ResetDelayRequestTimer { duration } => {
                    self.arm(Tmr::DelayReq, duration)
                }
                PortAction::ResetAnnounceReceiptTimer { duration } => {
                    self.arm(Tmr::AnnounceReceipt, duration)
                }
                PortAction::ResetFilterUpdateTimer { duration } => {
                    self.arm(Tmr::FilterUpdate, duration)
                }
                PortAction::ForwardTLV { .. } => {}
            }
        }
    }

    fn arm(&mut self, t: Tmr, d: core::time::Duration) {
        self.timers[t as usize] =
            Some(Instant::now() + Duration::from_micros(d.as_micros() as u64));
    }

    fn count(&mut self, c0: u32) {
        self.max_call = self.max_call.max(cpu::mcycle().wrapping_sub(c0));
    }
}

fn to_time(t: Timestamp) -> Time {
    Time::from_nanos(t.as_nanos())
}

#[allow(
    clippy::large_stack_frames,
    reason = "the future lives in PSRAM (`start`); the poll frame is 16 KiB (statime moves its \
    11 KiB port by value at each BMCA round), measured on the board: the stream build's main \
    stack keeps 11 896 of 32 704 B never used (README, \"PTP\")"
)]
async fn task(stack: Stack<'static>, clock: Clock, mac: [u8; 6], b: &'static mut Buffers) -> ! {
    cpu::name_current("ptp");
    let reader = clock.reader();
    match stack.join_multicast_group(GROUP) {
        Ok(()) => info!("ptp: joined {GROUP}"),
        Err(e) => warn!("ptp: joining {GROUP} failed: {e:?}"),
    }
    let [m0, m1, m2, m3] = &mut b.meta;
    let [d0, d1, d2, d3] = &mut b.data;
    let mut event = UdpSocket::new(stack, m0, d0, m1, d1);
    let mut general = UdpSocket::new(stack, m2, d2, m3, d3);
    event.bind(EVENT_PORT).unwrap();
    general.bind(GENERAL_PORT).unwrap();

    let identity = ClockIdentity::from_mac_address(mac);
    let instance: &'static Instance = INSTANCE.init(PtpInstance::new(
        InstanceConfig {
            clock_identity: identity,
            priority_1: PRIORITY,
            priority_2: PRIORITY,
            domain_number: 0,
            sdo_id: SdoId::default(),
            slave_only: false,
            path_trace: false,
        },
        TimePropertiesDS::new_arbitrary_time(false, false, TimeSource::InternalOscillator),
    ));
    let (mut port, actions) = first_port(instance, clock);
    info!(
        "ptp: ordinary clock {:02x?} on [{GROUP}]:{EVENT_PORT}/{GENERAL_PORT}, E2E, two-step, announce 2^{LOG_ANNOUNCE} s, sync 2^{LOG_SYNC} s, delay_req 2^{LOG_DELAY_REQ} s, priority {PRIORITY}/{PRIORITY}",
        identity.0
    );
    let mut io = Io {
        event,
        general,
        timers: [None; TIMERS],
        pending: [None, None, None, None],
        tx_unmatched: 0,
        rx_unmatched: 0,
        max_call: 0,
    };
    io.handle(actions).await;

    let bmca_every = Duration::from_micros(instance.bmca_interval().as_micros() as u64);
    let mut bmca_at = Instant::now() + bmca_every;
    let mut report_at = Instant::now() + Duration::from_secs(1);
    let mut ebuf = [0u8; MSG_LEN];
    let mut gbuf = [0u8; MSG_LEN];
    loop {
        let deadline = io
            .timers
            .iter()
            .flatten()
            .copied()
            .fold(bmca_at.min(report_at), Instant::min);
        let ev = select4(
            io.event.recv_from(&mut ebuf),
            io.general.recv_from(&mut gbuf),
            stamp::TX_STAMPED.wait(),
            Timer::at(deadline),
        )
        .await;
        match ev {
            Either4::First(Ok((n, _))) => {
                let msg = &ebuf[..n];
                match stamp::take_rx(msg) {
                    Some(at) => {
                        let c0 = cpu::mcycle();
                        let a = port.handle_event_receive(msg, to_time(at));
                        io.count(c0);
                        io.handle(a).await;
                    }
                    None => io.rx_unmatched += 1,
                }
            }
            Either4::Second(Ok((n, _))) => {
                let c0 = cpu::mcycle();
                let a = port.handle_general_receive(&gbuf[..n]);
                io.count(c0);
                io.handle(a).await;
            }
            Either4::First(Err(e)) | Either4::Second(Err(e)) => warn!("ptp: recv: {e:?}"),
            Either4::Third(()) => {}
            Either4::Fourth(()) => {}
        }
        // Stamps that came (the signal may have been taken by an earlier pass).
        stamp::harvest_tx();
        for i in 0..io.pending.len() {
            let Some(p) = &io.pending[i] else { continue };
            if let Some(at) = stamp::take_tx(&p.key) {
                let p = io.pending[i].take().unwrap();
                let c0 = cpu::mcycle();
                let a = port.handle_send_timestamp(p.context, to_time(at));
                io.count(c0);
                io.handle(a).await;
            } else if p.sent + STAMP_TIMEOUT < Instant::now() {
                io.pending[i] = None;
                io.tx_unmatched += 1;
            }
        }
        // Timers that are due.
        let now = Instant::now();
        for t in [
            Tmr::Announce,
            Tmr::Sync,
            Tmr::DelayReq,
            Tmr::AnnounceReceipt,
            Tmr::FilterUpdate,
        ] {
            if io.timers[t as usize].is_some_and(|at| at <= now) {
                io.timers[t as usize] = None;
                let c0 = cpu::mcycle();
                let a = match t {
                    Tmr::Announce => port.handle_announce_timer(&mut NoForwardedTLVs),
                    Tmr::Sync => port.handle_sync_timer(),
                    Tmr::DelayReq => port.handle_delay_request_timer(),
                    Tmr::AnnounceReceipt => port.handle_announce_receipt_timer(),
                    Tmr::FilterUpdate => port.handle_filter_update_timer(),
                };
                io.count(c0);
                io.handle(a).await;
            }
        }
        if bmca_at <= now {
            bmca_at += bmca_every;
            let c0 = cpu::mcycle();
            // In a block that ends before the await: rustc keeps room in the task's future
            // for every binding in scope at an await, moved or not, and a port is 11 KiB.
            let a = {
                let mut p = port.start_bmca();
                instance.bmca(&mut [&mut p]);
                let (p, a) = p.end_bmca();
                port = p;
                a
            };
            io.count(c0);
            io.handle(a).await;
        }
        if report_at <= now {
            report_at += Duration::from_secs(1);
            report(&port, instance, &reader, &io);
        }
    }
}

/// The port, out of its first BMCA, and its first actions. A function of its own so the
/// `InBmca` port never lives in the task's future (see the BMCA block in [`task`]).
#[allow(
    clippy::large_stack_frames,
    reason = "once, at the task's start: statime builds its 11 KiB port by value"
)]
#[inline(never)]
fn first_port(instance: &'static Instance, clock: Clock) -> (RunPort, PortActionIterator<'static>) {
    let port: BmcaPort = instance.add_port(
        PortConfig {
            acceptable_master_list: AcceptAnyMaster,
            delay_mechanism: DelayMechanism::E2E {
                interval: Interval::from_log_2(LOG_DELAY_REQ),
            },
            announce_interval: Interval::from_log_2(LOG_ANNOUNCE),
            announce_receipt_timeout: ANNOUNCE_RECEIPT_TIMEOUT,
            sync_interval: Interval::from_log_2(LOG_SYNC),
            master_only: false,
            delay_asymmetry: statime::time::Duration::ZERO,
            minor_ptp_version: PtpMinorVersion::One,
        },
        KalmanConfiguration::default(),
        clock,
        esp_hal::rng::Rng::new(),
    );
    port.end_bmca()
}

#[allow(
    clippy::large_stack_frames,
    reason = "once a second, from the port task (within its measured frame): the report line's \
    formatting"
)]
fn report(port: &RunPort, instance: &Instance, reader: &esp32p4_emac_ptp::Reader, io: &Io<'_>) {
    let est = port.port_current_ds_contribution();
    let s = Status {
        port: port.port_ds().port_state,
        grandmaster: instance.parent_ds().grandmaster_identity.0,
        offset_ns: est
            .as_ref()
            .map(|e| e.offset_from_master.nanos_rounded() as i64),
        mean_delay_ns: est.as_ref().map(|e| e.mean_delay.nanos_rounded() as i64),
        freq_ppb: (reader.frequency_ppt() / 1000) as i32,
        steps: reader.steps(),
        tx_unmatched: io.tx_unmatched,
        rx_unmatched: io.rx_unmatched,
        max_call_cycles: io.max_call,
    };
    critical_section::with(|cs| STATUS.borrow(cs).set(Some(s)));
    let c = stamp::counters();
    let (rx, tx) = stamp::take_latencies();
    let mean = |s: stamp::Spread| s.sum.checked_div(i64::from(s.n)).unwrap_or(0);
    info!(
        "ptp: {:?} gm {:02x?} offset {:?} ns delay {:?} ns freq {:+} ppb steps {} | stamps tx {} rx {} missing {}/{} unclaimed {} unmatched {}/{} | latency rx {}/{}/{} tx {}/{}/{} ns | pps {} | max call {} cycles | t {}",
        s.port,
        s.grandmaster,
        s.offset_ns,
        s.mean_delay_ns,
        s.freq_ppb,
        s.steps,
        c.tx_event,
        c.rx_event,
        c.tx_missing,
        c.rx_missing,
        c.unclaimed,
        s.tx_unmatched,
        s.rx_unmatched,
        rx.min,
        mean(rx),
        rx.max,
        tx.min,
        mean(tx),
        tx.max,
        super::pps::captures(),
        s.max_call_cycles,
        reader.now(),
    );
}
