//! The arithmetic that steers a slave's PTP clock, in place of statime's Kalman filter: no
//! hardware, tested on the host against a simulated clock:
//!
//! `rustc --edition 2024 -O --test src/sync/filter.rs -o /tmp/filter-test && /tmp/filter-test`
//!
//! statime's filter took 1.6 ms a call in software `f64`, and up to 3.7 ms beside the camera stream. It
//! runs in the executor that sends the blobs, which then waited: 1 to 3 % of one board's frames
//! reached the host too late for their set. The stamps are the EMAC's (13 ns steps), so a PI
//! controller is enough ([`Steering`]), and takes a few operations.
//!
//! **Wrong samples are dropped** ([`Gate`]): those far from both the last one used in their direction and
//! the median of the last ones, while those agree among themselves. So a clock being pulled in, which
//! moves them all, drops nothing, and a lasting change of the path passes once it is the median,
//! half a second later. Seen about once a minute on three boards: samples 10 to 35 µs early. No packet
//! can be; a Sync was so on both slaves at once, so it is the sender's TX stamp that is late now and
//! then (cause not known). With statime's filter, which takes every sample, one put the clock 1 to
//! 3 µs off for some seconds. A packet that waits in the switch behind another would be late.

/// Samples kept in each direction: 1 s.
const WINDOW: usize = 8;
/// Of those, how many must be within [`OFF_NS`] of the median to judge by it.
const AGREE: usize = 5;
/// A sample farther than this from those before it is wrong, ns. The others stay within ±500.
const OFF_NS: i64 = 1_500;

/// The last samples of one direction: the path's delay plus or minus the clock's offset.
#[derive(Clone, Copy, Debug, Default)]
pub struct Gate {
    last: [i64; WINDOW],
    /// Samples taken, [`WINDOW`] at most.
    len: usize,
    next: usize,
    /// The last one used.
    used: i64,
}

impl Gate {
    /// Takes a sample; whether it is to be used.
    pub fn pass(&mut self, ns: i64) -> bool {
        let wrong = self.len == WINDOW && {
            let mut s = self.last;
            s.sort_unstable();
            let median = s[WINDOW / 2];
            let agree = s
                .iter()
                .filter(|v| v.abs_diff(median) <= OFF_NS as u64)
                .count();
            agree >= AGREE
                && (ns.saturating_sub(median.max(self.used)) > OFF_NS
                    || median.min(self.used).saturating_sub(ns) > OFF_NS)
        };
        self.last[self.next] = ns;
        self.next = (self.next + 1) % WINDOW;
        self.len = (self.len + 1).min(WINDOW);
        if !wrong {
            self.used = ns;
        }
        !wrong
    }
}

/// Syncs a second, as the port asks for them.
const SYNC_HZ: f64 = 8.0;
/// An offset beyond this is stepped away, ns...
const STEP_NS: i64 = 20_000;
/// ...once this many Syncs in a row show it.
const STEP_AFTER: u32 = 3;
/// The loop's natural frequency, rad/s, critically damped: fast for the first [`FAST_SYNCS`] after
/// a start or a step, then slow, to follow the crystals and not the stamps' noise.
const FAST: f64 = 2.0;
const SLOW: f64 = 0.25;
/// 5 s.
const FAST_SYNCS: u32 = 40;
/// Most the rate is set off nominal, ppm: two crystals and more.
const MAX_PPM: f64 = 200.0;
/// Delay samples averaged.
const DELAYS: u32 = 16;

/// What to do with the clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    None,
    /// Set the rate this far off nominal, ppm.
    Rate(f64),
    /// Move the clock by this, ns.
    Step(i64),
}

/// A PI controller on the offset from the master: its integral is the rate between the two
/// crystals, which is kept when the master goes.
#[derive(Clone, Copy, Debug)]
pub struct Steering {
    sync: Gate,
    delay: Gate,
    /// The last Sync used: offset plus delay, ns.
    last_sync: Option<i64>,
    /// The path's mean delay, ns, over the first [`DELAYS`] samples and then as many.
    mean_delay: f64,
    delays: u32,
    /// The rate learnt, ppm off nominal.
    rate: f64,
    /// The offset over the last second, ns.
    offset: f64,
    /// Syncs since the start or the last step.
    syncs: u32,
    far: u32,
}

impl Steering {
    /// For a clock that runs `ppm` off nominal now.
    pub fn new(ppm: f64) -> Self {
        Self {
            sync: Gate::default(),
            delay: Gate::default(),
            last_sync: None,
            mean_delay: 0.0,
            delays: 0,
            rate: ppm,
            offset: 0.0,
            syncs: 0,
            far: 0,
        }
    }

    /// A Sync: `ns` is the offset plus the path's delay. `None`: wrong, dropped.
    pub fn sync(&mut self, ns: i64) -> Option<Act> {
        if !self.sync.pass(ns) {
            return None;
        }
        self.last_sync = Some(ns);
        if self.delays == 0 {
            return Some(Act::None);
        }
        let offset = ns - self.mean_delay as i64;
        if offset.abs() > STEP_NS {
            self.far += 1;
            if self.far < STEP_AFTER {
                return Some(Act::None);
            }
            *self = Self::new(self.rate);
            return Some(Act::Step(-offset));
        }
        self.far = 0;
        let n = self.syncs.min(SYNC_HZ as u32 - 1) + 1;
        self.offset += (offset as f64 - self.offset) / f64::from(n);
        let w = if self.syncs < FAST_SYNCS { FAST } else { SLOW };
        self.syncs = self.syncs.saturating_add(1);
        // 1 ppm is 1 µs a second.
        let us = offset as f64 * 1e-3;
        self.rate = (self.rate - w * w / SYNC_HZ * us).clamp(-MAX_PPM, MAX_PPM);
        Some(Act::Rate(self.rate - 2.0 * w * us))
    }

    /// A Delay_Resp: `ns` is the path's delay minus the offset. `false`: wrong, dropped.
    pub fn delay(&mut self, ns: i64) -> bool {
        if !self.delay.pass(ns) {
            return false;
        }
        if let Some(s) = self.last_sync {
            self.delays = (self.delays + 1).min(DELAYS);
            let d = s.saturating_add(ns) as f64 / 2.0;
            self.mean_delay += (d - self.mean_delay) / f64::from(self.delays);
        }
        true
    }

    /// The rate to run at without a master, ppm off nominal.
    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// The offset from the master over the last second, ns, once the path's delay is known.
    pub fn offset_ns(&self) -> i64 {
        self.offset as i64
    }

    pub fn mean_delay_ns(&self) -> i64 {
        self.mean_delay as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slave's clock against its master's, 47.7 µs of path between them.
    struct Sim {
        steering: Steering,
        /// The clock's offset, ns, its crystal's error and its set rate, ppm.
        offset: f64,
        crystal: f64,
        set: f64,
        random: u64,
        steps: u32,
        dropped: u32,
    }

    impl Sim {
        fn new(offset: f64, crystal: f64) -> Self {
            Self {
                steering: Steering::new(0.0),
                offset,
                crystal,
                set: 0.0,
                random: 1,
                steps: 0,
                dropped: 0,
            }
        }

        /// Uniform within ±500 ns, as measured.
        fn noise(&mut self) -> f64 {
            self.random = self
                .random
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.random >> 40) as f64 / (1u64 << 24) as f64 * 1000.0 - 500.0
        }

        /// One Sync and one Delay_Req, 1/16 s apart, held up by so much.
        fn round(&mut self, sync_late: f64, delay_late: f64) {
            self.offset += (self.crystal + self.set) * 1000.0 / 16.0;
            let raw = self.offset + 47_700.0 + sync_late + self.noise();
            match self.steering.sync(raw as i64) {
                None => self.dropped += 1,
                Some(Act::None) => {}
                Some(Act::Rate(ppm)) => self.set = ppm,
                Some(Act::Step(ns)) => {
                    // A step lands some increments short.
                    self.offset += ns as f64 + 130.0;
                    self.steps += 1;
                }
            }
            self.offset += (self.crystal + self.set) * 1000.0 / 16.0;
            let raw = 47_700.0 - self.offset + delay_late + self.noise();
            self.dropped += u32::from(!self.steering.delay(raw as i64));
        }

        /// The largest offset over `secs`.
        fn worst(&mut self, secs: u32) -> f64 {
            (0..secs * 8).fold(0.0, |w: f64, _| {
                self.round(0.0, 0.0);
                w.max(self.offset.abs())
            })
        }
    }

    /// Any start: one step at most, within 1 µs after 5 s and within 0.25 µs from 20 s on, with
    /// no good sample dropped once it is there.
    #[test]
    fn it_locks_from_anywhere() {
        for offset in [-9e12, -300_000.0, -15_000.0, 0.0, 15_000.0, 41_000.0, 9e12] {
            for crystal in [-60.0, -4.0, 0.0, 4.0, 60.0] {
                let mut s = Sim::new(offset, crystal);
                s.worst(5);
                assert!(s.steps <= 1, "{offset} {crystal}: {} steps", s.steps);
                let dropped = s.dropped;
                let w = s.worst(15);
                assert!(w < 1_000.0, "{offset} {crystal}: {w} after 5 s");
                let w = s.worst(60);
                assert!(w < 250.0, "{offset} {crystal}: {w} in the end");
                assert_eq!(s.dropped, dropped, "{offset} {crystal}");
                assert!((s.steering.mean_delay_ns() - 47_700).abs() < 300);
            }
        }
    }

    #[test]
    fn wrong_samples_do_not_move_the_clock() {
        let mut s = Sim::new(5_000.0, 4.0);
        s.worst(30);
        for i in 0..400 {
            let (a, b) = match i % 20 {
                3 => (7_000.0, 0.0),
                11 => (0.0, 12_000.0),
                _ => (0.0, 0.0),
            };
            s.round(a, b);
            assert!(s.offset.abs() < 250.0, "{i}: {}", s.offset);
        }
        assert_eq!(s.dropped, 40);
    }

    /// No master for 12 s: the learnt rate alone keeps the time.
    #[test]
    fn the_learnt_rate_holds() {
        let mut s = Sim::new(0.0, 25.0);
        s.worst(60);
        let drift = (s.crystal + s.steering.rate()).abs() * 12.0;
        assert!(drift < 0.6, "{drift} us in 12 s");
    }

    /// The crystal warms up: 1 ppm in 100 s.
    #[test]
    fn it_follows_a_warming_crystal() {
        let mut s = Sim::new(0.0, 4.0);
        s.worst(60);
        for _ in 0..800 {
            s.crystal += 1.0 / 800.0;
            s.round(0.0, 0.0);
            assert!(s.offset.abs() < 400.0, "{}", s.offset);
        }
    }

    fn quiet() -> Gate {
        let mut g = Gate::default();
        for i in 0..20 {
            assert!(g.pass(47_700 + (i % 5) * 60));
        }
        g
    }

    #[test]
    fn a_late_sample_is_dropped_and_the_next_ones_pass() {
        let mut g = quiet();
        assert!(!g.pass(54_400));
        assert!(g.pass(47_800));
        // Three in a row, as behind a burst.
        for _ in 0..3 {
            assert!(!g.pass(60_000));
        }
        assert!(g.pass(47_750));
    }

    /// Seen on the boards, 11 µs.
    #[test]
    fn an_early_sample_is_dropped() {
        let mut g = quiet();
        assert!(!g.pass(36_500));
        assert!(g.pass(47_800));
    }

    /// Another switch: the longer path is taken within a second.
    #[test]
    fn a_longer_path_is_taken() {
        let mut g = quiet();
        let dropped = (0..20).filter(|_| !g.pass(80_000)).count();
        assert!((1..=5).contains(&dropped), "{dropped}");
        assert!(g.pass(80_100));
    }

    /// The clock pulled in from 40 µs off, either way: nothing is held back.
    #[test]
    fn a_clock_being_pulled_in_passes() {
        for sign in [1.0, -1.0] {
            let mut g = Gate::default();
            let mut off = sign * 40_000.0;
            while f64::abs(off) > 4_000.0 {
                assert!(g.pass(47_700 + off as i64), "{off}");
                off *= 0.94;
            }
        }
    }
}
