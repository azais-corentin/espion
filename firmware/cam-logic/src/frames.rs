//! The frames triggered: which one is next, which reading of `STROBE` belongs to which, and which
//! of them a picture is.
//!
//! [`Frames::look`] runs every millisecond, or later when something else keeps the core. It never
//! takes a reading for another frame's: one that comes too late to tell is no reading.

use crate::budget::{
    ARM_AHEAD_NS, FRAME_END_MAX_NS, FRAME_END_MIN_NS, LEFT_OUT_NS, PERIOD_NS, READ_FROM_NS,
    READ_TO_NS, WRITE_FROM_NS, WRITE_TO_NS,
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

/// How long the sensor exposes, and pulses `STROBE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Setting {
    /// Length of the exposure, ns.
    pub exposure_ns: u32,
    /// Length of the pulse, ns.
    pub pulse_ns: u32,
}

/// The settings written to the sensor. A triggered frame has the last one written before its trigger
/// (measured: 207 of 207), as long as none is written while it is exposed ([`Started::may_write`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    now: Setting,
    since: u64,
    before: Setting,
}

impl Settings {
    /// None written yet.
    pub const fn new() -> Self {
        let none = Setting {
            exposure_ns: 0,
            pulse_ns: 0,
        };
        Self {
            now: none,
            since: 0,
            before: none,
        }
    }

    /// `set` is in the sensor since tick `at`.
    pub const fn write(&mut self, at: u64, set: Setting) {
        (self.before, self.now, self.since) = (self.now, set, at);
    }

    /// The one in the sensor.
    pub const fn now(&self) -> Setting {
        self.now
    }

    /// The one of the frame triggered at tick `at`, no earlier than the last but one was written.
    pub const fn of(&self, at: u64) -> Setting {
        if self.since <= at {
            self.now
        } else {
            self.before
        }
    }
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
    /// How it is exposed. Until its trigger, the last setting known.
    pub set: Setting,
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
    /// What the sensor was given.
    pub settings: &'a Settings,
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
                seen.latency_ns = self.wait(hw, lamp, armed, now.settings.now());
                return seen;
            }
            hw.lower();
            let frame = Frame {
                // The clock may have been stepped since it was set.
                locked: armed.locked && now.locked,
                set: now.settings.of(armed.at),
                ..armed
            };
            (self.armed, self.last, self.read) = (None, Some(frame), false);
            seen.started = Some(frame);
            if frame.set != armed.set {
                // Written since the last look; its pulse is still to come.
                self.foretell(lamp, &frame);
            }
        }
        let Some((k, at)) =
            now.servo
                .next_frame(hw.now(), ticks(ARM_AHEAD_NS), self.last(), now.ppt)
        else {
            return seen;
        };
        let set = now.settings.now();
        let light = lamp.light(k, set.pulse_ns);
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
            set,
            prepared: false,
        });
        seen
    }

    /// Until the frame `next` is triggered: once the last one's pulse is over, what was timed of it
    /// and what `next` needs; then `next`'s pulse again if its setting is changed to `set`.
    fn wait(
        &mut self,
        hw: &mut impl FrameHw,
        lamp: &mut impl Lamp,
        next: Frame,
        set: Setting,
    ) -> Option<u32> {
        if next.prepared && next.set != set {
            let next = Frame { set, ..next };
            self.armed = Some(next);
            self.foretell(lamp, &next);
        }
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
        let next = Frame {
            prepared,
            set,
            ..next
        };
        self.armed = Some(next);
        self.foretell(lamp, &next);
        latency
    }

    /// Tells `lamp` when the pulse of `frame` comes, if it lights it.
    fn foretell(&self, lamp: &mut impl Lamp, frame: &Frame) {
        if let (Light::Lit, Some(latency)) = (frame.light, self.latency_ns) {
            lamp.expect(frame.at + ticks(latency), frame.set.pulse_ns);
        }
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

    /// Whether the exposure may be written at tick `now`: no frame is exposed before it is done.
    pub fn may_write(&self, now: u64) -> bool {
        let last = self.frames[(self.next + KEPT - 1) % KEPT];
        last.is_none_or(|f| {
            let after = now.saturating_sub(f.at) % ticks(PERIOD_NS);
            (ticks(WRITE_FROM_NS)..ticks(WRITE_TO_NS)).contains(&after)
        })
    }

    /// The place of `frame`. `None` before the sensor's latency is known.
    pub fn place(&self, frame: Frame) -> Option<Place> {
        let light = if frame.light == Light::Lit {
            frame.set.pulse_ns
        } else {
            frame.set.exposure_ns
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
        /// The last pulse foretold.
        expected: Option<(u64, u32)>,
        /// Frames whose pulse came as foretold, and the others.
        foretold: (u32, u32),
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
        fn expect(&mut self, start: u64, pulse_ns: u32) {
            self.expected = Some((start, pulse_ns));
        }
        fn over(&mut self, start: u64, width_ns: Option<u32>) {
            if let Some(width) = width_ns {
                if self.expected == Some((start, width)) {
                    self.foretold.0 += 1;
                } else {
                    self.foretold.1 += 1;
                }
            }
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

    /// The setting whose pulse lasts `pulse` ticks.
    fn set(pulse: u64) -> Setting {
        Setting {
            exposure_ns: nanos(pulse) + 40_000,
            pulse_ns: nanos(pulse),
        }
    }

    /// `ms` looks, with pulses of `pulse` ticks; `steps`: of another length every 100 looks.
    fn run(seed: u64, ms: usize, pulse: u64, steps: bool) -> Run {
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
        let mut settings = Settings::new();
        settings.write(0, set(pulse));
        let mut started = Started::new();
        let mut due = 100;
        for i in 0..ms {
            r.board.pass(MS);
            if steps && i >= due && started.may_write(r.board.t) {
                due = i + 100;
                let to = pulse - (i as u64 * 7919) % (pulse / 2);
                r.board.write(to);
                settings.write(r.board.t, set(to));
            }
            let now = Now {
                servo: &servo,
                ppt: 0,
                locked: true,
                settings: &settings,
            };
            let seen = f.look(&mut r.board, &mut r.lamp, &now);
            started.add(&seen);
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
            let r = run(seed, 20_000, 19_652, false);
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
            let r = run(seed, 5_000, ticks(PULSE_FAULT_NS) + 100_000, false);
            let read: Vec<_> = r.lamp.told.iter().filter_map(|t| t.1).collect();
            assert!(read.len() > 100);
            assert!(read.iter().all(|&w| w > PULSE_FAULT_NS));
        }
    }

    #[test]
    fn frames_start_on_their_time_and_only_stalls_leave_some_out() {
        for seed in SEEDS {
            let r = run(seed, 20_000, 19_652, false);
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
    fn a_frame_has_the_setting_it_was_exposed_with() {
        let mut foretold = (0, 0);
        for seed in SEEDS {
            let r = run(seed, 20_000, 19_652, true);
            for f in &r.started {
                if let Some(pulse) = r.board.pulse_of(f.at) {
                    assert_eq!(f.set, set(pulse), "seed {seed}, frame {}", f.k);
                }
            }
            foretold.0 += r.lamp.foretold.0;
            foretold.1 += r.lamp.foretold.1;
        }
        // Also the first with a new pulse, but when the core was busy in between.
        assert!(foretold.1 * 100 < foretold.0, "{foretold:?}");
    }

    #[test]
    fn the_exposure_is_written_between_two() {
        let mut s = Started::new();
        assert!(s.may_write(0), "nothing is triggered");
        let at = 1_000_000;
        s.add(&Seen {
            started: Some(Frame {
                k: 3,
                at,
                locked: true,
                light: Light::Unlit,
                set: Setting::default(),
                prepared: false,
            }),
            ..Seen::default()
        });
        // The next one comes at 8.33 ms, seen a little later.
        for (us, may) in [
            (0, false),
            (1_400, false),
            (1_600, true),
            (5_700, true),
            (6_000, false),
            (8_400, false),
            (9_900, true),
        ] {
            assert_eq!(s.may_write(at + us * 40), may, "{us} us after the trigger");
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
            set: Setting {
                exposure_ns: 1_000_000,
                pulse_ns: 300_000,
            },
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
                let p = s.place(f).unwrap();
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
