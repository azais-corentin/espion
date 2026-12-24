//! Ethernet and IPv6 for bring-up: the EMAC (brought up by esp-hal's `ethernet` driver, RMII,
//! its DMA then run by this crate's rings in [`eth`]) with the IP101G PHY ([`ip101`]),
//! embassy-net with the link-local address of the board's MAC, smoltcp's automatic ICMPv6
//! echo reply (ping), the UDP echo service ([`echo`]) and the camera stream's way past smoltcp
//! (`chunk`). Ported from `poc-p4-stream`'s
//! `src/net/`, whose README ("The Ethernet driver", items 1–4 and 7) explains the workarounds
//! kept here: TX threshold mode with software checksums, the `.dram_dma` section, the slow PHY
//! poll and the socket metadata slots.
//!
//! Pins (`docs/hardware/firmware-rules.md` FW-12): RMII on IO MUX function 3, CRS_DV GPIO28,
//! RXD0 GPIO29, RXD1 GPIO30, TXD0 GPIO34, TXD1 GPIO35, TX_EN GPIO49; the 50 MHz REF_CLK from
//! the PHY into GPIO50 (`ExternalRefClock`); MDC GPIO31 and MDIO GPIO52 through the GPIO
//! matrix; the PHY at [`crate::phy::ADDRESS`]. No PHY reset pin goes to the driver: `main` ran
//! FW-11's pulse through [`crate::phy::reset`] and keeps `PHY_RST_N` driven high, and the PHY
//! is never reset by hardware again once the MAC is up.
//!
//! Checks: `eth.emac`, `eth.link`, `eth.mdix` (on every link change), `eth.counters` (after the
//! link comes up and at the end of each burst of echo traffic); `EVENT eth.link` on each link
//! change; the status line's fields ([`status`]).

#[cfg(not(feature = "boost-test"))]
pub mod chunk;
mod echo;
mod eth;
mod ip101;
pub mod mgmt;
#[cfg(not(feature = "boost-test"))]
pub mod stamp;

use core::fmt;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_net::{Config, Ipv6Address, Ipv6Cidr, Runner, Stack, StackResources, StaticConfigV6};
use embassy_time::{Duration, Instant, Timer};
use esp_hal::Blocking;
use esp_hal::ethernet::clock::ExternalRefClock;
use esp_hal::ethernet::{Ethernet, EthernetDmaStorage, RmiiPinBundle};
use esp_hal::gpio::{Input, InputConfig, Pull};
use esp_hal::peripherals::{
    ETH, GPIO28, GPIO29, GPIO30, GPIO31, GPIO34, GPIO35, GPIO49, GPIO50, GPIO52,
};
use static_cell::ConstStaticCell;

use crate::report::{self, Verdict};
use crate::{check, chip, event, status_led};

use eth::{IC_EVERY, RING_BYTES, RX_DESCRIPTORS, TX_DESCRIPTORS};
use ip101::{LINK_POLL, Report, report as phy_report};

/// Prefix length of the link-local address.
const PREFIX_LEN: u8 = 64;
/// Socket slots of the stack: the echo service's, the management service's, and the camera
/// stream's or the boost test's commands; PTP's two.
const SOCKETS: usize = 5;
/// How long after the EMAC's start the link may take (`eth.link`).
const LINK_TIMEOUT: Duration = Duration::from_secs(10);
/// GPIO50 reads taken before the EMAC starts: a running 50 MHz REF_CLK reads both levels.
const REF_CLK_SAMPLES: u32 = 10_000;

/// The EMAC and the RMII pads.
pub struct Pins {
    pub eth: ETH<'static>,
    pub ref_clk: GPIO50<'static>,
    pub rxd0: GPIO29<'static>,
    pub rxd1: GPIO30<'static>,
    pub crs_dv: GPIO28<'static>,
    pub txd0: GPIO34<'static>,
    pub txd1: GPIO35<'static>,
    pub tx_en: GPIO49<'static>,
    pub mdc: GPIO31<'static>,
    pub mdio: GPIO52<'static>,
}

/// Proof that the EMAC is up (its clocks on, out of reset): what the PTP clock needs. It also
/// carries the stack for services started later.
pub struct EmacUp {
    stack: Stack<'static>,
}

impl EmacUp {
    /// The network stack (link-local IPv6).
    pub fn stack(&self) -> Stack<'static> {
        self.stack
    }
}

/// esp-hal's descriptor rings and buffers, one of each: `Ethernet::new` needs them to bring the
/// EMAC up, and [`eth::Eth::take_over`] stops their use (internal RAM; esp-hal's
/// `InternalMemory`, 64-byte aligned).
type HalStorage = EthernetDmaStorage<1, 1>;

/// esp-hal's storage, in the `.dram_dma` section of `dram_dma.x`: at 0x4FF40000 or above,
/// where esp-hal's DMA buffer check (which assumes a 256 KiB L2 cache) accepts it
/// (poc-p4-stream README, "The Ethernet driver", item 3). NOLOAD, so [`hal_storage`] zeroes
/// it.
#[unsafe(link_section = ".dram_dma")]
static mut HAL_DMA: MaybeUninit<HalStorage> = MaybeUninit::uninit();
static HAL_DMA_TAKEN: AtomicBool = AtomicBool::new(false);

/// esp-hal's storage, zeroed (the value of `EthernetDmaStorage::new()`). Once only.
fn hal_storage() -> &'static mut HalStorage {
    assert!(
        !HAL_DMA_TAKEN.swap(true, Ordering::AcqRel),
        "DMA storage taken twice"
    );
    // SAFETY: first and only reference to `HAL_DMA` (checked above). The storage holds only
    // integers (descriptor words and buffer bytes), so all-zero is a valid value, and it is
    // the one `EthernetDmaStorage::new()` builds.
    unsafe {
        let p = (&raw mut HAL_DMA).cast::<HalStorage>();
        p.write_bytes(0, 1);
        &mut *p
    }
}

static RESOURCES: ConstStaticCell<StackResources<SOCKETS>> =
    ConstStaticCell::new(StackResources::new());

/// Whether the EMAC is up (the status line's link field reads `off` until then).
static EMAC_RUNNING: AtomicBool = AtomicBool::new(false);

/// The driver embassy-net runs.
type Driver = eth::Eth;
/// PSRAM the echo service takes.
pub const ECHO_PSRAM_LEN: usize = echo::PSRAM_LEN;

/// Checks REF_CLK, brings up the EMAC and the stack (`eth.emac`), spawns the runner, the link
/// task (which judges `eth.link`: the auto-negotiation outlasts the other checks) and the echo
/// service on `spawner` (its buffers in `echo_psram`, [`ECHO_PSRAM_LEN`] bytes; without it, no
/// echo). `None` if the EMAC did not come up.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, in `main`'s future on the main stack; the runner (with esp-hal's \
    `Ethernet` inside) passes through it on its way to its task"
)]
pub async fn start(
    spawner: Spawner,
    mut pins: Pins,
    echo_psram: Option<&'static mut [u8]>,
) -> Option<EmacUp> {
    let high = ref_clk_highs(pins.ref_clk.reborrow());
    if high == 0 || high == REF_CLK_SAMPLES {
        check!(
            Verdict::Fail,
            "eth.emac",
            "eth 4",
            "no REF_CLK on GPIO50: {} of {REF_CLK_SAMPLES} reads high; EMAC not started (its DMA reset would never complete)",
            high
        );
        check!(Verdict::Skip, "eth.link", "eth 1, board 21", "no EMAC");
        return None;
    }
    let (stack, runner) = bring_up(pins, high)?;
    EMAC_RUNNING.store(true, Ordering::Relaxed);
    spawner.spawn(net_task(runner).unwrap());
    spawner.spawn(link_task().unwrap());
    spawner.spawn(rx_guard().unwrap());
    match echo_psram {
        Some(m) => echo::start(spawner, stack, m),
        None => log::error!("eth.echo: no PSRAM for its buffers, no echo service"),
    }
    Some(EmacUp { stack })
}

/// GPIO50 read [`REF_CLK_SAMPLES`] times as a plain input (no pull; it is never an output):
/// how many reads were high. The PHY's 50 MHz clock runs from its own crystal, so a running
/// clock reads both levels; 0 or all means it is stuck, and the EMAC's DMA soft reset in
/// `Ethernet::new` would wait for it forever.
fn ref_clk_highs(pin: GPIO50<'_>) -> u32 {
    let input = Input::new(pin, InputConfig::default().with_pull(Pull::None));
    (0..REF_CLK_SAMPLES)
        .map(|_| u32::from(input.is_high()))
        .sum()
}

/// The EMAC (esp-hal's driver initialises it and the PHY over MDIO), the take-over of its DMA
/// and the stack. Logs `eth.emac`.
#[allow(
    clippy::large_stack_frames,
    reason = "once at boot, on the main stack: embassy-net builds its interface state there"
)]
#[inline(never)]
fn bring_up(p: Pins, ref_clk_high: u32) -> Option<(Stack<'static>, Runner<'static, Driver>)> {
    let mac = chip::mac();
    let address = Ipv6Address::from(espion_proto::cam::link_local(mac));
    let hal: Ethernet<'static, Blocking, ip101::Ip101> = match Ethernet::new(
        p.eth,
        hal_storage(),
        mac,
        ip101::Ip101::new(crate::phy::ADDRESS),
        RmiiPinBundle {
            clock: ExternalRefClock::new(p.ref_clk),
            rxd0: p.rxd0,
            rxd1: p.rxd1,
            rx_dv: p.crs_dv,
            txd0: p.txd0,
            txd1: p.txd1,
            tx_en: p.tx_en,
            mdc: p.mdc,
            mdio: p.mdio,
        },
    ) {
        Ok(e) => e,
        Err(e) => {
            check!(
                Verdict::Fail,
                "eth.emac",
                "eth 4",
                "DMA reset completed, PHY init over the EMAC's MDIO failed: {e:?}"
            );
            check!(Verdict::Skip, "eth.link", "eth 1, board 21", "no EMAC");
            return None;
        }
    };
    let (eth, opmode) = eth::Eth::take_over(hal);
    let id = phy_report().id;
    check!(
        Verdict::Pass,
        "eth.emac",
        "eth 4",
        "RMII, REF_CLK in on GPIO50 ({ref_clk_high} of {REF_CLK_SAMPLES} reads high), DMA reset completed; PHY {:04x}:{:04x} at MDIO {}, BMCR soft reset; DMA operation mode {:08x} -> {:08x} (TX threshold 64 B); own rings {RX_DESCRIPTORS} RX + {TX_DESCRIPTORS} TX ({RING_BYTES} B), TX interrupt every {IC_EVERY} frames",
        id.0,
        id.1,
        crate::phy::ADDRESS,
        opmode.before,
        opmode.after,
    );
    #[cfg(not(feature = "boost-test"))]
    chunk::set_source(mac, address);
    let config = Config::ipv6_static(StaticConfigV6 {
        address: Ipv6Cidr::new(address, PREFIX_LEN),
        gateway: None,
        dns_servers: Default::default(),
    });
    let rng = esp_hal::rng::Rng::new();
    let seed = (u64::from(rng.random()) << 32) | u64::from(rng.random());
    let up = embassy_net::new(eth, config, RESOURCES.take(), seed);
    log::info!(
        "net: stack up, {address}/{PREFIX_LEN}, ping and UDP echo on port {}",
        echo::PORT
    );
    Some(up)
}

/// embassy-net's runner: smoltcp and the driver.
#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Driver>) -> ! {
    runner.run().await
}

/// Wakes the runner every [`LINK_POLL`] so the PHY's link is read, and reports each link change
/// (`EVENT eth.link`, `eth.mdix`, D1's blink). The first link is `eth.link`'s PASS; none within
/// [`LINK_TIMEOUT`] its FAIL.
#[embassy_executor::task]
async fn link_task() -> ! {
    let mut seen = 0;
    let start = Instant::now();
    let mut judged = false;
    loop {
        Timer::after(LINK_POLL).await;
        ip101::LINK_WAKER.wake();
        let r = phy_report();
        if r.changes != seen {
            seen = r.changes;
            link_changed(&r);
        }
        if !judged && (r.up || start.elapsed() > LINK_TIMEOUT) {
            judged = true;
            judge_link(&r, start.elapsed());
            crate::power::check_stable();
            // Again, with the link, for a monitor that opened the port after the boot checks.
            report::summary();
        }
    }
}

/// How often [`rx_guard`] looks.
const GUARD_EVERY: Duration = Duration::from_millis(100);
/// Looks in a row that make a locked receiver.
const GUARD_LOOKS: u32 = 2;
/// Receiver restarts in a row without a frame after which the board restarts.
const GUARD_TRIES: u32 = 3;

/// Brings a board whose receiver locked up back ([`eth`], "No frame is flushed"): it would answer
/// nobody, not even an update, while it goes on sending. It shows as frames lost to the RX FIFO and
/// none received. Restarting the receiver did not clear the one lock-up known; the board's
/// restart did.
#[embassy_executor::task]
async fn rx_guard() -> ! {
    let mut seen = Errors::now();
    let (mut looks, mut tries) = (0, 0);
    loop {
        Timer::after(GUARD_EVERY).await;
        let now = Errors::now();
        let received = now.c.rx_frames != seen.c.rx_frames;
        let lost = now.m.fifo_overflow != seen.m.fifo_overflow;
        seen = now;
        if received {
            (looks, tries) = (0, 0);
        } else if lost {
            looks += 1;
        }
        if looks < GUARD_LOOKS {
            continue;
        }
        looks = 0;
        tries += 1;
        rx_locked(tries);
        if tries >= GUARD_TRIES {
            // For the log to leave.
            Timer::after(GUARD_EVERY).await;
            crate::power::force_off();
            esp_hal::system::software_reset();
        }
    }
}

/// Restarts the receiver, for the `tries`-th time in a row.
#[inline(never)]
fn rx_locked(tries: u32) {
    let was = eth::rx_state();
    let between = eth::rx_restart();
    event!(
        "eth.rx",
        "receiver locked up (DMA state {}, debug {:08x}), restarted (state {}, debug {:08x}), try {} of {}",
        was.dma,
        was.debug,
        between.dma,
        between.debug,
        tries,
        GUARD_TRIES
    );
}

/// `eth.link`, `after` the EMAC's start.
#[inline(never)]
fn judge_link(r: &Report, after: Duration) {
    if r.up {
        check!(
            Verdict::Pass,
            "eth.link",
            "eth 1, board 21",
            "up after {} ms: {} (BMSR {:04x}, ANAR {:04x}, ANLPAR {:04x})",
            after.as_millis(),
            r.link(),
            r.bmsr,
            r.anar,
            r.anlpar
        );
        check_counters("after link-up");
    } else {
        check!(
            Verdict::Fail,
            "eth.link",
            "eth 1, board 21",
            "no link in {} s (BMSR {:04x}, ANAR {:04x}, ANLPAR {:04x})",
            LINK_TIMEOUT.as_secs(),
            r.bmsr,
            r.anar,
            r.anlpar
        );
    }
}

#[inline(never)]
fn link_changed(r: &Report) {
    status_led::LINK_UP.store(r.up, Ordering::Relaxed);
    if r.up {
        event!(
            "eth.link",
            "up {} (BMSR {:04x}, ANAR {:04x}, ANLPAR {:04x})",
            r.link(),
            r.bmsr,
            r.anar,
            r.anlpar
        );
    } else {
        event!("eth.link", "down (BMSR {:04x})", r.bmsr);
    }
    // FW-13: a reading, never a fault; POLARITY = 1 is the board's wiring (receive pair
    // inverted on purpose).
    check!(
        Verdict::Info,
        "eth.mdix",
        "eth 1, board 21",
        "link {}: page 16 reg 18 = {:04x}: {} (bit 9), polarity {} (bit 8)",
        r.link(),
        r.status18,
        r.mdix(),
        r.polarity()
    );
}

/// The EMAC's error counters: the driver's ([`eth::Counters`]) and the DMA's missed frames.
#[derive(Clone, Copy)]
struct Errors {
    c: eth::Counters,
    m: eth::Missed,
}

impl Errors {
    fn now() -> Self {
        Self {
            c: eth::counters(),
            m: eth::dma_missed(),
        }
    }

    fn total(&self) -> u32 {
        self.c.errors() + self.m.no_descriptor + self.m.fifo_overflow
    }
}

/// `rx=… tx=… err=…`, then the breakdown of `err` when it is not 0 or with `{:#}`. The status
/// line stays short: a log line stalls the executor for as long as USB Serial/JTAG takes to
/// carry it ([`eth::RX_DESCRIPTORS`]).
impl fmt::Display for Errors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (c, m) = (&self.c, &self.m);
        let total = self.total();
        write!(f, "rx={} tx={} err={total}", c.rx_frames, c.tx_frames)?;
        if total == 0 && !f.alternate() {
            return Ok(());
        }
        write!(
            f,
            " [crc={} len={} ovf={} phy={} csum={} oth={} part={} miss={} fifo={} txerr={} txuf={}]",
            c.rx_crc,
            c.rx_length,
            c.rx_overflow,
            c.rx_phy,
            c.rx_checksum,
            c.rx_other,
            c.rx_partial,
            m.no_descriptor,
            m.fifo_overflow,
            c.tx_errors,
            c.tx_underflows
        )
    }
}

/// `eth.counters`: every RX drop and TX error the driver saw and the DMA's missed frames since
/// boot, PASS when all are 0. The P4's EMAC has no MMC counter block: the `esp32p4` 0.3 PAC's
/// `EMAC_MAC` ends at 0xDC (no MMC registers at 0x100), so these are all there is.
#[inline(never)]
fn check_counters(when: &str) {
    let e = Errors::now();
    check!(
        Verdict::of(e.total() == 0),
        "eth.counters",
        "eth 2, board 21",
        "{when}: {e:#} (no MMC block on the P4 EMAC)"
    );
}

/// The network's fields of the status line: link, MDI-X and polarity, frame and error counts,
/// echo counts and the echo rate since the previous call. Called by `main` once per status
/// line.
pub fn status() -> Status {
    Status {
        running: EMAC_RUNNING.load(Ordering::Relaxed),
        link: phy_report(),
        errors: Errors::now(),
        echo: echo::rates(),
    }
}

/// See [`status`].
pub struct Status {
    running: bool,
    link: Report,
    errors: Errors,
    echo: echo::Rates,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.running {
            return f.write_str("link=off");
        }
        let l = &self.link;
        write!(
            f,
            "link={} mdix={} pol={} {} {}",
            l.link(),
            l.mdix(),
            l.polarity(),
            self.errors,
            self.echo
        )
    }
}
