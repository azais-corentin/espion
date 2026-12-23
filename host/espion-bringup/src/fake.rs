//! Simulated boards on loopback, for the tests of updates and logs: the management service over
//! the firmware's own update logic (`espion_ota`), with its simulated flash and bootloader. What
//! an image does is chosen by its build number ([`Behaviour`]).

use std::{
    io,
    net::{Ipv6Addr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use espion_ota::{
    Sector,
    crash::{REGISTERS, Report},
    layout::{SLOT_SIZE, SLOTS},
    otadata::{self, State},
    sim::{self, Nor, PowerCut},
    transfer::{self, Transfer},
};
use espion_proto::mgmt::{
    self, Check, Hello, ImageState, MAX_DATAGRAM, Op, OtherSlot, Record, Refusal, Reply, Request,
    Response, Status, Verdict,
};

/// The build every simulated board starts with.
pub const FIRST: u8 = 1;
/// The trial of an unconfirmed image.
pub const TRIAL: Duration = Duration::from_millis(1200);
/// From a restart to the first answer.
const BOOT: Duration = Duration::from_millis(40);
/// An update without data for this long gives way to another sender's.
const TRANSFER: Duration = Duration::from_millis(500);

/// What an image does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behaviour {
    Good,
    /// Panics at boot.
    Panics,
    /// Never answers.
    Mute,
    /// Finds another bootloader than it needs.
    WrongLayout,
    /// Built for another partition table: it does not know its slot, nor that it is on trial.
    WrongTable,
    /// Says it is another build than the one sent.
    OtherBuild,
}

/// When a board restarts by itself, once in an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupt {
    /// At the image data from this offset on.
    Data(u32),
    /// At the order to select the image, before it is carried out.
    Finish,
}

/// How a board and its link behave.
#[derive(Debug, Clone)]
pub struct Config {
    /// Last byte of the MAC.
    pub mac: u8,
    /// One datagram in `lose` is lost, each way (0: none).
    pub lose: u32,
    /// One datagram in `repeat` arrives twice, each way (0: none).
    pub repeat: u32,
    /// What builds other than good ones do.
    pub builds: Vec<(u8, Behaviour)>,
    /// Restarts during an update, this many times.
    pub interrupt: Option<(Interrupt, u32)>,
    /// Refuses to send its log, as with two followers already.
    pub log_busy: bool,
}

impl Config {
    pub fn new(mac: u8) -> Self {
        Self {
            mac,
            lose: 0,
            repeat: 0,
            builds: Vec::new(),
            interrupt: None,
            log_busy: false,
        }
    }
}

/// An image of `len` bytes (at most 32 KiB) with build number `build`.
pub fn image(build: u8, len: usize) -> Vec<u8> {
    sim::image("cam-p4", build, len)
}

/// A board's thread; stopped when dropped.
pub struct Fake {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    lines: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    pub fn spawn(config: Config) -> io::Result<Self> {
        let sock = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0))?;
        sock.set_read_timeout(Some(Duration::from_millis(5)))?;
        let addr = sock.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let lines = Arc::new(Mutex::new(Vec::new()));
        let thread = thread::spawn({
            let (stop, lines) = (Arc::clone(&stop), Arc::clone(&lines));
            move || Machine::new(sock, config, lines).run(&stop)
        });
        Ok(Self {
            addr,
            stop,
            lines,
            thread: Some(thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Makes the board log a line.
    pub fn log(&self, text: &str) {
        self.lines.lock().unwrap().push(text.to_owned());
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// An update under way.
struct Active {
    transfer: Transfer,
    from: SocketAddr,
    last: Instant,
}

struct Machine {
    sock: UdpSocket,
    config: Config,
    /// Log lines of this boot.
    lines: Arc<Mutex<Vec<String>>>,
    /// State of the losses' random numbers.
    random: u32,
    nor: Nor,
    slot: usize,
    build: u8,
    boot: u32,
    since: Instant,
    pending: bool,
    active: Option<Active>,
    crash: Vec<u8>,
    sector: Box<Sector>,
}

impl Machine {
    fn new(sock: UdpSocket, config: Config, lines: Arc<Mutex<Vec<String>>>) -> Self {
        let mut nor = Nor::new();
        nor.load(SLOTS[0], &image(FIRST, 9000));
        let mut m = Self {
            sock,
            config,
            lines,
            random: 0x9E37_79B9,
            nor,
            slot: 0,
            build: FIRST,
            boot: 100,
            since: Instant::now(),
            pending: false,
            active: None,
            crash: Vec::new(),
            sector: Box::new(Sector::ERASED),
        };
        m.start();
        m
    }

    fn behaviour(&self) -> Behaviour {
        self.config
            .builds
            .iter()
            .find(|(b, _)| *b == self.build)
            .map_or(Behaviour::Good, |(_, b)| *b)
    }

    /// Restarts, as often as the images crash.
    fn start(&mut self) {
        loop {
            self.slot = self.nor.boot_slot().expect("one image is good");
            self.build = self.nor.bytes(SLOTS[self.slot] + 0x20 + 144, 1)[0];
            self.boot += 1;
            self.since = Instant::now();
            self.active = None;
            self.pending =
                otadata::OtaData::read(&mut self.nor).is_ok_and(|d| d.is_pending(self.slot));
            let mut lines = self.lines.lock().unwrap();
            lines.clear();
            lines.push(format!("build {} starts", self.build));
            drop(lines);
            if self.behaviour() != Behaviour::Panics {
                return;
            }
            self.save_crash(b"panicked at src/fake.rs:1:1");
        }
    }

    fn save_crash(&mut self, message: &[u8]) {
        let mut buf = vec![0; 2048];
        let report = Report {
            build: [self.build; 32],
            uptime_ms: 5,
            registers: [0; REGISTERS],
            message,
            log: b"INFO - starts\n",
            stack: &[0; 1200],
        };
        let n = report.encode(&mut buf).expect("fits");
        buf.truncate(n);
        self.crash = buf;
    }

    fn run(mut self, stop: &AtomicBool) {
        let mut buf = [0; MAX_DATAGRAM];
        while !stop.load(Ordering::Relaxed) {
            if self.pending && self.since.elapsed() > TRIAL {
                self.save_crash(b"not confirmed");
                self.start();
            }
            let Ok((n, from)) = self.sock.recv_from(&mut buf) else {
                continue;
            };
            if self.behaviour() == Behaviour::Mute
                || self.since.elapsed() < BOOT
                || self.hits(self.config.lose)
            {
                continue;
            }
            let times = 1 + u32::from(self.hits(self.config.repeat));
            for _ in 0..times {
                if self.serve(&buf[..n], from) {
                    self.start();
                    break;
                }
            }
        }
    }

    fn send(&mut self, datagram: &[u8], to: SocketAddr) {
        if self.hits(self.config.lose) {
            return;
        }
        for _ in 0..1 + u32::from(self.hits(self.config.repeat)) {
            let _ = self.sock.send_to(datagram, to);
        }
    }

    /// True once in `every` times, at random (xorshift): a fixed rhythm could hit the same chunk
    /// of every sector.
    fn hits(&mut self, every: u32) -> bool {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        every != 0 && self.random.is_multiple_of(every)
    }

    /// Answers one request; whether the board restarts then.
    fn serve(&mut self, datagram: &[u8], from: SocketAddr) -> bool {
        let Ok(r) = Request::decode(datagram) else {
            return false;
        };
        if let Some((when, times)) = &mut self.config.interrupt
            && *times > 0
            && self.active.is_some()
            && match (&r.op, when) {
                (Op::Data { offset, .. }, Interrupt::Data(at)) => *offset >= *at,
                (Op::Finish { .. }, Interrupt::Finish) => true,
                _ => false,
            }
        {
            *times -= 1;
            self.start();
            return false;
        }
        let restart = matches!(
            r.op,
            Op::Finish { .. } | Op::Reject { .. } | Op::Reboot { .. }
        );
        let crash = self.crash.clone();
        let mut entries = [0; 256];
        let reply = match self.answer(&r.op, from, &crash, &mut entries) {
            Ok(Some(reply)) => reply,
            Ok(None) => return false,
            Err(why) => Reply::Refused(why),
        };
        let accepted = reply == Reply::Accepted;
        let mut buf = [0; MAX_DATAGRAM];
        let response = Response { seq: r.seq, reply };
        let response = response.encode(&mut buf).expect("fits a datagram");
        self.send(response, from);
        if let Op::Logs { from: first } = r.op
            && accepted
        {
            self.send_lines(first, from);
        }
        restart && accepted
    }

    fn answer<'a>(
        &mut self,
        op: &Op<'_>,
        from: SocketAddr,
        crash: &'a [u8],
        entries: &'a mut [u8],
    ) -> Result<Option<Reply<'a>>, Refusal> {
        let behaviour = self.behaviour();
        let updatable = !matches!(behaviour, Behaviour::WrongLayout | Behaviour::WrongTable);
        let this = |build: &[u8; 32]| {
            if *build == [self.build; 32] {
                Ok(())
            } else {
                Err(Refusal::Stale)
            }
        };
        Ok(Some(match *op {
            Op::Hello => Reply::Hello(Hello {
                mac: [2, 0, 0, 0, 0, self.config.mac],
                build: if behaviour == Behaviour::OtherBuild {
                    [0xEE; 32]
                } else {
                    [self.build; 32]
                },
                version: "simulated",
                // It does not find itself in any slot it knows.
                slot: if behaviour == Behaviour::WrongTable {
                    0
                } else {
                    self.slot as u8
                },
                state: if self.pending && behaviour != Behaviour::WrongTable {
                    ImageState::Unconfirmed {
                        left_ms: TRIAL.saturating_sub(self.since.elapsed()).as_millis() as u32,
                    }
                } else {
                    ImageState::Confirmed
                },
                boot: self.boot,
                uptime_ms: self.since.elapsed().as_millis() as u32,
                ready: self.since.elapsed() > 2 * BOOT,
                updatable,
                slot_size: SLOT_SIZE,
                crash: !crash.is_empty(),
            }),
            Op::Begin { size, sha256 } => {
                if !updatable {
                    return Err(Refusal::Layout);
                }
                if let Some(a) = &mut self.active
                    && a.last.elapsed() < TRANSFER
                {
                    if a.from != from {
                        return Err(Refusal::Busy);
                    }
                    if a.transfer.is(size, &sha256) {
                        a.last = Instant::now();
                        let next = a.transfer.next();
                        return Ok(Some(Reply::Progress { next }));
                    }
                }
                self.active = None;
                let transfer =
                    Transfer::new::<PowerCut>(1 - self.slot, size, sha256).map_err(refusal)?;
                otadata::prepare(&mut self.nor, self.slot).map_err(ota_refusal)?;
                self.active = Some(Active {
                    transfer,
                    from,
                    last: Instant::now(),
                });
                Reply::Progress { next: 0 }
            }
            Op::Data { offset, bytes } => {
                let a = self
                    .active
                    .as_mut()
                    .filter(|a| a.from == from)
                    .ok_or(Refusal::Order)?;
                a.last = Instant::now();
                match a
                    .transfer
                    .data(&mut self.nor, &mut self.sector, "cam-p4", offset, bytes)
                    .map_err(refusal)?
                {
                    Some(next) => Reply::Progress { next },
                    None => return Ok(None),
                }
            }
            Op::Finish { boot } => {
                self.same_boot(boot)?;
                let a = self
                    .active
                    .take_if(|a| a.from == from)
                    .ok_or(Refusal::Order)?;
                a.transfer
                    .verify(&mut self.nor, &mut self.sector)
                    .map_err(refusal)?;
                otadata::select_new(&mut self.nor, self.slot).map_err(ota_refusal)?;
                Reply::Accepted
            }
            Op::Confirm { build } => {
                this(&build)?;
                if self.pending {
                    otadata::confirm(&mut self.nor, self.slot).map_err(ota_refusal)?;
                    self.pending = false;
                }
                Reply::Accepted
            }
            Op::Reject { build } => {
                this(&build)?;
                if !self.pending || self.behaviour() == Behaviour::WrongTable {
                    return Err(Refusal::Stale);
                }
                otadata::reject(&mut self.nor, self.slot).map_err(ota_refusal)?;
                Reply::Accepted
            }
            Op::Reboot { boot, previous } => {
                self.same_boot(boot)?;
                if previous {
                    otadata::select_previous(&mut self.nor, self.slot, false)
                        .map_err(ota_refusal)?;
                }
                Reply::Accepted
            }
            Op::Checks { first } => {
                let all = [("chip.rev", Verdict::Pass), ("camera", Verdict::Fail)];
                let mut len = 0;
                // One a datagram, so that the host has to ask on.
                for &(id, verdict) in all.iter().skip(usize::from(first)).take(1) {
                    len = mgmt::append(&Check { id, verdict }, entries, len).expect("fits");
                }
                Reply::Checks {
                    total: all.len() as u8,
                    entries: &entries[..len],
                }
            }
            Op::Crash { offset } => {
                let part = crash.get(usize::from(offset)..).unwrap_or(&[]);
                Reply::Crash {
                    total: crash.len() as u16,
                    bytes: &part[..part.len().min(mgmt::CHUNK)],
                }
            }
            Op::ClearCrash => {
                self.crash.clear();
                Reply::Accepted
            }
            Op::Logs { .. } if self.config.log_busy => return Err(Refusal::Busy),
            Op::Logs { .. } | Op::Identify => Reply::Accepted,
            Op::Status => Reply::Status(Status {
                reset: "simulated",
                poe: true,
                done: true,
                other: match otadata::OtaData::read(&mut self.nor)
                    .map_err(|_| Refusal::Flash)?
                    .state_of(1 - self.slot)
                {
                    Some(State::Valid | State::Undefined) => OtherSlot::Confirmed,
                    Some(_) => OtherSlot::Dropped,
                    None => OtherSlot::Empty,
                },
                crashes: 0,
                test_build: false,
            }),
            Op::Level { .. } | Op::Peek { .. } => return Err(Refusal::Unsupported),
        }))
    }

    fn same_boot(&self, boot: u32) -> Result<(), Refusal> {
        if boot == self.boot {
            Ok(())
        } else {
            Err(Refusal::Stale)
        }
    }

    /// The lines from `first` on, one a datagram.
    fn send_lines(&mut self, first: u32, to: SocketAddr) {
        let lines = self.lines.lock().unwrap().clone();
        let first = if first as usize > lines.len() {
            0
        } else {
            first
        };
        for (i, text) in lines.iter().enumerate().skip(first as usize) {
            let mut records = [0; 600];
            let record = Record {
                t_ms: i as u32,
                level: 3,
                target: "fake",
                text,
            };
            let len = mgmt::append(&record, &mut records, 0).expect("fits");
            let log = mgmt::Log {
                boot: self.boot,
                first: i as u32,
                records: &records[..len],
            };
            let mut buf = [0; MAX_DATAGRAM];
            let datagram = log.encode(&mut buf).expect("fits a datagram").to_vec();
            self.send(&datagram, to);
        }
    }
}

fn refusal(e: transfer::Error<PowerCut>) -> Refusal {
    match e {
        transfer::Error::Flash(_) => Refusal::Flash,
        transfer::Error::Size => Refusal::Size,
        transfer::Error::Image => Refusal::Image,
        transfer::Error::Order => Refusal::Order,
        transfer::Error::Hash => Refusal::Hash,
    }
}

fn ota_refusal(e: otadata::Error<PowerCut>) -> Refusal {
    match e {
        otadata::Error::Flash(_) => Refusal::Flash,
        otadata::Error::NotPending => Refusal::Stale,
        otadata::Error::Unconfirmed => Refusal::Unconfirmed,
        otadata::Error::NoPrevious => Refusal::NoPrevious,
    }
}
