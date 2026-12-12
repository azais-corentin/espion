//! The board's boost test (`cam-p4` built with `boost-test`): its command port, its replies, and
//! the guard that watches the board's input current while the boost runs.
//!
//! Commands, one ASCII datagram each to UDP [`PORT`]: `duty <ticks>` (1..=[`PERIOD`]),
//! `start`, `off`, `ping`. The board turns the boost off when no command comes for 3 s, so
//! the host sends `ping` in between.

use std::time::{Duration, Instant};

use crate::meter::Sample;

/// The board's boost command port.
pub const PORT: u16 = 5010;
/// RMT ticks per PWM period on the board: duty = ticks / PERIOD.
pub const PERIOD: u16 = 800;

/// A reply: `ok …` or `err <reason> …`, then `state= duty= target= ledk= pin= ms=`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    /// The reason the command was refused, if it was.
    pub error: Option<String>,
    pub state: String,
    pub duty: u16,
    pub target: u16,
    /// `LED_K` through the sense divider, mV.
    pub ledk_mv: u32,
    /// The sense pin, mV.
    pub pin_mv: u32,
    /// Time in this state (off or on), ms.
    pub ms: u64,
}

/// Parses a reply; `None` if it is not one.
pub fn parse(s: &str) -> Option<Reply> {
    let i = s.find(" state=")?;
    let (head, fields) = (&s[..i], &s[i + 1..]);
    let error = match head {
        "ok" => None,
        h => Some(h.strip_prefix("err ")?.to_owned()),
    };
    let mut r = Reply {
        error,
        state: String::new(),
        duty: 0,
        target: 0,
        ledk_mv: 0,
        pin_mv: 0,
        ms: 0,
    };
    for kv in fields.split_ascii_whitespace() {
        let (k, v) = kv.split_once('=')?;
        match k {
            "state" => r.state = v.to_owned(),
            "duty" => r.duty = v.parse().ok()?,
            "target" => r.target = v.parse().ok()?,
            "ledk" => r.ledk_mv = v.parse().ok()?,
            "pin" => r.pin_mv = v.parse().ok()?,
            "ms" => r.ms = v.parse().ok()?,
            _ => {}
        }
    }
    Some(r)
}

/// Duty as a fraction (0 < f ≤ 1) to ticks, rounded, at least 1.
pub fn ticks(fraction: f64) -> Option<u16> {
    (fraction > 0.0 && fraction <= 1.0)
        .then(|| ((fraction * f64::from(PERIOD)).round() as u16).max(1))
}

/// What the boost is doing, as the guard sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Off: the bank may be charged, but nothing draws from the input.
    Off,
    /// The duty is ramping up: the bank charges at a few mA.
    Ramp,
    /// At its set point: only the boost's own losses and the dividers.
    Hold,
    /// `start`: steady high from shutdown, the bank charging at the switch current limit.
    Start,
}

/// Current allowances above the baseline, and the hard start's.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Above the baseline while off or holding a set point.
    pub hold_rise: f64,
    /// Above the baseline while ramping, and for [`Limits::settle`] after reaching a set point.
    pub ramp_rise: f64,
    /// Absolute ceiling during the first [`Limits::start_window`] of a `start`.
    pub start_peak: f64,
    pub start_window: Duration,
    pub settle: Duration,
}

/// Watches the input current. The first [`Guard::BASELINE`] of samples, with the boost off,
/// make the baseline; after that every sample is held against the phase's limit, and two in a
/// row above it abort.
pub struct Guard {
    limits: Limits,
    started: Instant,
    base_sum: f64,
    base_n: u32,
    base: Option<f64>,
    phase: Phase,
    since: Instant,
    over: u32,
    /// Highest sample since the last phase change.
    pub peak: f64,
}

impl Guard {
    /// The baseline window.
    pub const BASELINE: Duration = Duration::from_secs(2);
    /// Samples above the limit in a row that abort.
    const OVER_IN_A_ROW: u32 = 2;

    pub fn new(limits: Limits, now: Instant) -> Self {
        Self {
            limits,
            started: now,
            base_sum: 0.0,
            base_n: 0,
            base: None,
            phase: Phase::Off,
            since: now,
            over: 0,
            peak: 0.0,
        }
    }

    pub fn base(&self) -> Option<f64> {
        self.base
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Enters `phase` (no change if already in it).
    pub fn set_phase(&mut self, phase: Phase, now: Instant) {
        if phase != self.phase {
            self.phase = phase;
            self.since = now;
            self.over = 0;
            self.peak = 0.0;
        }
    }

    /// The limit for a sample at `at`; `None` while the baseline is being taken.
    pub fn limit(&self, at: Instant) -> Option<f64> {
        let base = self.base?;
        let l = self.limits;
        let age = at.saturating_duration_since(self.since);
        Some(match self.phase {
            Phase::Start if age < l.start_window => l.start_peak,
            Phase::Ramp => base + l.ramp_rise,
            Phase::Hold | Phase::Start if age < l.settle => base + l.ramp_rise,
            Phase::Off | Phase::Hold | Phase::Start => base + l.hold_rise,
        })
    }

    /// Takes a sample; `Some(reason)` to abort.
    pub fn sample(&mut self, s: Sample) -> Option<String> {
        self.peak = self.peak.max(s.amps);
        if self.base.is_none() {
            if s.at.saturating_duration_since(self.started) < Self::BASELINE {
                self.base_sum += s.amps;
                self.base_n += 1;
                return None;
            }
            if self.base_n == 0 {
                return Some("no meter samples during the baseline".into());
            }
            self.base = Some(self.base_sum / f64::from(self.base_n));
        }
        let limit = self.limit(s.at)?;
        if s.amps > limit {
            self.over += 1;
            if self.over >= Self::OVER_IN_A_ROW {
                return Some(format!(
                    "input {:.1} mA above the {:?} limit {:.1} mA (baseline {:.1} mA)",
                    s.amps * 1e3,
                    self.phase,
                    limit * 1e3,
                    self.base.unwrap_or(0.0) * 1e3
                ));
            }
        } else {
            self.over = 0;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        hold_rise: 0.040,
        ramp_rise: 0.150,
        start_peak: 1.6,
        start_window: Duration::from_secs(1),
        settle: Duration::from_millis(500),
    };

    fn at(t0: Instant, ms: u64, amps: f64) -> Sample {
        Sample {
            at: t0 + Duration::from_millis(ms),
            volts: 4.95,
            amps,
        }
    }

    /// A guard with a 73 mA baseline taken, at 2.1 s.
    fn guard() -> (Guard, Instant) {
        let t0 = Instant::now();
        let mut g = Guard::new(LIMITS, t0);
        for ms in (0..2000).step_by(10) {
            assert_eq!(g.sample(at(t0, ms, 0.073)), None);
        }
        assert_eq!(g.sample(at(t0, 2000, 0.073)), None);
        assert!((g.base().unwrap() - 0.073).abs() < 1e-9);
        (g, t0)
    }

    #[test]
    fn a_short_on_the_output_while_holding_aborts_within_two_samples() {
        let (mut g, t0) = guard();
        g.set_phase(Phase::Hold, t0 + Duration::from_millis(2100));
        assert_eq!(g.sample(at(t0, 2700, 0.080)), None);
        assert_eq!(g.sample(at(t0, 2710, 1.2)), None);
        assert!(g.sample(at(t0, 2720, 1.2)).is_some());
    }

    #[test]
    fn one_spike_alone_does_not_abort() {
        let (mut g, t0) = guard();
        g.set_phase(Phase::Hold, t0 + Duration::from_millis(2100));
        assert_eq!(g.sample(at(t0, 2700, 0.5)), None);
        assert_eq!(g.sample(at(t0, 2710, 0.08)), None);
        assert_eq!(g.sample(at(t0, 2720, 0.5)), None);
    }

    #[test]
    fn ramping_allows_the_charging_current_but_not_the_current_limit() {
        let (mut g, t0) = guard();
        g.set_phase(Phase::Ramp, t0 + Duration::from_millis(2100));
        for ms in (2200..2300).step_by(10) {
            assert_eq!(g.sample(at(t0, ms, 0.130)), None);
        }
        assert_eq!(g.sample(at(t0, 2300, 0.9)), None);
        assert!(g.sample(at(t0, 2310, 0.9)).is_some());
    }

    #[test]
    fn a_hard_start_may_peak_then_must_come_back_down() {
        let (mut g, t0) = guard();
        g.set_phase(Phase::Start, t0 + Duration::from_millis(3000));
        for ms in (3000..3150).step_by(10) {
            assert_eq!(g.sample(at(t0, ms, 1.4)), None);
        }
        assert!(g.sample(at(t0, 3160, 1.7)).is_none());
        assert!(g.sample(at(t0, 3170, 1.7)).is_some());
        let (mut g, t0) = guard();
        g.set_phase(Phase::Start, t0 + Duration::from_millis(3000));
        assert_eq!(g.sample(at(t0, 4100, 0.5)), None);
        assert!(g.sample(at(t0, 4110, 0.5)).is_some());
    }

    #[test]
    fn parses_replies() {
        let r = parse("ok state=ramp duty=150 target=200 ledk=0 pin=3 ms=420").unwrap();
        assert_eq!(
            (r.error, r.state.as_str(), r.duty, r.target, r.ms),
            (None, "ramp", 150, 200, 420)
        );
        let r = parse("err off for less than 3 ms state=off duty=0 target=0 ledk=12 pin=1 ms=2")
            .unwrap();
        assert_eq!(r.error.as_deref(), Some("off for less than 3 ms"));
        assert_eq!(parse("hello"), None);
    }

    #[test]
    fn duty_fractions_round_to_ticks() {
        assert_eq!(ticks(0.25), Some(200));
        assert_eq!(ticks(1.0), Some(800));
        assert_eq!(ticks(0.0001), Some(1));
        assert_eq!(ticks(0.0), None);
        assert_eq!(ticks(1.01), None);
    }
}
