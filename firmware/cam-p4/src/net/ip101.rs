//! The IP101G PHY (U1) for esp-hal's EMAC driver, over the clause 22 registers and the
//! IP101G's page 16 register 18, with the link polled at most every [`LINK_POLL`] (from
//! `poc-p4-stream`, `src/net/ip101.rs`).
//!
//! esp-hal's `GenericPhy` reads BMSR twice and ANLPAR on every `poll_link` and wakes the
//! caller each time; embassy-net calls `link_state` at the end of every poll of its runner, so
//! the runner would never sleep (poc-p4-stream README, "The Ethernet driver", item 4). This
//! driver keeps the last state, reads the PHY again only when [`LINK_POLL`] has passed, and is
//! woken by [`super::link_task`] instead.
//!
//! Speed and duplex come from the highest common ability of ANAR and ANLPAR (IEEE 802.3
//! Annex 28B priority: 100BASE-TX full, 100BASE-TX half, 10BASE-T full, 10BASE-T half).
//!
//! FW-11: [`Ip101::init`] does a BMCR soft reset only; the hardware reset is `main`'s, before
//! the EMAC starts. FW-13: nothing here writes page 16 register 16 (AUTO_MDIX_DIS); the only
//! paged access is a read of register 18, with page 16 selected and left selected.

use core::cell::Cell;
use core::task::Context;

use critical_section::Mutex;
use embassy_time::{Duration, Instant};
use esp_hal::asynch::AtomicWaker;
use esp_hal::delay::Delay;
use esp_hal::ethernet::mac::{Duplex, LinkState, Speed};
use esp_hal::ethernet::phy::{
    ANAR, ANLPAR, BMCR, BMSR, MdioBus, PHYIDR1, PHYIDR2, Phy, PhyError, an, bmcr, bmsr,
};

/// How often the link is read from the PHY.
pub const LINK_POLL: Duration = Duration::from_millis(500);
/// Longest wait for the BMCR reset bit to clear (IEEE 802.3 22.2.4.1.1: 0.5 s).
const RESET_TIMEOUT_US: u32 = 500_000;
/// Page Control Register: bits 4..0 select the page registers 16 to 31 show (IP101G datasheet
/// §4.1 p.20, default 0x10).
const PAGE_SELECT: u8 = 20;
/// The page of the PHY-specific registers, the default.
const PAGE_16: u16 = 16;
/// Page 16 register 18: PHY Status Monitoring (datasheet p.27).
const STATUS_MONITOR: u8 = 18;
/// Register 18 bit 9: 1 = auto-MDIX selected the MDI-X channel.
pub const MDIX: u16 = 1 << 9;
/// Register 18 bit 8: 1 = the receive pair's N/P polarity is reversed.
pub const POLARITY: u16 = 1 << 8;

/// Woken by the link task every [`LINK_POLL`]; registered by the runner's `link_state`.
pub static LINK_WAKER: AtomicWaker = AtomicWaker::new();

/// What the PHY reported at the last link poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// PHYIDR1 and PHYIDR2 read at init.
    pub id: (u16, u16),
    /// BMSR (second of two reads: the link bit latches low).
    pub bmsr: u16,
    /// Our advertisement.
    pub anar: u16,
    /// The link partner's abilities.
    pub anlpar: u16,
    /// Page 16 register 18, read at the last link change ([`MDIX`], [`POLARITY`]).
    pub status18: u16,
    /// Link up and auto-negotiation complete.
    pub up: bool,
    /// 100 Mbit/s (else 10), valid when `up`.
    pub speed_100: bool,
    /// Full duplex, valid when `up`.
    pub full_duplex: bool,
    /// Link polls so far.
    pub polls: u32,
    /// Changes of (`up`, `speed_100`, `full_duplex`) so far, from down at start-up.
    pub changes: u32,
}

impl Report {
    /// The link as the status line shows it: `100FD`, `10HD`, `down`.
    pub fn link(&self) -> &'static str {
        match (self.up, self.speed_100, self.full_duplex) {
            (false, _, _) => "down",
            (true, true, true) => "100FD",
            (true, true, false) => "100HD",
            (true, false, true) => "10FD",
            (true, false, false) => "10HD",
        }
    }

    /// The channel auto-MDIX selected.
    pub fn mdix(&self) -> &'static str {
        if self.status18 & MDIX != 0 {
            "MDIX"
        } else {
            "MDI"
        }
    }

    /// The receive pair's polarity.
    pub fn polarity(&self) -> &'static str {
        if self.status18 & POLARITY != 0 {
            "reversed"
        } else {
            "normal"
        }
    }
}

static REPORT: Mutex<Cell<Report>> = Mutex::new(Cell::new(Report {
    id: (0, 0),
    bmsr: 0,
    anar: 0,
    anlpar: 0,
    status18: 0,
    up: false,
    speed_100: false,
    full_duplex: false,
    polls: 0,
    changes: 0,
}));

/// The last link poll's report.
pub fn report() -> Report {
    critical_section::with(|cs| REPORT.borrow(cs).get())
}

/// The PHY at a fixed MDIO address.
pub struct Ip101 {
    addr: u8,
    state: Option<LinkState>,
    last_poll: Option<Instant>,
}

impl Ip101 {
    pub const fn new(addr: u8) -> Self {
        Self {
            addr,
            state: None,
            last_poll: None,
        }
    }

    fn read_link<M: MdioBus>(&mut self, mdio: &mut M) -> LinkState {
        let _ = mdio.read(self.addr, BMSR);
        let bmsr_val = mdio.read(self.addr, BMSR);
        let anar = mdio.read(self.addr, ANAR);
        let anlpar = mdio.read(self.addr, ANLPAR);
        let up = bmsr_val & bmsr::LINK_STATUS != 0 && bmsr_val & bmsr::AN_COMPLETE != 0;
        let common = anar & anlpar;
        let (speed, duplex) = if common & an::BASE_100_FULL != 0 {
            (Speed::_100M, Duplex::Full)
        } else if common & an::BASE_100_HALF != 0 {
            (Speed::_100M, Duplex::Half)
        } else if common & an::BASE_10_FULL != 0 {
            (Speed::_10M, Duplex::Full)
        } else {
            (Speed::_10M, Duplex::Half)
        };
        let state = LinkState { up, speed, duplex };
        let changed = match self.state {
            None => up,
            Some(s) => s.up != up || (up && (s.speed != state.speed || s.duplex != state.duplex)),
        };
        // Page 16 register 18 on every change only: two more MDIO frames.
        let status18 = changed.then(|| {
            mdio.write(self.addr, PAGE_SELECT, PAGE_16);
            mdio.read(self.addr, STATUS_MONITOR)
        });
        self.state = Some(state);
        critical_section::with(|cs| {
            let cell = REPORT.borrow(cs);
            let r = cell.get();
            cell.set(Report {
                bmsr: bmsr_val,
                anar,
                anlpar,
                status18: status18.unwrap_or(r.status18),
                up,
                speed_100: speed == Speed::_100M,
                full_duplex: duplex == Duplex::Full,
                polls: r.polls.wrapping_add(1),
                changes: r.changes.wrapping_add(u32::from(changed)),
                ..r
            });
        });
        state
    }
}

impl Phy for Ip101 {
    fn init<M: MdioBus>(&mut self, mdio: &mut M) -> Result<(), PhyError> {
        let id = (mdio.read(self.addr, PHYIDR1), mdio.read(self.addr, PHYIDR2));
        if id != crate::phy::ID {
            return Err(PhyError::NotFound);
        }
        critical_section::with(|cs| {
            let cell = REPORT.borrow(cs);
            cell.set(Report { id, ..cell.get() });
        });
        mdio.write(self.addr, BMCR, bmcr::RESET);
        let delay = Delay::new();
        let mut waited = 0;
        while mdio.read(self.addr, BMCR) & bmcr::RESET != 0 {
            if waited >= RESET_TIMEOUT_US {
                return Err(PhyError::Timeout);
            }
            delay.delay_micros(10);
            waited += 10;
        }
        let adv = an::BASE_10_HALF | an::BASE_10_FULL | an::BASE_100_HALF | an::BASE_100_FULL;
        // Selector field 00001: IEEE 802.3.
        mdio.write(self.addr, ANAR, adv | 0x0001);
        let ctrl = mdio.read(self.addr, BMCR);
        mdio.write(self.addr, BMCR, ctrl | bmcr::ANEN | bmcr::RESTART_AN);
        Ok(())
    }

    fn poll_link<M: MdioBus>(&mut self, mdio: &mut M, cx: Option<&mut Context<'_>>) -> LinkState {
        if let Some(cx) = cx {
            LINK_WAKER.register(cx.waker());
        }
        // The link task wakes the runner every LINK_POLL; allow for the runner being late or
        // early by up to a tenth of it, so each wake reads the PHY once.
        let due = self
            .last_poll
            .is_none_or(|t| t.elapsed() >= LINK_POLL - LINK_POLL / 10);
        match self.state {
            Some(state) if !due => state,
            _ => {
                self.last_poll = Some(Instant::now());
                self.read_link(mdio)
            }
        }
    }

    fn address(&self) -> u8 {
        self.addr
    }
}
