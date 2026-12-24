//! The arithmetic between network time and the capture timer, and the frame schedule: no
//! hardware, tested on the host:
//!
//! `rustc --edition 2024 -O --test src/sync/servo.rs -o /tmp/servo-test && /tmp/servo-test`
//!
//! Both clocks run from the board's crystal, so their ratio is known exactly: it is the rate the
//! PTP port set last. One PPS edge, captured in ticks, then ties one time to the other; the next
//! edge, 1/16 s later, replaces it and says how well it was foretold.

/// Ticks of the capture timer per second (25 ns each).
pub const TICKS_PER_SEC: u64 = 40_000_000;
/// One tick, ns.
pub const TICK_NS: i64 = 25;
/// Edges per second, one on each multiple of [`EDGE_NS`] of network time.
pub const EDGE_HZ: u64 = 16;
/// Network time between two edges.
pub const EDGE_NS: u64 = 1_000_000_000 / EDGE_HZ;
/// An edge this far (ns) from where the one before foretold it starts the count again. The rate
/// changes a few ppm at most between two edges: under 1 µs over 1/16 s.
const EDGE_ERROR_NS: i64 = 2_000;
/// Good edges in a row that make a lock: half a second.
const LOCK_EDGES: u32 = 8;
/// An edge whose network time, worked out from the two clocks read a moment after it, is
/// farther than this from a multiple of [`EDGE_NS`] is not one.
const ROUND_NS: u64 = 5_000_000;
/// Frames per second.
const FRAME_HZ: u64 = 120;
/// The frame period in ticks, less 10 µs: no two frame starts are closer, even when the network
/// time jumps.
const MIN_SPACING: u64 = TICKS_PER_SEC / FRAME_HZ - 400;

/// Network time of frame `k`, ns: `⌊k · 10⁹ / 120⌋` (docs/timing.md, section 3; epoch 0).
pub const fn frame_ns(k: u64) -> u64 {
    (k as u128 * 1_000_000_000 / FRAME_HZ as u128) as u64
}

/// The first frame at or after network time `ns`.
pub const fn frame_at(ns: u64) -> u64 {
    (ns as u128 * FRAME_HZ as u128).div_ceil(1_000_000_000) as u64
}

/// The last PPS edge, on both clocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edge {
    tick: u64,
    net_ns: u64,
    /// The PTP clock's step count then.
    steps: u32,
}

/// The relation between network time and ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Servo {
    edge: Option<Edge>,
    /// Edges in a row where they were foretold.
    good: u32,
    /// How far the last edge was from there, ns.
    error_ns: i64,
}

impl Servo {
    pub const fn new() -> Self {
        Self {
            edge: None,
            good: 0,
            error_ns: 0,
        }
    }

    /// An edge captured at `tick`. The PTP clock read `net_now_ns` when the timer was at
    /// `now_tick` (to within a few µs), runs `ppt` parts per trillion fast, and was stepped
    /// `steps` times so far.
    pub fn edge(&mut self, tick: u64, now_tick: u64, net_now_ns: u64, ppt: i64, steps: u32) {
        let since_ns = now_tick.saturating_sub(tick) * TICK_NS as u64;
        let at = net_now_ns.saturating_sub(since_ns);
        let net_ns = (at + EDGE_NS / 2) / EDGE_NS * EDGE_NS;
        if net_ns.abs_diff(at) > ROUND_NS {
            // The clock was stepped between the edge and the reading.
            *self = Self::new();
            return;
        }
        let foretold = self.edge.filter(|e| e.steps == steps);
        self.error_ns = foretold
            .and_then(|_| self.tick_of(net_ns, ppt))
            .map_or(i64::MAX, |t| (tick as i64 - t as i64) * TICK_NS);
        self.good = if self.error_ns.unsigned_abs() <= EDGE_ERROR_NS as u64 {
            self.good.saturating_add(1)
        } else {
            0
        };
        self.edge = Some(Edge {
            tick,
            net_ns,
            steps,
        });
    }

    /// The tick at network time `ns`, the PTP clock running `ppt` fast. `None` before the first
    /// edge.
    pub fn tick_of(&self, ns: u64, ppt: i64) -> Option<u64> {
        let e = self.edge?;
        let d = i128::from(ns) - i128::from(e.net_ns);
        // A clock that runs fast gets there in fewer ticks. `ppt²` is beyond a tick here.
        let d = d - d * i128::from(ppt) / 1_000_000_000_000;
        u64::try_from(i128::from(e.tick) + round_div(d, i128::from(TICK_NS))).ok()
    }

    /// Network time at `tick`, ns, as [`tick_of`](Self::tick_of).
    pub fn net_of(&self, tick: u64, ppt: i64) -> Option<u64> {
        let e = self.edge?;
        let d = (i128::from(tick) - i128::from(e.tick)) * i128::from(TICK_NS);
        let d = d + d * i128::from(ppt) / 1_000_000_000_000;
        u64::try_from(i128::from(e.net_ns) + d).ok()
    }

    /// The edges came where they were foretold for half a second, and none is missing: the last
    /// one is at most two periods before `now_tick`. `steps`: the PTP clock's step count now.
    pub fn locked(&self, now_tick: u64, steps: u32) -> bool {
        self.good >= LOCK_EDGES
            && self.edge.is_some_and(|e| {
                e.steps == steps && now_tick.saturating_sub(e.tick) < 2 * TICKS_PER_SEC / EDGE_HZ
            })
    }

    /// How far the last edge was from where it was foretold, ns.
    pub const fn error_ns(&self) -> i64 {
        self.error_ns
    }

    /// The next frame to start and its tick: the first one at least `margin` ticks after
    /// `now_tick`, and a frame period after the last start `last`.
    pub fn next_frame(
        &self,
        now_tick: u64,
        margin: u64,
        last: Option<u64>,
        ppt: i64,
    ) -> Option<(u64, u64)> {
        let from = (now_tick + margin).max(last.map_or(0, |l| l + MIN_SPACING));
        let mut k = frame_at(self.net_of(from, ppt)?);
        let mut tick = self.tick_of(frame_ns(k), ppt)?;
        if tick < from {
            // Rounding.
            k += 1;
            tick = self.tick_of(frame_ns(k), ppt)?;
        }
        Some((k, tick))
    }
}

/// `a / b` rounded to nearest, `b` positive.
const fn round_div(a: i128, b: i128) -> i128 {
    (a + b / 2).div_euclid(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PTP clock against the timer: its time at tick 0 and its rate.
    struct Clock {
        at0: f64,
        ppt: i64,
    }

    impl Clock {
        fn net(&self, tick: u64) -> u64 {
            (self.at0 + tick as f64 * 25.0 * (1.0 + self.ppt as f64 * 1e-12)) as u64
        }
        fn tick(&self, net: u64) -> u64 {
            ((net as f64 - self.at0) / (25.0 * (1.0 + self.ppt as f64 * 1e-12))).round() as u64
        }
    }

    /// Feeds `n` edges from the first after `tick`, each read `late` ticks after it.
    fn feed(s: &mut Servo, c: &Clock, tick: u64, n: u64, late: u64, steps: u32) -> u64 {
        let first = c.net(tick) / EDGE_NS + 1;
        let mut t = 0;
        for i in first..first + n {
            t = c.tick(i * EDGE_NS);
            s.edge(t, t + late, c.net(t + late), c.ppt, steps);
        }
        t
    }

    #[test]
    fn it_locks_and_foretells_to_a_tick() {
        for ppt in [0, 30_000_000, -80_000_000] {
            let c = Clock {
                at0: 5_000_000_123.0,
                ppt,
            };
            let mut s = Servo::new();
            // Read up to 40 ms late: still the right edge.
            let t = feed(&mut s, &c, 1000, 8, 1_600_000, 0);
            assert!(!s.locked(t, 0), "the first edge foretells nothing");
            let t = feed(&mut s, &c, t + 1, 1, 0, 0);
            assert!(s.locked(t, 0));
            assert!(s.error_ns().abs() <= 25, "{}", s.error_ns());
            for ahead in [0, 1_000_000, 62_500_000] {
                let ns = c.net(t) + ahead;
                let d = s.tick_of(ns, ppt).unwrap().abs_diff(c.tick(ns));
                assert!(d <= 1, "{d} ticks at {ahead} ns, {ppt} ppt");
                assert!(s.net_of(c.tick(ns), ppt).unwrap().abs_diff(ns) <= 50);
            }
        }
    }

    #[test]
    fn a_step_or_missing_edges_end_the_lock() {
        let c = Clock { at0: 0.0, ppt: 0 };
        let mut s = Servo::new();
        let t = feed(&mut s, &c, 0, 12, 100, 0);
        assert!(s.locked(t, 0));
        // Stepped since: not locked, at once.
        assert!(!s.locked(t, 1));
        // No edge for two periods.
        assert!(!s.locked(t + 5_000_000, 0));
        // The edges after the step are elsewhere; the lock takes half a second again.
        let c = Clock {
            at0: 777_000_000_000.0 + 12_345_678.0,
            ppt: 0,
        };
        let t = feed(&mut s, &c, t + 1, 8, 100, 1);
        assert!(!s.locked(t, 1));
        let t = feed(&mut s, &c, t + 1, 1, 100, 1);
        assert!(s.locked(t, 1));
        // Stepped by 10 ms between an edge and its reading: dropped.
        s.edge(
            t + 2_500_000,
            t + 2_500_100,
            c.net(t + 2_500_100) + 10_000_000,
            0,
            2,
        );
        assert_eq!(s, Servo::new());
        assert_eq!(s.next_frame(t, 0, None, 0), None);
    }

    #[test]
    fn frames_follow_each_other_without_drift() {
        assert_eq!(
            (frame_ns(0), frame_ns(1), frame_ns(3)),
            (0, 8_333_333, 25_000_000)
        );
        for k in [0, 1, 2, 3, 119, 120, 1_000_000_007] {
            assert_eq!(frame_at(frame_ns(k)), k);
            assert_eq!(frame_at(frame_ns(k) + 1), k + 1);
        }
        let c = Clock {
            at0: 1_234_567_890_123.0,
            ppt: 12_000_000,
        };
        let mut s = Servo::new();
        let mut t = feed(&mut s, &c, 0, 9, 100, 0);
        let (mut last, mut expect) = (None, None);
        for _ in 0..1000 {
            let (k, at) = s.next_frame(t, 4_000, last, c.ppt).unwrap();
            assert!(expect.is_none_or(|e| e == k), "frame {k}, not {expect:?}");
            assert!(at >= t + 4_000);
            assert!(at.abs_diff(c.tick(frame_ns(k))) <= 3, "frame {k}");
            // The next one is asked for up to 5 ms after this one's start.
            (last, expect) = (Some(at), Some(k + 1));
            t = at + 200_000;
        }
    }

    #[test]
    fn a_step_back_does_not_start_two_frames_at_once() {
        let c = Clock { at0: 1e9, ppt: 0 };
        let mut s = Servo::new();
        let t = feed(&mut s, &c, 0, 9, 100, 0);
        let (k, at) = s.next_frame(t, 4_000, None, 0).unwrap();
        let back = Clock {
            at0: 0.7e9 + 3e6,
            ppt: 0,
        };
        s.edge(at + 100, at + 200, back.net(at + 200), 0, 1);
        let mut s = Servo::new();
        feed(&mut s, &back, at, 1, 100, 1);
        let (k2, at2) = s.next_frame(at + 10, 4_000, Some(at), 0).unwrap();
        assert!(k2 < k);
        assert!(at2 >= at + MIN_SPACING, "{at2} after {at}");
    }
}
