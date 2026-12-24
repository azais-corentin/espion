//! A simulated board for the tests: the timer whose alarm raises `XVS`, the sensor's `STROBE`, the
//! timer that latches it, and a core on which something else runs at any moment.

use crate::budget::READOUT_MIN_NS;
use crate::frames::{Edge, FrameHw};

/// A millisecond in ticks.
pub const MS: u64 = 40_000;
/// The sensor's latency, 792.3 µs.
pub const LATENCY: u64 = 31_692;
/// From the start of the exposure to `STROBE`'s second pulse: the shortest readout.
const SECOND: u64 = READOUT_MIN_NS as u64 / 25;

pub struct Board {
    pub t: u64,
    /// Length of `STROBE`'s pulses.
    pub pulse: u64,
    seed: u64,
    alarm: Option<u64>,
    /// The triggers, and whether the sensor took them.
    fired: Vec<(u64, bool)>,
    /// The pulse of each trigger taken.
    pulses: Vec<(u64, u64)>,
    /// `STROBE`'s levels to come.
    levels: Vec<(u64, bool)>,
    high: bool,
    taken: Edge,
    latch: u64,
    /// `XVS` is high.
    raised: bool,
}

impl Board {
    pub fn new(seed: u64) -> Self {
        Self {
            t: 1000,
            pulse: 0,
            // Any number but 0 will do.
            seed: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            alarm: None,
            fired: vec![],
            pulses: vec![],
            levels: vec![],
            high: false,
            taken: Edge::Start,
            latch: 0,
            raised: false,
        }
    }

    /// The triggers so far: when, and whether the sensor took each.
    pub fn fired(&self) -> &[(u64, bool)] {
        &self.fired
    }

    /// The length of the pulse of the trigger at `at`, if the sensor took it.
    pub fn pulse_of(&self, at: u64) -> Option<u64> {
        let i = self.pulses.binary_search_by_key(&at, |p| p.0).ok()?;
        Some(self.pulses[i].1)
    }

    /// Writes the sensor's registers: 1 ms, then the next trigger's pulse lasts `pulse`.
    pub fn write(&mut self, pulse: u64) {
        self.pass(MS);
        self.pulse = pulse;
    }

    fn random(&mut self) -> u64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed
    }

    /// `ticks` pass.
    pub fn pass(&mut self, ticks: u64) {
        let end = self.t + ticks;
        loop {
            let level = self.levels.iter().map(|l| l.0).min().unwrap_or(u64::MAX);
            let alarm = self.alarm.unwrap_or(u64::MAX);
            if level.min(alarm) > end {
                break;
            }
            if alarm <= level {
                assert!(!self.raised, "XVS was never lowered: no edge");
                self.raised = true;
                self.alarm = None;
                // The sensor misses one in fifty.
                let taken = !self.random().is_multiple_of(50);
                self.fired.push((alarm, taken));
                if taken {
                    self.pulses.push((alarm, self.pulse));
                    for start in [alarm + LATENCY, alarm + LATENCY + SECOND] {
                        self.levels.push((start, true));
                        self.levels.push((start + self.pulse, false));
                    }
                }
            } else {
                let i = self.levels.iter().position(|l| l.0 == level).unwrap();
                self.high = self.levels.swap_remove(i).1;
                if self.high == (self.taken == Edge::Start) {
                    self.latch = level - self.fired.last().unwrap().0;
                }
            }
        }
        self.t = end;
    }

    /// One access takes a microsecond; one time in 200 something else runs meanwhile, for up to
    /// 3 ms.
    fn access(&mut self) {
        let r = self.random();
        let other = if r.is_multiple_of(200) {
            r / 200 % (3 * MS)
        } else {
            0
        };
        self.pass(40 + other);
    }
}

impl FrameHw for Board {
    fn now(&mut self) -> u64 {
        self.access();
        self.t
    }

    fn latch(&mut self) -> u64 {
        self.access();
        self.latch
    }

    fn strobe_high(&mut self) -> bool {
        self.access();
        self.high
    }

    fn alarm_pending(&mut self) -> bool {
        self.access();
        self.alarm.is_some()
    }

    fn lower(&mut self) {
        self.access();
        self.raised = false;
    }

    fn arm(&mut self, at: u64, margin: u64) -> bool {
        self.access();
        // Nothing comes between the time and the alarm.
        let ahead = self.t + margin < at;
        if ahead {
            self.alarm = Some(at);
        }
        ahead
    }

    fn take(&mut self, edge: Edge, before: u64) -> bool {
        self.access();
        // Nothing comes between these two either.
        let in_time = self.t < before;
        if in_time {
            self.taken = edge;
        }
        in_time
    }
}
