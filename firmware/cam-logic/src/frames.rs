//! The frames triggered: which one is next, which reading of `STROBE` belongs to which, and which
//! of them a picture is.
//!
//! [`Frames::look`] runs every millisecond, or later when something else keeps the core. It never
//! takes a reading for another frame's: one that comes too late to tell is no reading.

use crate::budget::{
    ARM_AHEAD_NS, FRAME_END_MAX_NS, FRAME_END_MIN_NS, LEFT_OUT_NS, READ_FROM_NS, READ_TO_NS,
};
use crate::servo::{Servo, TICK_NS, frame_ns};

/// `ns` in ticks of the capture timer.
const fn ticks(ns: u32) -> u64 {
    ns as u64 / TICK_NS as u64
}

/// `ticks` of the capture timer, ns.
fn nanos(ticks: u64) -> u32 {
    u32::try_from(ticks * TICK_NS as u64).unwrap_or(u32::MAX)
}

/// The edge of `STROBE`'s pulse that is timed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// It rises.
    Start,
    /// It falls.
    End,
}

/// The board as [`Frames`] sees it: the timer whose alarm raises `XVS`, and the one `XVS` restarts
/// and `STROBE` latches. Time passes between two calls, a few milliseconds at worst.
pub trait FrameHw {
    /// The time, in ticks.
    fn now(&mut self) -> u64;
    /// Ticks from an `XVS` to the last edge of `STROBE` taken. An `XVS` does not clear it.
    fn latch(&mut self) -> u64;
    /// `STROBE` is high.
    fn strobe_high(&mut self) -> bool;
    /// The alarm set has not fired yet.
    fn alarm_pending(&mut self) -> bool;
    /// Ends the edge the alarm made: `XVS` low.
    fn lower(&mut self);
    /// Sets the alarm for `at`, unless that is less than `margin` away. Returns whether it did.
    fn arm(&mut self, at: u64, margin: u64) -> bool;
    /// Has `edge` of `STROBE` taken from now on, unless tick `before` has passed. Returns whether
    /// it did.
    fn take(&mut self, edge: Edge, before: u64) -> bool;
}

/// The LEDs' part of a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Light {
    /// Not lit on this board.
    #[default]
    Unlit,
    /// Lit for as long as `STROBE` is high.
    Lit,
    /// Dark on every board, for the ambient light.
    Dark,
}

/// The LEDs, as [`Frames`] drives them.
pub trait Lamp {
    /// Decides, and prepares, the light of frame `k`, whose pulse is to last `pulse_ns`.
    fn light(&mut self, k: u64, pulse_ns: u32) -> Light;
    /// The next pulse starts at tick `start` and lasts `pulse_ns`.
    fn expect(&mut self, start: u64, pulse_ns: u32);
    /// A lit frame's pulse is over: it started at tick `start` and lasted `width_ns`, or longer if
    /// it still goes on. `None`: not seen in time.
    fn over(&mut self, start: u64, width_ns: Option<u32>);
}

/// One frame triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Its number on the rig's timeline.
    pub k: u64,
    /// The tick of its `XVS`.
    pub at: u64,
    /// The network time was locked when it was set and when it fired.
    pub locked: bool,
    /// What the LEDs do in it.
    pub light: Light,
    /// Length of its pulse as set, ns.
    pub pulse_ns: u32,
    /// The edge of `STROBE` it needs is the one taken.
    prepared: bool,
}

/// What a look goes by.
pub struct Now<'a> {
    /// Network time in ticks.
    pub servo: &'a Servo,
    /// How fast the PTP clock runs, parts per trillion.
    pub ppt: i64,
    /// The network time is the rig's.
    pub locked: bool,
    /// Length of the pulses set in the sensor, ns.
    pub pulse_ns: u32,
}

/// What a look found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// This frame has been triggered.
    pub started: Option<Frame>,
    /// The sensor's latency, from `XVS` to `STROBE`, ns.
    pub latency_ns: Option<u32>,
    /// At least one frame was left out before the one now set.
    pub left_out: bool,
}

/// The frame whose alarm is set, and the one before.
#[derive(Default)]
pub struct Frames {
    armed: Option<Frame>,
    last: Option<Frame>,
    /// `STROBE`'s edge has been looked at for the last frame.
    read: bool,
    /// The edge of `STROBE` taken; `None`: not chosen yet.
    edge: Option<Edge>,
    latency_ns: Option<u32>,
}

impl Frames {
    /// Before the first trigger.
    pub const fn new() -> Self {
        Self {
            armed: None,
            last: None,
            read: true,
            edge: None,
            latency_ns: None,
        }
    }

    /// The triggers start, or stop (with the alarm off).
    pub const fn restart(&mut self) {
        self.armed = None;
        self.last = None;
        self.read = true;
    }

    /// The tick of the last trigger.
    pub fn last(&self) -> Option<u64> {
        self.last.map(|l| l.at)
    }

    /// One look at the timers: reads the last frame's pulse once it is over, and sets the next
    /// alarm once this one has fired.
    pub fn look(&mut self, hw: &mut impl FrameHw, lamp: &mut impl Lamp, now: &Now<'_>) -> Seen {
        let mut seen = Seen::default();
        if let Some(armed) = self.armed {
            if hw.alarm_pending() {
                seen.latency_ns = self.pulse_over(hw, lamp, armed, now.pulse_ns);
                return seen;
            }
            hw.lower();
            let frame = Frame {
                // The clock may have been stepped since it was set.
                locked: armed.locked && now.locked,
                ..armed
            };
            (self.armed, self.last, self.read) = (None, Some(frame), false);
            seen.started = Some(frame);
        }
        let Some((k, at)) =
            now.servo
                .next_frame(hw.now(), ticks(ARM_AHEAD_NS), self.last(), now.ppt)
        else {
            return seen;
        };
        let light = lamp.light(k, now.pulse_ns);
        // Not for a time that has passed since: the alarm would fire at once, late.
        if !hw.arm(at, ticks(ARM_AHEAD_NS) / 10) {
            return seen;
        }
        seen.left_out = self.last().is_some_and(|l| at - l > ticks(LEFT_OUT_NS));
        self.armed = Some(Frame {
            k,
            at,
            locked: now.locked,
            light,
            pulse_ns: now.pulse_ns,
            prepared: false,
        });
        seen
    }

    /// Once the last frame's pulse is over: what was timed of it, and what the frame `next` needs.
    fn pulse_over(
        &mut self,
        hw: &mut impl FrameHw,
        lamp: &mut impl Lamp,
        next: Frame,
        pulse_ns: u32,
    ) -> Option<u32> {
        let now = hw.now();
        let last = self
            .last
            .filter(|l| !self.read && now.saturating_sub(l.at) >= ticks(READ_FROM_NS))?;
        self.read = true;
        // The latch and the pad first, then the time: however late this runs, a later pulse is
        // never believed.
        let latch = hw.latch();
        let high = hw.strobe_high();
        let since = hw.now().saturating_sub(last.at);
        let in_time = last.prepared && since < ticks(READ_TO_NS);
        // `XVS` restarts the count but keeps the latch: a later count is of the frame before.
        let edge = (in_time && (1..=since).contains(&latch)).then(|| nanos(latch));
        let lit = last.light == Light::Lit;
        let latency = edge.filter(|_| !lit);
        self.latency_ns = latency.or(self.latency_ns);
        if lit {
            let start = last.at + ticks(self.latency_ns.unwrap_or(0));
            let width = self.latency_ns.and_then(|latency| {
                // No end yet: as long as this so far.
                let end = edge.or((in_time && high).then(|| nanos(since)))?;
                Some(end.saturating_sub(latency))
            });
            lamp.over(start, width);
        }
        let edge = if next.light == Light::Lit {
            Edge::End
        } else {
            Edge::Start
        };
        // No switch once the second pulse may have begun: it has to go over the first one's count,
        // which would be believed again if the sensor missed the next trigger.
        let prepared = self.edge == Some(edge) || hw.take(edge, last.at + ticks(READ_TO_NS));
        if prepared {
            self.edge = Some(edge);
        }
        self.armed = Some(Frame { prepared, ..next });
        if let (Light::Lit, Some(latency)) = (next.light, self.latency_ns) {
            lamp.expect(next.at + ticks(latency), pulse_ns);
        }
        latency
    }
}

/// Frames kept to be matched with their pictures, which are there less than one period later.
const KEPT: usize = 4;

/// The frames triggered last, to find a picture's.
#[derive(Default)]
pub struct Started {
    frames: [Option<Frame>; KEPT],
    next: usize,
    latency_ns: Option<u32>,
}

/// Where a picture stands on the rig's timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The frame it is of.
    pub frame: Frame,
    /// Network time of the middle of its light.
    pub capture_ns: u64,
}

impl Started {
    /// None yet.
    pub const fn new() -> Self {
        Self {
            frames: [None; KEPT],
            next: 0,
            latency_ns: None,
        }
    }

    /// Takes in what a look found.
    pub fn add(&mut self, seen: &Seen) {
        self.latency_ns = seen.latency_ns.or(self.latency_ns);
        if seen.started.is_some() {
            self.frames[self.next] = seen.started;
            self.next = (self.next + 1) % KEPT;
        }
    }

    /// The frame whose last line arrived at tick `end`, and how long after its trigger, ns. `None`
    /// if no trigger started it.
    pub fn ended(&self, end: u64) -> Option<(Frame, u32)> {
        let after = |f: &Frame| end.saturating_sub(f.at);
        let believed = ticks(FRAME_END_MIN_NS)..ticks(FRAME_END_MAX_NS);
        let f = self
            .frames
            .iter()
            .flatten()
            .filter(|f| believed.contains(&after(f)))
            .max_by_key(|f| f.at)?;
        Some((*f, nanos(after(f))))
    }

    /// The place of `frame`, exposed for `exposure_ns`. `None` before the sensor's latency is known.
    pub fn place(&self, frame: Frame, exposure_ns: u32) -> Option<Place> {
        let light = if frame.light == Light::Lit {
            frame.pulse_ns
        } else {
            exposure_ns
        };
        Some(Place {
            frame,
            capture_ns: frame_ns(frame.k) + u64::from(self.latency_ns?) + u64::from(light / 2),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::PULSE_FAULT_NS;
    use crate::sim::{Board, LATENCY, MS};

    /// Lights two frames of three, and compares what it is told of each pulse with the board.
    #[derive(Default)]
    struct Judge {
        expected: Vec<u64>,
        told: Vec<(u64, Option<u32>)>,
    }

    impl Lamp for Judge {
        fn light(&mut self, k: u64, _: u32) -> Light {
            match k {
                _ if k % 120 == 119 => Light::Dark,
                _ if k.is_multiple_of(3) => Light::Unlit,
                _ => Light::Lit,
            }
        }
        fn expect(&mut self, start: u64, _: u32) {
            self.expected.push(start);
        }
        fn over(&mut self, start: u64, width_ns: Option<u32>) {
            self.told.push((start, width_ns));
        }
    }

    struct Run {
        board: Board,
        lamp: Judge,
        started: Vec<Frame>,
        latencies: Vec<(u64, u32)>,
        left_out: usize,
    }

    /// `ms` looks, with pulses of `pulse` ticks.
    fn run(seed: u64, ms: usize, pulse: u64) -> Run {
        let mut board = Board::new(seed);
        board.pulse = pulse;
        // Network time 0 at tick 0.
        let mut servo = Servo::new();
        servo.edge(0, 0, 0, 0, 0);
        let mut r = Run {
            board,
            lamp: Judge::default(),
            started: vec![],
            latencies: vec![],
            left_out: 0,
        };
        let mut f = Frames::new();
        for _ in 0..ms {
            r.board.pass(MS);
            let now = Now {
                servo: &servo,
                ppt: 0,
                locked: true,
                pulse_ns: nanos(pulse),
            };
            let seen = f.look(&mut r.board, &mut r.lamp, &now);
            r.started.extend(seen.started);
            r.latencies
                .extend(seen.latency_ns.map(|l| (f.last().unwrap(), l)));
            r.left_out += usize::from(seen.left_out);
        }
        r
    }

    /// Whether the sensor took the trigger at `at`.
    fn taken(r: &Run, at: u64) -> bool {
        let i = r.board.fired().binary_search_by_key(&at, |f| f.0);
        r.board.fired()[i.unwrap()].1
    }

    const SEEDS: std::ops::Range<u64> = 1..21;

    #[test]
    fn every_reading_is_its_own_frames_or_none() {
        let (mut read, mut pulses) = (0, 0);
        for seed in SEEDS {
            let r = run(seed, 20_000, 19_652);
            for &(at, ns) in &r.latencies {
                assert!(taken(&r, at), "a latency without an exposure");
                assert_eq!(ns, nanos(LATENCY));
            }
            for &(start, width) in &r.lamp.told {
                pulses += 1;
                let Some(width) = width else { continue };
                read += 1;
                // Before the first latency there is no width.
                assert!(taken(&r, start - LATENCY), "a width without a pulse");
                assert_eq!(width, nanos(19_652));
            }
        }
        assert!(
            pulses > 20_000 && read > pulses * 9 / 10,
            "{read} of {pulses}"
        );
    }

    #[test]
    fn a_pulse_that_goes_on_is_a_fault_at_the_first_look() {
        for seed in SEEDS {
            let r = run(seed, 5_000, ticks(PULSE_FAULT_NS) + 100_000);
            let read: Vec<_> = r.lamp.told.iter().filter_map(|t| t.1).collect();
            assert!(read.len() > 100);
            assert!(read.iter().all(|&w| w > PULSE_FAULT_NS));
        }
    }

    #[test]
    fn frames_start_on_their_time_and_only_stalls_leave_some_out() {
        for seed in SEEDS {
            let r = run(seed, 20_000, 19_652);
            let fired = r.board.fired();
            // The last one may not have been seen yet.
            assert!(fired.len() - r.started.len() <= 1);
            for (f, &(at, _)) in r.started.iter().zip(fired) {
                assert_eq!(f.at, at);
                assert!(f.at.abs_diff(frame_ns(f.k) / 25) <= 1);
            }
            let missing = r
                .started
                .windows(2)
                .filter(|w| w[1].k != w[0].k + 1)
                .count();
            assert_eq!(missing, r.left_out);
        }
    }

    #[test]
    fn a_picture_finds_its_own_frame_however_late_it_is() {
        let mut s = Started::new();
        let frame = |k: u64| Frame {
            k,
            at: k * 333_333,
            locked: true,
            light: if k.is_multiple_of(2) {
                Light::Lit
            } else {
                Light::Unlit
            },
            pulse_ns: 300_000,
            prepared: true,
        };
        s.add(&Seen {
            latency_ns: Some(792_300),
            ..Seen::default()
        });
        for k in 1..20 {
            s.add(&Seen {
                started: Some(frame(k)),
                ..Seen::default()
            });
            // From 5 ms after its trigger to 1.5 ms after the next one.
            for after in [200_000, 333_333, 390_000] {
                let (f, took) = s.ended(frame(k).at + after).unwrap();
                assert_eq!((f.k, took), (k, after as u32 * 25));
                let p = s.place(f, 1_000_000).unwrap();
                let half = if k.is_multiple_of(2) {
                    150_000
                } else {
                    500_000
                };
                assert_eq!(p.capture_ns, frame_ns(k) + 792_300 + half);
            }
        }
        assert_eq!(s.ended(frame(19).at + 1_000_000), None);
    }
}
