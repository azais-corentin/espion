//! statime 0.5 as an ordinary clock on the EMAC's PTP clock, over UDP/IPv6 to the link-local
//! PTP group `ff02::181` (event port 319, general port 320), end-to-end delay, two-step.
//!
//! One embassy task owns the port: it waits for a message on either socket, a TX stamp
//! ([`stamp::TX_STAMPED`]) or the earliest of statime's timers and the BMCA tick, hands the
//! event to statime and carries out the actions it returns. Event messages are matched to
//! their hardware stamps by type, `sequenceId` and source port identity ([`stamp`]). Once a
//! second it publishes a [`Status`].
//!
//! **Joining doesn't disrupt** (docs/timing.md, section 1, rule 2). A board boots with its clock
//! at 0. If it could be elected then, one with a low MAC would pull every other board's time back
//! to 0. So the port first runs slave-only, until its clock has settled on the grandmaster's or it
//! heard none for [`ALONE`]; then a second instance that may be elected takes over.
//! statime can't change that on an instance, so the task builds another. If that board then wins
//! (the lowest identity does), its clock already has the common time.
//!
//! **The clock is steered** by a controller of our own ([`cam_logic::steering`]) instead of statime's Kalman
//! filter. It starts from the rate the clock has, and leaves the learnt one when the master goes.

use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU32, Ordering};

use cam_logic::steering::{Act, Steering};
use critical_section::Mutex;
use embassy_executor::raw::TaskStorage;
use embassy_futures::select::{Either4, select4};
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Ipv6Address, Stack};
use embassy_time::{Duration, Instant, Timer};
use esp32p4_emac_ptp::{Clock, Error, Reader, Timestamp};
use log::{error, info, warn};
use statime::PtpInstance;
use statime::config::{
    AcceptAnyMaster, ClockIdentity, ClockQuality, DelayMechanism, InstanceConfig, PortConfig,
    PtpMinorVersion, SdoId, TimePropertiesDS, TimeSource,
};
use statime::filters::{FilterEstimate, FilterUpdate};
use statime::observability::port::PortState;
use statime::port::{
    InBmca, Measurement, NoForwardedTLVs, Port, PortAction, PortActionIterator, Running,
    TimestampContext,
};
use statime::time::{Interval, Time};

use crate::cpu;
use crate::net::stamp::{self, Key};

/// The link-local PTP group (IEEE 1588-2019 annex E: `FF0X:0:0:0:0:0:0:181`, scope 2).
const GROUP: Ipv6Address = Ipv6Address::new(0xff02, 0, 0, 0, 0, 0, 0, 0x181);
/// Event messages (Sync, Delay_Req).
const EVENT_PORT: u16 = stamp::EVENT_PORT;
/// General messages (Announce, Follow_Up, Delay_Resp).
const GENERAL_PORT: u16 = 320;
/// `priority1` and `priority2`: the same on every board (docs/timing.md).
const PRIORITY: u8 = 128;
/// `priority1` of a joining board: worse than every member. statime's slave-only port still weighs
/// its own clock against the announced one, and with the lowest identity it would follow nobody.
const JOINING_PRIORITY: u8 = 255;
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

/// A slave's clock is settled while its offset stays within this, ns...
const SETTLED_NS: i64 = 1_000;
/// ...once it did for this many reports in a row.
const SETTLED_REPORTS: u32 = 3;
/// A settled clock stays settled up to this offset, ns: a new master shows as 1 to 2 µs for some
/// seconds, in which a marker at 10 m/s moves less than 0.02 mm.
const LOST_NS: i64 = 5_000;
/// A settled clock still counts as settled for this long without a master: an election (6 s)
/// and the new master's first Syncs. At the rate learnt, it drifts well under 1 µs meanwhile.
const HOLDOVER: Duration = Duration::from_secs(12);
/// How long a joining board must hear no Announce, with its link up, before it may be elected
/// itself. Longer than the others are silent when they lose their master: statime waits 3 to 6 s
/// at random before it calls an election.
const ALONE: Duration = Duration::from_secs(10);
/// `messageType` of an Announce, the low four bits of a message.
const ANNOUNCE: u8 = 0xb;

type Instance = PtpInstance<Filter>;
type Rng = esp_hal::rng::Rng;
type RunPort = Port<'static, Running, AcceptAnyMaster, Rng, SteeredClock, Filter>;
type BmcaPort = Port<'static, InBmca, AcceptAnyMaster, Rng, SteeredClock, Filter>;

static CLOCK: Mutex<RefCell<Option<Clock>>> = Mutex::new(RefCell::new(None));

/// statime's hold on the one [`Clock`]: each instance gets one, and only the last is used.
struct SteeredClock;

impl SteeredClock {
    fn with<R>(f: impl FnOnce(&mut Clock) -> Result<R, Error>) -> Result<R, Error> {
        critical_section::with(|cs| f(CLOCK.borrow_ref_mut(cs).as_mut().ok_or(Error::Timeout)?))
    }
}

impl statime::Clock for SteeredClock {
    type Error = Error;

    fn now(&self) -> Time {
        Self::with(|c| Ok(statime::Clock::now(c))).unwrap_or_default()
    }

    fn step_clock(&mut self, offset: statime::time::Duration) -> Result<Time, Error> {
        Self::with(|c| c.step_clock(offset))
    }

    fn set_frequency(&mut self, ppm: f64) -> Result<Time, Error> {
        Self::with(|c| c.set_frequency(ppm))
    }

    fn set_properties(&mut self, _: &TimePropertiesDS) -> Result<(), Error> {
        Ok(())
    }
}

/// [`Steering`] as statime's filter.
struct Filter(Steering);

/// Samples dropped since boot: those that can't be right ([`cam_logic::steering`]).
static DROPPED: AtomicU32 = AtomicU32::new(0);

/// See [`DROPPED`].
pub fn dropped() -> u32 {
    DROPPED.load(Ordering::Relaxed)
}

/// Without a Sync for this long the clock goes on at the learnt rate alone.
const SYNC_LOST: core::time::Duration = core::time::Duration::from_secs(1);

impl Filter {
    fn act<C: statime::Clock>(act: Act, clock: &mut C) {
        let done = match act {
            Act::None => return,
            Act::Rate(ppm) => clock.set_frequency(ppm),
            Act::Step(ns) => clock.step_clock(statime::time::Duration::from_nanos(ns)),
        };
        if done.is_err() {
            error!("ptp: the clock did not take {act:?}");
        }
    }
}

impl statime::filters::Filter for Filter {
    type Config = ();

    /// From the rate the clock has: a new master's start is not the clock's.
    fn new((): ()) -> Self {
        Self(Steering::new(
            SteeredClock::with(|c| Ok(c.reader().frequency_ppt())).unwrap_or(0) as f64 * 1e-6,
        ))
    }

    fn measurement<C: statime::Clock>(&mut self, m: Measurement, clock: &mut C) -> FilterUpdate {
        let mut next_update = None;
        if let Some(o) = m.raw_sync_offset {
            match self.0.sync(o.nanos_rounded() as i64) {
                Some(act) => {
                    Self::act(act, clock);
                    next_update = Some(SYNC_LOST);
                }
                None => {
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        // statime's is the offset minus the delay.
        if let Some(o) = m.raw_delay_offset
            && !self.0.delay(-o.nanos_rounded() as i64)
        {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        FilterUpdate {
            next_update,
            mean_delay: Some(statime::time::Duration::from_nanos(self.0.mean_delay_ns())),
        }
    }

    fn update<C: statime::Clock>(&mut self, clock: &mut C) -> FilterUpdate {
        Self::act(Act::Rate(self.0.rate()), clock);
        FilterUpdate::default()
    }

    fn demobilize<C: statime::Clock>(self, clock: &mut C) {
        Self::act(Act::Rate(self.0.rate()), clock);
    }

    fn current_estimates(&self) -> FilterEstimate {
        FilterEstimate {
            offset_from_master: statime::time::Duration::from_nanos(self.0.offset_ns()),
            mean_delay: statime::time::Duration::from_nanos(self.0.mean_delay_ns()),
        }
    }
}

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
    /// The clock has the common time: the elected master's, or a slave's that settled.
    pub settled: bool,
    /// Still slave-only.
    pub joining: bool,
    /// Event messages sent whose stamp never came, received ones without a stamp.
    pub unmatched: (u32, u32),
    /// Most cycles one statime call took since boot.
    pub max_call_cycles: u32,
}

static STATUS: Mutex<Cell<Option<Status>>> = Mutex::new(Cell::new(None));

/// The clock's step count when it was settled last ([`Status::settled`]); `None`: it is not.
static SETTLED: Mutex<Cell<Option<u32>>> = Mutex::new(Cell::new(None));

/// The clock is settled as long as its step count is this one.
pub fn settled() -> Option<u32> {
    critical_section::with(|cs| SETTLED.borrow(cs).get())
}

/// The latest [`Status`]; `None` before the first second.
pub fn status() -> Option<Status> {
    critical_section::with(|cs| STATUS.borrow(cs).get())
}

/// Payload bytes of each socket ring: room for 11 of the smallest PTP messages (44 bytes).
const RING: usize = 512;
/// Metadata slots of each ring: more than the datagrams the payload ring can hold (smoltcp
/// 0.13 can panic in `send_to_with` when the metadata runs out first: poc-p4-stream README,
/// "The Ethernet driver", item 7).
const META: usize = RING / 44 + 1;

/// Socket buffers: metadata and payload, RX and TX, for each of the two sockets.
struct Buffers {
    meta: [[PacketMetadata; META]; 4],
    data: [[u8; RING]; 4],
}

/// The slave-only instance and the one that may be elected.
struct Instances {
    joining: Instance,
    member: Instance,
}

/// PSRAM the port takes: its task's storage (the future holds statime's 11 KiB port), the
/// instances and the socket buffers.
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
    let reader = clock.reader();
    critical_section::with(|cs| CLOCK.borrow_ref_mut(cs).replace(clock));
    let buffers = place(
        &mut psram,
        Buffers {
            meta: [[PacketMetadata::EMPTY; META]; 4],
            data: [[0; RING]; 4],
        },
    );
    let instance = |slave_only, priority_1| {
        PtpInstance::new(
            InstanceConfig {
                clock_identity: ClockIdentity::from_mac_address(mac),
                priority_1,
                priority_2: PRIORITY,
                domain_number: 0,
                sdo_id: SdoId::default(),
                slave_only,
                path_trace: false,
                clock_quality: ClockQuality::default(),
            },
            TimePropertiesDS::new_arbitrary_time(false, false, TimeSource::InternalOscillator),
        )
    };
    let instances = place(
        &mut psram,
        Instances {
            joining: instance(true, JOINING_PRIORITY),
            member: instance(false, PRIORITY),
        },
    );
    let storage = place(&mut psram, TaskStorage::new());
    match storage.spawn(|| task(stack, reader, instances, buffers)) {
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
        task's frame (see `task`)"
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
                    self.wait_for_stamp(Pending {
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

    /// Keeps `p` until its stamp comes; with every slot taken the oldest gives way.
    fn wait_for_stamp(&mut self, p: Pending) {
        let slot = match self.pending.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.tx_unmatched += 1;
                let sent = |i: &usize| self.pending[*i].as_ref().map(|p| p.sent);
                (0..self.pending.len()).min_by_key(sent).unwrap_or(0)
            }
        };
        self.pending[slot] = Some(p);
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

/// Whether the clock has the common time, and how long the board has heard no master.
struct Settling {
    /// Reports in a row with the offset within [`SETTLED_NS`].
    good: u32,
    /// When it was last settled as a slave.
    last: Option<Instant>,
    /// The last Announce, or the last time the link was down.
    alone: Instant,
}

impl Settling {
    /// One report: the port's state and its offset.
    fn report(&mut self, port: PortState, offset_ns: Option<i64>, joining: bool) -> bool {
        let now = Instant::now();
        if port == PortState::Slave {
            self.good = match offset_ns {
                Some(o) if o.abs() <= SETTLED_NS => self.good.saturating_add(1),
                _ => 0,
            };
            // A new filter has no offset at first.
            if let Some(o) = offset_ns {
                let stays = self.last.is_some() && o.abs() <= LOST_NS;
                self.last = (stays || self.good >= SETTLED_REPORTS).then_some(now);
            }
        }
        port == PortState::Master && !joining || self.last.is_some_and(|t| now - t < HOLDOVER)
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "the future lives in PSRAM (`start`); the poll frame is 25 KB (statime moves its \
    11 KiB port by value at each BMCA round), most of what the main stack is used for: at least \
    64 KiB (`.cargo/esp-config.toml`)"
)]
async fn task(
    stack: Stack<'static>,
    reader: Reader,
    instances: &'static Instances,
    b: &'static mut Buffers,
) -> ! {
    if let Err(e) = stack.join_multicast_group(GROUP) {
        warn!("ptp: joining {GROUP} failed: {e:?}");
    }
    let [m0, m1, m2, m3] = &mut b.meta;
    let [d0, d1, d2, d3] = &mut b.data;
    let mut event = UdpSocket::new(stack, m0, d0, m1, d1);
    let mut general = UdpSocket::new(stack, m2, d2, m3, d3);
    if event.bind(EVENT_PORT).is_err() || general.bind(GENERAL_PORT).is_err() {
        // A new socket and a port that is not 0: it can't fail.
        error!("ptp: ports not bound");
    }
    let mut instance = &instances.joining;
    let mut joining = true;
    let (mut port, actions) = first_port(instance);
    info!("ptp: on [{GROUP}]:{EVENT_PORT}/{GENERAL_PORT}, slave-only until settled or alone");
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
    let mut settling = Settling {
        good: 0,
        last: None,
        alone: Instant::now(),
    };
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
                if gbuf[..n].first().is_some_and(|b| b & 0x0f == ANNOUNCE) {
                    settling.alone = Instant::now();
                }
                let c0 = cpu::mcycle();
                let a = port.handle_general_receive(&gbuf[..n]);
                io.count(c0);
                io.handle(a).await;
            }
            Either4::First(Err(e)) | Either4::Second(Err(e)) => warn!("ptp: recv: {e:?}"),
            Either4::Third(()) | Either4::Fourth(()) => {}
        }
        // Stamps that came (the signal may have been taken by an earlier pass).
        stamp::harvest_tx();
        for i in 0..io.pending.len() {
            let Some(p) = io.pending[i].take() else {
                continue;
            };
            if let Some(at) = stamp::take_tx(&p.key) {
                let c0 = cpu::mcycle();
                let a = port.handle_send_timestamp(p.context, to_time(at));
                io.count(c0);
                io.handle(a).await;
            } else if p.sent + STAMP_TIMEOUT < Instant::now() {
                io.tx_unmatched += 1;
            } else {
                io.pending[i] = Some(p);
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
            let settled = report(&port, instance, &reader, &io, &mut settling, joining);
            if !stack.is_link_up() {
                settling.alone = Instant::now();
            }
            let alone = Instant::now() - settling.alone >= ALONE;
            if joining && (settled || alone) {
                info!(
                    "ptp: {}, may be elected from now on",
                    if settled { "settled" } else { "no grandmaster" }
                );
                joining = false;
                instance = &instances.member;
                io.timers = [None; TIMERS];
                io.pending = [None, None, None, None];
                let a = {
                    let (p, a) = first_port(instance);
                    port = p;
                    a
                };
                io.handle(a).await;
            }
        }
    }
}

/// A port of `instance`, out of its first BMCA, and its first actions. A function of its own so
/// the `InBmca` port never lives in the task's future (see the BMCA block in [`task`]).
#[allow(
    clippy::large_stack_frames,
    reason = "twice a boot: statime builds its 11 KiB port by value"
)]
#[inline(never)]
fn first_port(instance: &'static Instance) -> (RunPort, PortActionIterator<'static>) {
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
        (),
        SteeredClock,
        esp_hal::rng::Rng::new(),
    );
    port.end_bmca()
}

/// Publishes the [`Status`]; whether the clock has the common time.
#[inline(never)]
fn report(
    port: &RunPort,
    instance: &Instance,
    reader: &Reader,
    io: &Io<'_>,
    settling: &mut Settling,
    joining: bool,
) -> bool {
    let est = port.port_current_ds_contribution();
    let state = port.port_ds().port_state;
    let offset_ns = est
        .as_ref()
        .map(|e| e.offset_from_master.nanos_rounded() as i64);
    let settled = settling.report(state, offset_ns, joining);
    let s = Status {
        port: state,
        grandmaster: instance.parent_ds().grandmaster_identity.0,
        offset_ns,
        mean_delay_ns: est.as_ref().map(|e| e.mean_delay.nanos_rounded() as i64),
        freq_ppb: (reader.frequency_ppt() / 1000) as i32,
        steps: reader.steps(),
        settled,
        joining,
        unmatched: (io.tx_unmatched, io.rx_unmatched),
        max_call_cycles: io.max_call,
    };
    critical_section::with(|cs| {
        STATUS.borrow(cs).set(Some(s));
        SETTLED.borrow(cs).set(settled.then_some(s.steps));
    });
    settled
}
