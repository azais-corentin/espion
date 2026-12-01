//! PTP on this board: the EMAC's IEEE 1588 clock (`esp32p4-emac-ptp`) steered by statime
//! ([`port`]), started for every service; and, with the feature `ptp-checks`, the board checks
//! of the clock (`check`), selected by `CHECKS`.

#[cfg(feature = "ptp-checks")]
mod check;
pub mod port;
pub mod pps;

use core::cell::Cell;

use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_net::Stack;
use esp32p4_emac_ptp::{Clock, Config, Reader, Rollover, Snapshot, Source, Timestamp};
use log::{error, info};

pub use port::PSRAM_LEN;

#[cfg(feature = "ptp-checks")]
pub use check::run as run_checks;

/// The clock this firmware runs: PLL_F80M (12.5 ns) with the shortest increment that leaves
/// 3 % of steering room (28 units of 2⁻³¹ s, 13.04 ns), binary rollover: the only one whose
/// faster PPS0 rates are regular (README, "PTP checks"). RX stamps on PTPv2 Sync, Follow_Up,
/// Delay_Req, Delay_Resp and the Pdelay messages only (`SNAPTYPSEL` 1): stamping every frame
/// (`TSENALL`) locked the RX path up after a FIFO overflow (README, "PTP").
pub const CONFIG: Config =
    Config::new(Source::PllF80m, Rollover::Binary).with_snapshot(Snapshot::Filter {
        snap_type: 1,
        events_only: false,
        master: false,
    });

/// Board checks run at boot with the feature `ptp-checks` (README, "PTP"), after the network
/// is up and before PTP starts.
#[cfg(feature = "ptp-checks")]
pub const CHECKS: &[check::Check] = &[check::Check::Clock, check::Check::Etm, check::Check::Pps];

static READER: Mutex<Cell<Option<Reader>>> = Mutex::new(Cell::new(None));

/// The running clock's read-only view; `None` before [`start`].
pub fn reader() -> Option<Reader> {
    critical_section::with(|cs| READER.borrow(cs).get())
}

/// Starts the clock at time 0 with [`CONFIG`] and the statime port on `stack`, the port's task
/// and buffers in `psram` ([`PSRAM_LEN`] bytes). The network is up (the EMAC's clocks are on).
#[inline(never)]
pub fn start(spawner: Spawner, stack: Stack<'static>, psram: &'static mut [u8]) {
    // SAFETY: the EMAC is up (`net::start` returned a stack); this is the clock's one owner
    // from here on (the checks, which start their own, have finished).
    let clock = match unsafe { Clock::start(CONFIG, Timestamp::default()) } {
        Ok(c) => c,
        Err(e) => {
            error!("ptp: clock start failed: {e}");
            return;
        }
    };
    critical_section::with(|cs| READER.borrow(cs).set(Some(clock.reader())));
    info!(
        "ptp: clock {:?} {:?}, increment {} ps, nominal addend {}",
        CONFIG.source,
        CONFIG.rollover,
        CONFIG.increment_ps(),
        clock.reader().nominal_addend()
    );
    let mut mac = [0u8; 6];
    mac.copy_from_slice(esp_hal::efuse::base_mac_address().as_bytes());
    let mut clock = clock;
    if let Err(e) = clock.pps_fixed(pps::CTRL) {
        error!("ptp: PPS0 control {}: {e}", pps::CTRL);
    }
    pps::start(spawner);
    port::start(spawner, stack, clock, mac, psram);
}

/// The PTP state for the camera stream's `State` (protocol version 9); `None` before the
/// port's first report.
pub fn state() -> Option<espion_proto::cam::PtpState> {
    use espion_proto::cam::{
        PtpClock, PtpPort, PtpRollover, PtpSource, PtpStamps, PtpState, PtpTransport,
    };
    use statime::observability::port::PortState;
    let s = port::status()?;
    let c = crate::net::stamp::counters();
    Some(PtpState {
        port: match s.port {
            PortState::Initializing => PtpPort::Initializing,
            PortState::Faulty => PtpPort::Faulty,
            PortState::Disabled => PtpPort::Disabled,
            PortState::Listening => PtpPort::Listening,
            PortState::PreMaster => PtpPort::PreMaster,
            PortState::Master => PtpPort::Master,
            PortState::Passive => PtpPort::Passive,
            PortState::Uncalibrated => PtpPort::Uncalibrated,
            PortState::Slave => PtpPort::Slave,
        },
        grandmaster: s.grandmaster,
        offset_ns: s.offset_ns,
        mean_delay_ns: s.mean_delay_ns,
        freq_ppb: s.freq_ppb,
        steps: s.steps,
        clock: PtpClock {
            source: match CONFIG.source {
                Source::Xtal => PtpSource::Xtal,
                Source::PllF80m => PtpSource::PllF80m,
            },
            rollover: match CONFIG.rollover {
                Rollover::Digital => PtpRollover::Digital,
                Rollover::Binary => PtpRollover::Binary,
            },
            increment_ps: CONFIG.increment_ps(),
        },
        transport: PtpTransport::Udp6LinkLocal,
        stamps: PtpStamps {
            tx_event: c.tx_event,
            rx_event: c.rx_event,
            tx_missing: c.tx_missing,
            rx_missing: c.rx_missing,
            unclaimed: c.unclaimed,
        },
        pps: Some(pps::state()),
    })
}
