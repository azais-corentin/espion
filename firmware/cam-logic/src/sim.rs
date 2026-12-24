//! A simulated board for the tests: the timer whose alarm raises `XVS`, the sensor's `STROBE` and the
//! timer that latches it, the LEDs with their supply and their ADC, and a core on which something
//! else runs at any moment.

pub mod string;

use crate::budget::READOUT_MIN_NS;
use crate::frames::{Edge, FrameHw, Light};
use crate::lamp::{LampHw, Reading, Start, Supply, When};
use string::Unit;

/// A millisecond in ticks.
pub const MS: u64 = 40_000;
/// The sensor's latency, 792.3 µs.
pub const LATENCY: u64 = 31_692;
/// From the start of the exposure to `STROBE`'s second pulse: the shortest readout.
const SECOND: u64 = READOUT_MIN_NS as u64 / 25;
/// The longest step of the supply's model, ticks (10 µs).
const STEP: u64 = 400;
/// The rail with the boost off: `+5V` less D3's drop.
const IDLE_V: f64 = 4.6;
/// The current through the string between the pulses, A.
const BETWEEN_A: f64 = 60e-6;
/// The duty the boost starts at.
const START_DUTY: u16 = 120;

pub struct Board {
    pub t: u64,
    /// Length of `STROBE`'s pulses.
    pub pulse: u64,
    /// The sensor misses one trigger in this many.
    pub misses: u64,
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
    xvs: bool,

    /// The LEDs and their supply, and what is wrong with them.
    pub string: Unit,
    pub poe: bool,
    pub chip_mc: Option<i32>,
    pub sink_off: bool,
    pub open: bool,
    pub adc_dead: bool,
    /// One reading in this many is started late; 0: none.
    pub adc_late: u64,
    /// +32V.
    pub rail: f64,
    duty: u16,
    locked: bool,
    gate: bool,
    led_en: bool,
    /// The rail is worked out up to here.
    solved: u64,
    /// When the reading of the next pulse starts, and the last one started: when, and what it read.
    armed: Option<u64>,
    read: Option<(When, u64, u32)>,
    /// `LED_K` at the end of each lit pulse, V.
    pub ends: Vec<f64>,
    /// How long the LEDs were lit, ticks, and the energy in Q1.
    pub lit_ticks: u64,
    pub q1_mj: f64,
    /// The triggers, and whether `LED_EN` was high after each.
    pub raised: Vec<(u64, bool)>,
}

impl Board {
    pub fn new(seed: u64) -> Self {
        Self {
            t: 1000,
            pulse: 0,
            misses: 50,
            // Any number but 0 will do.
            seed: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            alarm: None,
            fired: vec![],
            pulses: vec![],
            levels: vec![],
            high: false,
            taken: Edge::Start,
            latch: 0,
            xvs: false,
            string: Unit {
                vf: 1.6,
                bank: 660e-6,
                full: 32.4,
                amps: 0.77,
            },
            poe: true,
            chip_mc: Some(40_000),
            sink_off: false,
            open: false,
            adc_dead: false,
            adc_late: 0,
            rail: IDLE_V,
            duty: 0,
            locked: false,
            gate: false,
            led_en: false,
            solved: 1000,
            armed: None,
            read: None,
            ends: vec![],
            lit_ticks: 0,
            q1_mj: 0.0,
            raised: vec![],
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

    /// The triggers stop: no alarm, `XVS` low.
    pub fn cancel(&mut self) {
        (self.alarm, self.xvs) = (None, false);
    }

    pub fn boost_on(&self) -> bool {
        self.duty > 0
    }

    /// The next trigger raises `LED_EN`, or it is high.
    pub fn may_light(&self) -> bool {
        self.gate || self.led_en
    }

    /// PoE goes: the interrupt lowers `LED_EN` and the boost, and locks them.
    pub fn lose_poe(&mut self) {
        self.solve();
        self.poe = false;
        self.locked = true;
        (self.gate, self.led_en, self.duty) = (false, false, 0);
    }

    fn random(&mut self) -> u64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed
    }

    /// The LEDs are lit.
    fn lit(&self) -> bool {
        self.high && self.led_en && !self.sink_off && !self.open
    }

    /// `LED_K` now, V.
    fn led_k(&self) -> f64 {
        if self.open {
            0.0
        } else if self.lit() {
            self.string.sink(self.rail).0
        } else {
            (self.rail - self.string.string(35e-6)).max(0.0)
        }
    }

    /// Works the rail out up to now.
    fn solve(&mut self) {
        while self.solved < self.t {
            let ticks = STEP.min(self.t - self.solved);
            self.solved += ticks;
            if self.duty == 0 && self.rail <= IDLE_V {
                self.solved = self.t;
                return;
            }
            let dt = ticks as f64 * 25e-9;
            let load = if self.lit() {
                let (k, i) = self.string.sink(self.rail);
                self.lit_ticks += ticks;
                self.q1_mj += k * i * dt * 1000.0;
                i
            } else {
                BETWEEN_A
            };
            self.rail = self.string.step(self.rail, self.duty, load, dt);
            self.rail = self.rail.max(IDLE_V);
        }
    }

    /// `ticks` pass.
    pub fn pass(&mut self, ticks: u64) {
        let end = self.t + ticks;
        loop {
            let level = self.levels.iter().map(|l| l.0).min().unwrap_or(u64::MAX);
            let alarm = self.alarm.unwrap_or(u64::MAX);
            let read = self.armed.map_or(u64::MAX, |at| at.max(self.t));
            let next = level.min(alarm).min(read);
            if next > end {
                break;
            }
            self.t = next;
            // A step of the supply at least 10 µs long, but for what changes the load.
            if read == next {
                self.armed = None;
                self.convert(When::InPulse);
            } else if alarm == next {
                self.trigger();
            } else {
                self.solve();
                self.strobe(level);
            }
        }
        self.t = end;
        if self.t - self.solved >= STEP {
            self.solve();
        }
    }

    fn trigger(&mut self) {
        let at = self.t;
        assert!(!self.xvs, "XVS was never lowered: no edge");
        self.xvs = true;
        self.alarm = None;
        self.solve();
        self.led_en |= self.gate;
        self.raised.push((at, self.led_en));
        let taken = !self.random().is_multiple_of(self.misses);
        self.fired.push((at, taken));
        if taken {
            self.pulses.push((at, self.pulse));
            for start in [at + LATENCY, at + LATENCY + SECOND] {
                self.levels.push((start, true));
                self.levels.push((start + self.pulse, false));
            }
        }
    }

    fn strobe(&mut self, at: u64) {
        let i = self.levels.iter().position(|l| l.0 == at).unwrap();
        let (_, high) = self.levels.swap_remove(i);
        if !high {
            if self.lit() {
                self.ends.push(self.led_k());
            }
            self.led_en = false;
        }
        self.high = high;
        if high == (self.taken == Edge::Start) {
            self.latch = at - self.fired.last().unwrap().0;
        }
    }

    fn convert(&mut self, when: When) {
        self.solve();
        // The ADC's noise, mV.
        let noise = (self.random() % 111) as f64 - 55.0;
        let mv = (self.led_k() * 1000.0 + noise).max(0.0) as u32;
        self.read = (!self.adc_dead).then_some((when, self.t, mv));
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

impl LampHw for Board {
    fn supply(&mut self) -> Supply {
        if self.locked {
            Supply::Locked
        } else if self.poe {
            Supply::Poe
        } else {
            Supply::Usb
        }
    }

    fn chip_mc(&mut self) -> Option<i32> {
        self.chip_mc
    }

    fn start(&mut self) -> Start {
        self.access();
        // The status line has the ADC one time in 8.
        if self.random().is_multiple_of(8) {
            return Start::Busy;
        }
        self.solve();
        self.duty = START_DUTY;
        self.read = None;
        Start::Started
    }

    fn duty(&mut self) -> u16 {
        self.duty
    }

    fn hold(&mut self, duty: u16) {
        self.solve();
        if self.boost_on() {
            self.duty = duty;
        }
    }

    fn off(&mut self) {
        self.solve();
        (self.gate, self.led_en, self.duty) = (false, false, 0);
        (self.armed, self.read) = (None, None);
    }

    fn gate(&mut self, open: bool) -> bool {
        self.access();
        self.gate = open && self.poe && !self.locked;
        self.gate
    }

    fn drop_led_en(&mut self) {
        self.solve();
        self.led_en = false;
    }

    fn read_at(&mut self, at_us: u64) {
        self.access();
        let late = if self.adc_late > 0 && self.random().is_multiple_of(self.adc_late) {
            self.random() % 8_000
        } else {
            self.random() % 200
        };
        self.armed = Some(at_us * 40 + late);
    }

    fn read_now(&mut self) {
        self.access();
        self.convert(When::Between);
    }

    fn reading(&mut self, when: When) -> Option<Reading> {
        self.access();
        let (_, at, led_k_mv) = self.read.take_if(|r| r.0 == when)?;
        Some(Reading {
            led_k_mv,
            at_us: at / 40,
        })
    }
}

/// The LEDs of a [`Rig`], with its board at hand.
pub trait Lights {
    fn light(&mut self, b: &mut Board, k: u64, pulse_ns: u32) -> Light;
    fn expect(&mut self, b: &mut Board, start: u64, pulse_ns: u32);
    fn over(&mut self, b: &mut Board, start: u64, width_ns: Option<u32>);
}

/// The board, and who runs its LEDs.
pub struct Rig<L> {
    pub board: Board,
    pub lights: L,
}

impl<L: Lights> FrameHw for Rig<L> {
    fn now(&mut self) -> u64 {
        self.board.access();
        self.board.t
    }

    fn latch(&mut self) -> u64 {
        self.board.access();
        self.board.latch
    }

    fn strobe_high(&mut self) -> bool {
        self.board.access();
        self.board.high
    }

    fn alarm_pending(&mut self) -> bool {
        self.board.access();
        self.board.alarm.is_some()
    }

    fn lower(&mut self) {
        self.board.access();
        self.board.xvs = false;
    }

    fn arm(&mut self, at: u64, margin: u64) -> bool {
        self.board.access();
        // Nothing comes between the time and the alarm.
        let ahead = self.board.t + margin < at;
        if ahead {
            self.board.alarm = Some(at);
        }
        ahead
    }

    fn take(&mut self, edge: Edge, before: u64) -> bool {
        self.board.access();
        // Nothing comes between these two either.
        let in_time = self.board.t < before;
        if in_time {
            self.board.taken = edge;
        }
        in_time
    }

    fn light(&mut self, k: u64, pulse_ns: u32) -> Light {
        self.lights.light(&mut self.board, k, pulse_ns)
    }

    fn expect(&mut self, start: u64, pulse_ns: u32) {
        self.lights.expect(&mut self.board, start, pulse_ns);
    }

    fn over(&mut self, start: u64, width_ns: Option<u32>) {
        self.lights.over(&mut self.board, start, width_ns);
    }
}
