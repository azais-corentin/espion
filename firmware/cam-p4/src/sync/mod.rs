//! One time for the whole rig, and frames started on it (docs/timing.md): PTP between the
//! boards ([`port`]), the PTP clock tied to the capture timer by its PPS ([`cam_logic::servo`]), and
//! the camera's trigger from that timer ([`trigger`]). Not in the `boost-test` and `led-test`
//! builds.

pub mod port;
pub mod trigger;

use core::fmt;

use cam_logic::servo;
use embassy_executor::Spawner;
use embassy_net::Stack;
use esp32p4_emac_ptp::{Rollover, Source};
use esp32p4_etm::Etm;
use espion_proto::cam::{
    PpsMode, PpsState, PtpClock, PtpPort, PtpRollover, PtpSource, PtpStamps, PtpState, PtpTransport,
};
use statime::observability::port::PortState;

use crate::boost::Boost;
use crate::net::stamp;
use crate::pps::{self, Pps};
use crate::{chip, logs};

pub use port::PSRAM_LEN;

/// Starts PTP on `stack` and the servo on the PPS capture the boot check leaves; `psram`:
/// [`PSRAM_LEN`] bytes. `boost`: the LEDs' supply.
pub fn start(
    spawner: Spawner,
    stack: Stack<'static>,
    mut pps: Pps,
    etm: Etm,
    psram: &'static mut [u8],
    boost: Option<Boost>,
) {
    // It logs what it receives at `info`, and as warnings the Delay_Resps that come after the next
    // Delay_Req, which goes out at random times: nothing is wrong with those.
    logs::set_level("statime", log::LevelFilter::Error);
    let Some(clock) = pps.follow_boundaries(etm) else {
        return;
    };
    // SAFETY: the boot checks are over; those ETM and GPIO ETM channels are used nowhere else.
    let Some(hw) = (unsafe { trigger::Hardware::new(pps, etm, clock.reader()) }) else {
        log::error!("sync: STROBE's timer is not there, no triggered frames");
        return;
    };
    port::start(spawner, stack, clock, chip::mac(), psram);
    spawner.spawn(trigger::task(hw, boost).unwrap());
}

/// The PTP part of the camera stream's state; `None` before the port's first report.
pub fn state() -> Option<PtpState> {
    let s = port::status()?;
    let c = stamp::counters();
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
            source: match pps::CONFIG.source {
                Source::Xtal => PtpSource::Xtal,
                Source::PllF80m => PtpSource::PllF80m,
            },
            rollover: match pps::CONFIG.rollover {
                Rollover::Digital => PtpRollover::Digital,
                Rollover::Binary => PtpRollover::Binary,
            },
            increment_ps: pps::CONFIG.increment_ps(),
        },
        transport: PtpTransport::Udp6LinkLocal,
        stamps: PtpStamps {
            tx_event: c.tx_event,
            rx_event: c.rx_event,
            tx_missing: c.tx_missing,
            rx_missing: c.rx_missing,
            unclaimed: c.unclaimed,
        },
        pps: Some(PpsState {
            gpio: pps::GPIO_OUT,
            mode: PpsMode::Fixed {
                ctrl: pps::EDGE_CTRL,
            },
            tick_ps: servo::TICK_NS as u32 * 1000,
            captures: trigger::edges(),
            // The servo judges the spacing.
            spacing_min_ticks: 0,
            spacing_max_ticks: 0,
        }),
    })
}

/// The status line's fields.
pub fn status() -> Status {
    Status
}

/// See [`status`].
pub struct Status;

impl fmt::Display for Status {
    #[allow(
        clippy::large_stack_frames,
        reason = "the copies of the port's and the trigger's figures; called from the status task only, on the \
        main stack"
    )]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = trigger::stats();
        match port::status() {
            None => f.write_str("ptp=off")?,
            Some(s) => {
                write!(
                    f,
                    "ptp={:?}{}{} gm={:02x}{:02x}",
                    s.port,
                    if s.joining { "/joining" } else { "" },
                    if s.settled { "" } else { "/unsettled" },
                    s.grandmaster[4],
                    s.grandmaster[5],
                )?;
                if let (Some(o), Some(d)) = (s.offset_ns, s.mean_delay_ns) {
                    write!(f, " offset={o}ns delay={d}ns")?;
                }
                write!(
                    f,
                    " freq={}ppb steps={} dropped={} unmatched={}/{} call={}us",
                    s.freq_ppb,
                    s.steps,
                    port::dropped(),
                    s.unmatched.0,
                    s.unmatched.1,
                    crate::cpu::cycles_to_ns(s.max_call_cycles) / 1000,
                )?;
            }
        }
        write!(
            f,
            " servo={} edges={} edge_err={}ns xvs={} left_out={} latency={}..{}ns frame_end={}..{}us",
            if t.locked { "locked" } else { "unlocked" },
            t.edges,
            t.edge_error,
            t.triggered,
            t.skipped,
            t.latency_min,
            t.latency_max,
            t.frame_end_min,
            t.frame_end_max,
        )
    }
}
