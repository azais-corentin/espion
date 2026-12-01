//! Each board's PTP clock against true time, and its port as `State::ptp` reports it.
//!
//! True time is the timescale of the first grandmaster: network time until the first
//! failover. A board's clock error `e_b(t)` (ns, positive: the board is ahead) is:
//!
//! - **slave**: the grandmaster's error plus a slow wander of the servo's residual;
//! - **master**: the grandmaster's own error, which grows at the rate it kept when it took
//!   over (0 for the first one);
//! - **holdover** (its master gone, still believing itself locked until the announce
//!   timeout), **down** (its link down) and **listening** (back on the link, no master yet):
//!   free-running at the rate it last followed plus its own rate error (σ
//!   [`PtpConfig::holdover_ppb`]);
//! - **uncalibrated** (locking to a new master, not locked): converging exponentially from
//!   where it was to the grandmaster over [`PtpConfig::relock_s`].
//!
//! A **failover**: the grandmaster's link goes down; the others hold over; after
//! [`PtpConfig::announce_timeout_s`] the one with the lowest clock identity among them
//! becomes master (its timescale continues: network time is now its clock) and the rest
//! lock to it through an uncalibrated period. The old grandmaster comes back as a slave
//! after its outage (no preemption), listening, then uncalibrated.
//!
//! Each frame's trigger also has a white jitter (σ [`PtpConfig::jitter_ns`]).

use espion_proto::cam::{
    PpsMode, PpsState, PtpClock, PtpPort, PtpRollover, PtpSource, PtpStamps, PtpState, PtpTransport,
};
use serde::{Deserialize, Serialize};

use super::{
    config::PtpConfig,
    noise::{self, key, tag},
};

/// A board's PTP mode.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Slave,
    Master,
    /// Free-running from `e0` ns at `since` at `rate` ppb; `until`: the end of a link outage
    /// (down), else holding over (`until` none) or listening (`listening`).
    Free {
        since: f64,
        e0: f64,
        rate: f64,
        until: Option<f64>,
        listening: bool,
    },
    /// Locking to the grandmaster since `since`, from `e0` ns.
    Uncalibrated {
        since: f64,
        e0: f64,
    },
}

#[derive(Debug, Clone)]
struct Clock {
    mode: Mode,
    identity: [u8; 8],
    /// Its crystal's rate error, ppb.
    crystal_ppb: f64,
    /// The offset it reported last while it had a master (for a holdover's state), ns.
    last_offset: i64,
    wander: [(f64, f64, f64); 2],
}

/// What happened to the PTP domain, for the truth.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PtpEvent {
    /// The grandmaster (board index) dropped out at `at_s`.
    Failover { at_s: f64, board: usize },
    /// Board `board` became the grandmaster at `at_s`.
    Elected { at_s: f64, board: usize },
}

/// The PTP domain of the rig.
#[derive(Debug, Clone)]
pub struct PtpModel {
    cfg: PtpConfig,
    seed: u64,
    clocks: Vec<Clock>,
    /// The grandmaster, or the one that dropped out until the election.
    gm: usize,
    gm_since: f64,
    gm_e0: f64,
    gm_rate: f64,
    /// When the next election happens (a failover is in progress).
    election: Option<f64>,
    /// Failovers to come: (at, outage), in time order.
    failovers: Vec<(f64, f64)>,
    failovers_done: u64,
    /// What happened so far.
    pub events: Vec<PtpEvent>,
}

impl PtpModel {
    /// The domain of boards with these clock identities, all locked to the lowest at time 0.
    pub fn new(cfg: &PtpConfig, identities: &[[u8; 8]], seed: u64) -> Self {
        let gm = (0..identities.len())
            .min_by_key(|&i| identities[i])
            .unwrap_or(0);
        let clocks = identities
            .iter()
            .enumerate()
            .map(|(i, &identity)| {
                let w = |j: u64| noise::unit(key(seed, &[tag::PTP_WANDER, i as u64, j]));
                Clock {
                    mode: if i == gm { Mode::Master } else { Mode::Slave },
                    identity,
                    crystal_ppb: noise::uniform(
                        key(seed, &[tag::PTP_RATE, i as u64, u64::MAX]),
                        -20_000.0,
                        20_000.0,
                    ),
                    last_offset: 0,
                    wander: [
                        (
                            0.6,
                            std::f64::consts::TAU / (10.0 + 30.0 * w(0)),
                            6.3 * w(1),
                        ),
                        (0.4, std::f64::consts::TAU / (3.0 + 7.0 * w(2)), 6.3 * w(3)),
                    ],
                }
            })
            .collect();
        let mut failovers: Vec<(f64, f64)> =
            cfg.failovers.iter().map(|f| (f.at_s, f.outage_s)).collect();
        failovers.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self {
            cfg: cfg.clone(),
            seed,
            clocks,
            gm,
            gm_since: 0.0,
            gm_e0: 0.0,
            gm_rate: 0.0,
            election: None,
            failovers,
            failovers_done: 0,
            events: Vec::new(),
        }
    }

    /// A failover at `at_s` (the grandmaster's link down for `outage_s`), on demand.
    pub fn schedule_failover(&mut self, at_s: f64, outage_s: f64) {
        let i = self.failovers.partition_point(|f| f.0 <= at_s);
        self.failovers.insert(i, (at_s, outage_s));
    }

    /// Board `b`'s crystal rate error, ppb: its free-running clocks (SYSTIMER, the µs clock
    /// of its timestamps) run that much fast.
    pub fn crystal_ppb(&self, b: usize) -> f64 {
        self.clocks[b].crystal_ppb
    }

    /// The present grandmaster (or the one that dropped out, until the election).
    pub fn grandmaster(&self) -> usize {
        self.gm
    }

    fn gm_error(&self, t: f64) -> f64 {
        self.gm_e0 + self.gm_rate * (t - self.gm_since)
    }

    fn wander(&self, b: usize, t: f64) -> f64 {
        self.cfg.wander_ns
            * self.clocks[b]
                .wander
                .iter()
                .map(|(a, w, p)| a * (w * t + p).sin())
                .sum::<f64>()
    }

    /// Board `b`'s clock error at true time `t` (s), ns, without the trigger jitter.
    pub fn error(&self, b: usize, t: f64) -> f64 {
        match self.clocks[b].mode {
            Mode::Master => self.gm_error(t),
            Mode::Slave => self.gm_error(t) + self.wander(b, t),
            Mode::Free {
                since, e0, rate, ..
            } => e0 + rate * (t - since),
            Mode::Uncalibrated { since, e0 } => {
                let target = |t| self.gm_error(t) + self.wander(b, t);
                let tau = (self.cfg.relock_s / 6.0).max(1e-3);
                target(t) + (e0 - target(since)) * (-(t - since) / tau).exp()
            }
        }
    }

    /// Board `b`'s trigger error for frame `k` at true time `t`: [`error`](Self::error) plus
    /// the frame's jitter, ns.
    pub fn trigger_error(&self, b: usize, k: u64, t: f64) -> f64 {
        self.error(b, t)
            + self.cfg.jitter_ns * noise::gauss(key(self.seed, &[tag::PTP_JITTER, b as u64, k]))
    }

    /// Board `b`'s PTP clock and PPS servo are locked: slave, master or in a holdover it has
    /// not noticed yet.
    pub fn locked(&self, b: usize) -> bool {
        match self.clocks[b].mode {
            Mode::Slave | Mode::Master => true,
            Mode::Free {
                until, listening, ..
            } => until.is_none() && !listening,
            Mode::Uncalibrated { .. } => false,
        }
    }

    /// Board `b`'s link is up.
    pub fn link_up(&self, b: usize) -> bool {
        !matches!(self.clocks[b].mode, Mode::Free { until: Some(_), .. })
    }

    /// A link outage running at true time `t` (as of the last [`advance`](Self::advance)):
    /// the seconds until the last link down is up again.
    pub fn outage_left_s(&self, t: f64) -> Option<f64> {
        self.clocks
            .iter()
            .filter_map(|c| match c.mode {
                Mode::Free {
                    until: Some(until), ..
                } => Some(until - t),
                _ => None,
            })
            .reduce(f64::max)
            .map(|s| s.max(0.0))
    }

    /// Brings the domain to true time `t` (s): every failover, election and lock due by
    /// then, each at its own time.
    pub fn advance(&mut self, t: f64) {
        loop {
            // The earliest transition due.
            let mut next: Option<(f64, Transition)> = None;
            let mut consider = |at: f64, tr: Transition| {
                if at <= t && next.is_none_or(|(n, _)| at < n) {
                    next = Some((at, tr));
                }
            };
            if let Some(&(at, outage)) = self.failovers.first() {
                consider(at, Transition::Failover(outage));
            }
            if let Some(at) = self.election {
                consider(at, Transition::Election);
            }
            for (b, c) in self.clocks.iter().enumerate() {
                match c.mode {
                    Mode::Free {
                        until: Some(until), ..
                    } => consider(until, Transition::LinkUp(b)),
                    Mode::Free {
                        since,
                        listening: true,
                        ..
                    } if self.election.is_none() => {
                        consider(since + self.cfg.listen_s, Transition::Listened(b));
                    }
                    Mode::Uncalibrated { since, .. } => {
                        consider(since + self.cfg.relock_s, Transition::Locked(b));
                    }
                    _ => {}
                }
            }
            let Some((at, tr)) = next else { return };
            self.apply(at, tr);
        }
    }

    fn apply(&mut self, at: f64, tr: Transition) {
        match tr {
            Transition::Failover(outage) => {
                self.failovers.remove(0);
                let n = self.failovers_done;
                self.failovers_done += 1;
                if self.election.is_some() || self.clocks[self.gm].mode != Mode::Master {
                    // No grandmaster to lose.
                    return;
                }
                self.events.push(PtpEvent::Failover {
                    at_s: at,
                    board: self.gm,
                });
                for b in 0..self.clocks.len() {
                    let e0 = self.error(b, at);
                    let mode = self.clocks[b].mode;
                    self.clocks[b].mode = if b == self.gm {
                        Mode::Free {
                            since: at,
                            e0,
                            rate: self.gm_rate,
                            until: Some(at + outage),
                            listening: false,
                        }
                    } else if matches!(mode, Mode::Slave | Mode::Uncalibrated { .. }) {
                        let eps = noise::gauss(key(self.seed, &[tag::PTP_RATE, b as u64, n]));
                        Mode::Free {
                            since: at,
                            e0,
                            rate: self.gm_rate + eps * self.cfg.holdover_ppb,
                            until: None,
                            listening: false,
                        }
                    } else {
                        mode
                    };
                }
                self.election = Some(at + self.cfg.announce_timeout_s);
            }
            Transition::Election => {
                self.election = None;
                let holding = |c: &Clock| {
                    matches!(
                        c.mode,
                        Mode::Free {
                            until: None,
                            listening: false,
                            ..
                        }
                    )
                };
                let Some(n) = (0..self.clocks.len())
                    .filter(|&b| holding(&self.clocks[b]))
                    .min_by_key(|&b| self.clocks[b].identity)
                else {
                    return;
                };
                let Mode::Free { rate, .. } = self.clocks[n].mode else {
                    return;
                };
                let e_n = self.error(n, at);
                (self.gm, self.gm_since, self.gm_e0, self.gm_rate) = (n, at, e_n, rate);
                self.clocks[n].mode = Mode::Master;
                self.events.push(PtpEvent::Elected { at_s: at, board: n });
                for b in 0..self.clocks.len() {
                    let c = &self.clocks[b];
                    let listening = matches!(
                        c.mode,
                        Mode::Free {
                            listening: true,
                            ..
                        }
                    );
                    if b != n && (holding(c) || listening) {
                        let e0 = self.error(b, at);
                        self.clocks[b].mode = Mode::Uncalibrated { since: at, e0 };
                    }
                }
            }
            Transition::LinkUp(b) => {
                if let Mode::Free { rate, .. } = self.clocks[b].mode {
                    let e0 = self.error(b, at);
                    self.clocks[b].mode = Mode::Free {
                        since: at,
                        e0,
                        rate,
                        until: None,
                        listening: true,
                    };
                }
            }
            Transition::Listened(b) => {
                let e0 = self.error(b, at);
                self.clocks[b].mode = Mode::Uncalibrated { since: at, e0 };
            }
            Transition::Locked(b) => self.clocks[b].mode = Mode::Slave,
        }
    }

    /// Board `b`'s `State::ptp` at true time `t` (s), `uptime_s` after its boot.
    pub fn state(&mut self, b: usize, t: f64, uptime_s: f64) -> PtpState {
        let measure = |s: &Self, salt: u64| {
            noise::gauss(key(
                s.seed,
                &[tag::PTP_MEASURE, b as u64, (t * 8.0) as u64, salt],
            ))
        };
        let (own, crystal, mode, last) = {
            let c = &self.clocks[b];
            (c.identity, c.crystal_ppb, c.mode, c.last_offset)
        };
        let gm = self.clocks[self.gm].identity;
        let follow = -crystal + self.gm_rate;
        let offset =
            || (self.error(b, t) - self.gm_error(t) + 8.0 * measure(self, 0)).round() as i64;
        let (port, grandmaster, offset_ns, freq) = match mode {
            Mode::Master => (PtpPort::Master, own, None, 0.0),
            Mode::Slave => (PtpPort::Slave, gm, Some(offset()), follow),
            Mode::Uncalibrated { .. } => (PtpPort::Uncalibrated, gm, Some(offset()), follow),
            Mode::Free {
                until: None,
                listening: false,
                rate,
                ..
            } => (PtpPort::Slave, gm, Some(last), -crystal + rate),
            Mode::Free { rate, .. } => (PtpPort::Listening, own, None, -crystal + rate),
        };
        if let Some(o) = offset_ns {
            self.clocks[b].last_offset = o;
        }
        let syncs = (uptime_s * 8.0) as u32;
        let captures = (uptime_s * 16.0) as u32;
        // 62.5 ms of PPS on a 40 MHz capture timer that runs at the crystal's rate, against a
        // PTP clock steered by `freq`.
        let spacing = 2_500_000.0 * (1.0 + (crystal + freq) * 1e-9);
        let jitter = measure(self, 1).clamp(-1.0, 1.0).round();
        PtpState {
            port,
            grandmaster,
            offset_ns,
            mean_delay_ns: offset_ns
                .map(|_| 1_500 + 100 * b as i64 + (6.0 * measure(self, 2)) as i64),
            freq_ppb: (freq + 2.0 * measure(self, 3)).round() as i32,
            steps: 1,
            clock: PtpClock {
                source: PtpSource::PllF80m,
                rollover: PtpRollover::Binary,
                increment_ps: 13_039,
            },
            transport: PtpTransport::Udp6LinkLocal,
            stamps: PtpStamps {
                tx_event: syncs,
                rx_event: syncs,
                ..PtpStamps::default()
            },
            pps: Some(PpsState {
                gpio: 22,
                mode: PpsMode::Fixed { ctrl: 4 },
                tick_ps: 25_000,
                captures,
                spacing_min_ticks: (spacing + jitter.min(0.0)).round() as u32,
                spacing_max_ticks: (spacing + jitter.max(0.0)).round() as u32,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Transition {
    Failover(f64),
    Election,
    LinkUp(usize),
    Listened(usize),
    Locked(usize),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::config::FailoverConfig;

    fn ids(n: u8) -> Vec<[u8; 8]> {
        (0..n).map(|i| [2, 0, 0, 0xff, 0xfe, 0, 0, i]).collect()
    }

    #[test]
    fn a_failover_elects_the_next_board_and_relocks_the_rest() {
        let cfg = PtpConfig {
            failovers: vec![FailoverConfig {
                at_s: 10.0,
                outage_s: 5.0,
            }],
            ..PtpConfig::default()
        };
        let mut p = PtpModel::new(&cfg, &ids(4), 3);
        p.advance(9.99);
        assert!((0..4).all(|b| p.locked(b)));
        assert_eq!(p.grandmaster(), 0);
        p.advance(10.5);
        assert!(!p.link_up(0));
        // Holding over: still locked, drifting.
        assert!(p.locked(1) && p.locked(3));
        p.advance(13.1);
        assert_eq!(p.grandmaster(), 1);
        assert!(p.locked(1));
        assert!(!p.locked(2) && !p.locked(3));
        assert_eq!(p.state(2, 13.1, 100.0).port, PtpPort::Uncalibrated);
        p.advance(15.2);
        assert!(p.locked(2) && p.locked(3));
        assert!(p.link_up(0) && !p.locked(0));
        p.advance(17.0);
        assert_eq!(p.state(0, 17.0, 100.0).port, PtpPort::Uncalibrated);
        p.advance(18.1);
        assert!((0..4).all(|b| p.locked(b)));
        // All agree again with the new timescale, within the wander.
        let e1 = p.error(1, 30.0);
        for b in 0..4 {
            assert!((p.error(b, 30.0) - e1).abs() < 2.5 * cfg.wander_ns, "{b}");
        }
        assert_eq!(
            p.events,
            vec![
                PtpEvent::Failover {
                    at_s: 10.0,
                    board: 0
                },
                PtpEvent::Elected {
                    at_s: 13.0,
                    board: 1
                }
            ]
        );
    }

    #[test]
    fn clocks_are_continuous_through_the_transitions() {
        let cfg = PtpConfig {
            failovers: vec![FailoverConfig {
                at_s: 2.0,
                outage_s: 1.0,
            }],
            ..PtpConfig::default()
        };
        let mut p = PtpModel::new(&cfg, &ids(3), 9);
        let mut last = [0.0; 3];
        for i in 0..1200 {
            let t = f64::from(i) / 120.0;
            p.advance(t);
            for (b, l) in last.iter_mut().enumerate() {
                let e = p.error(b, t);
                if i > 0 {
                    // Within a frame: the wander, the drift and the relock move little.
                    assert!((e - *l).abs() < 20.0, "board {b} at {t}: {l} -> {e}");
                }
                *l = e;
            }
        }
    }
}
