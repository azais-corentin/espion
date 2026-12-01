//! The board's made-up PTP state, the default of [`Sensor::ptp`](super::Sensor::ptp): a lock
//! to a master from the board's start. Nothing is timed: the figures come from the time since
//! the start.

use std::time::Duration;

use espion_proto::cam::{
    PpsMode, PpsState, PtpClock, PtpPort, PtpRollover, PtpSource, PtpStamps, PtpState, PtpTransport,
};

/// The port listens this long after the board's start (no master yet).
const PTP_LISTEN_S: f64 = 3.0;
/// Then it is uncalibrated this long (the master chosen, its clock stepped, the frequency
/// being found), then slave.
const PTP_UNCALIBRATED_S: f64 = 2.0;
/// Time constant of the servo, s: the offset and the frequency correction settle with it.
const PTP_SETTLE_S: f64 = 1.5;
/// Offset from the master when the port turns slave, ns.
const PTP_OFFSET_START_NS: f64 = 50_000.0;
/// The frequency correction the servo settles at, ppb.
const PTP_FREQ_PPB: f64 = -2_400.0;
/// Sync and Delay_Req messages per second (as `poc-p4-stream` and `ptp4l` are configured).
const PTP_EVENT_HZ: f64 = 8.0;
/// The board's own `clockIdentity` (EUI-64 of [`FAKE_MAC`]); the grandmaster while it
/// listens.
const FAKE_CLOCK_IDENTITY: [u8; 8] = [0x02, 0x00, 0x45, 0xff, 0xfe, 0x53, 0x92, 0x81];
/// The default board MAC (locally administered), the one its clock identity is made from.
pub const FAKE_MAC: [u8; 6] = [0x02, 0x00, 0x45, 0x53, 0x92, 0x81];
/// The grandmaster's `clockIdentity` (a made-up host).
const FAKE_GRANDMASTER: [u8; 8] = [0x6c, 0x1f, 0xf7, 0xff, 0xfe, 0x0a, 0x51, 0x3c];
/// The PPS capture timer tick, ps (`PLL_F80M` / 2).
const PPS_TICK_PS: u32 = 25_000;

/// A number in `-half..=half` from `n` and `salt` (splitmix64): the made-up noise, the same at
/// every run.
fn jitter(n: u64, salt: u64, half: u64) -> i64 {
    let mut z = (n ^ salt.rotate_left(32)).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z % (2 * half + 1)) as i64 - half as i64
}

/// The frequency correction `s` seconds after the start, ppb, without noise: 0 while the
/// port listens, then settling at [`PTP_FREQ_PPB`].
fn ptp_freq_ppb(s: f64) -> f64 {
    if s < PTP_LISTEN_S {
        0.0
    } else {
        PTP_FREQ_PPB * (1.0 - (-(s - PTP_LISTEN_S) / PTP_SETTLE_S).exp())
    }
}

/// The made-up PTP state `elapsed` after the board's start: [`PtpPort::Listening`] for 3 s,
/// then [`PtpPort::Uncalibrated`] for 2 s (one step of the clock, the offset near 50 µs), then
/// [`PtpPort::Slave`] with the offset decaying from 50 µs to noise of ±30 ns, the mean delay
/// near 2 µs and the frequency correction settling at -2400 ppb. Figures are taken at each
/// Sync (8 Hz). The PPS (1 Hz, GPIO22) is captured once a second; the spacing of two captures
/// follows the frequency correction (the capture timer runs from the crystal, the PPS from the
/// steered clock), ±1 tick.
/// `pps_reported`: the captures reported in the previous state, updated.
pub fn ptp_state(elapsed: Duration, pps_reported: &mut u32) -> PtpState {
    let s = elapsed.as_secs_f64();
    let syncs = (s * PTP_EVENT_HZ) as u64;
    let sync_s = syncs as f64 / PTP_EVENT_HZ;
    let listening = s < PTP_LISTEN_S;
    let slave = s >= PTP_LISTEN_S + PTP_UNCALIBRATED_S;
    let offset_ns = if listening {
        None
    } else if slave {
        let since = sync_s - PTP_LISTEN_S - PTP_UNCALIBRATED_S;
        let decay = PTP_OFFSET_START_NS * (-since.max(0.0) / PTP_SETTLE_S).exp();
        Some(decay.round() as i64 + jitter(syncs, 1, 30))
    } else {
        Some(PTP_OFFSET_START_NS as i64 + jitter(syncs, 1, 400))
    };
    let mean_delay_ns = (!listening).then(|| 2_000 + jitter(syncs, 2, 8));
    let freq_ppb = if listening {
        0
    } else {
        ptp_freq_ppb(sync_s).round() as i32 + jitter(syncs, 3, 2) as i32
    };
    let delay_reqs = if listening {
        0
    } else {
        ((s - PTP_LISTEN_S) * PTP_EVENT_HZ) as u32
    };
    let captures = s as u32;
    let spacing = |k: u32| {
        let nominal = 40_000_000.0 * 1e9 / (1e9 + ptp_freq_ppb(f64::from(k)));
        (nominal.round() as i64 + jitter(u64::from(k), 4, 1)) as u32
    };
    // Capture k (from 1) against capture k - 1, for every capture since the previous state.
    let (spacing_min_ticks, spacing_max_ticks) = (pps_reported.saturating_add(1).max(2)..=captures)
        .map(spacing)
        .fold(None, |m: Option<(u32, u32)>, t| {
            Some(m.map_or((t, t), |(lo, hi)| (lo.min(t), hi.max(t))))
        })
        .unwrap_or((0, 0));
    *pps_reported = captures;
    PtpState {
        port: if listening {
            PtpPort::Listening
        } else if slave {
            PtpPort::Slave
        } else {
            PtpPort::Uncalibrated
        },
        grandmaster: if listening {
            FAKE_CLOCK_IDENTITY
        } else {
            FAKE_GRANDMASTER
        },
        offset_ns,
        mean_delay_ns,
        freq_ppb,
        steps: u32::from(!listening),
        clock: PtpClock {
            source: PtpSource::PllF80m,
            rollover: PtpRollover::Digital,
            increment_ps: 13_000,
        },
        transport: PtpTransport::Udp6LinkLocal,
        stamps: PtpStamps {
            tx_event: delay_reqs,
            rx_event: syncs as u32,
            ..PtpStamps::default()
        },
        pps: Some(PpsState {
            gpio: 22,
            mode: PpsMode::Fixed { ctrl: 0 },
            tick_ps: PPS_TICK_PS,
            captures,
            spacing_min_ticks,
            spacing_max_ticks,
        }),
    }
}
