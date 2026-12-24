//! What the IR LEDs do: when they may light, how their supply is set, and what stops them. The
//! hardware makes the pulses, times them and cuts them off; [`Lamp`] allows them frame by frame and
//! judges each from the voltage left under the string, `LED_K` (FW-22, `docs/hardware/led.md`).
//!
//! **They stop** for good, until the host turns them off and on, at a fault ([`LedFault`]), when the
//! chip reaches [`CHIP_MAX_MC`] or when its temperature can't be read. While PoE is gone, no frame is
//! triggered or the pulse is too short, they wait.
//!
//! **The transistor's mean power** ([`P_LIMIT_MW`]) holds from the first pulse: each frame earns that
//! much energy, and a pulse that would cost more than was earned is left out (after a warm start,
//! when the bank still holds more than the string needs).

use espion_proto::cam::{DARK_EVERY, LedFault, LedStatus, LedWait};

use crate::budget::{
    BETWEEN_NS, FRAME_HZ, LED_PULSE_MIN_NS, PULSE_FAULT_NS, PULSE_MAX_NS, SAMPLE_HOLD_NS,
    SAMPLE_LEAD_NS, SAMPLE_SETTLE_NS,
};
use crate::frames::Light;
use crate::headroom::{self, Headroom};

/// Time per duty tick while the supply ramps up, µs (FW-7).
pub const RAMP_STEP_US: u64 = 4_000;

/// FW-22's between-pulse floor, V(`LED_K`) = 1 V, and the readings in a row below it that count.
const FLOOR_MV: u32 = 1000;
const FLOOR_MAX: u8 = 2;
/// Conducting, `LED_K` falls at least this far below its between-pulse level (FW-22), and the
/// pulses in a row without that that count.
const SINK_ON_MV: u32 = 1500;
const SINK_OFF_MAX: u8 = 5;
/// Pulses, or steps of the ramp, in a row without a reading before the loop counts as blind
/// (FW-22: 1 s at most).
const BLIND_MAX: u16 = 120;

/// Q1's mean power limit (FW-22).
pub const P_LIMIT_MW: u32 = 400;
/// The most LED current the design allows (the DC derating curve at 30 °C, led.md).
const I_LED_MAX_MA: u32 = 933;
/// Half the bank's droop over a [`PULSE_MAX_NS`] pulse at [`I_LED_MAX_MA`] and 660 µF − 20 %.
const HALF_DROOP_MV: u32 = 450;
/// Energy one frame period earns, and the most that is kept: a pulse at full scale, µJ.
const EARNED_UJ: u32 = P_LIMIT_MW * 1000 / FRAME_HZ as u32;
const EARNED_MAX_UJ: u32 = 10_000;

/// The chip's temperature that stops the LEDs, m°C (user decision 2026-12-24). It is the P4's die;
/// the LEDs and Q1 are not measured.
pub const CHIP_MAX_MC: i32 = 52_000;
const CHIP_EVERY_US: u64 = 500_000;

/// Where the board's power comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Supply {
    /// PoE.
    Poe,
    /// Not enough for the LEDs.
    Usb,
    /// PoE was lost since the restart, or an update ran: the boost is locked off.
    Locked,
}

/// What came of [`LampHw::start`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// It runs.
    Started,
    /// The ADC is in use: later.
    Busy,
    /// The boost does not start.
    Failed,
}

/// What a reading of `LED_K` is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Near the end of a pulse.
    InPulse,
    /// Between two.
    Between,
}

/// One reading of `LED_K`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    /// The voltage, mV.
    pub led_k_mv: u32,
    /// When its conversion started, µs since boot.
    pub at_us: u64,
}

/// The LEDs' hardware as [`Lamp`] sees it: the boost (set by its duty, in ticks of
/// [`headroom::DUTY_MAX`]), `LED_EN`, the ADC on `LED_K`, and what they depend on.
pub trait LampHw {
    /// The power now.
    fn supply(&mut self) -> Supply;
    /// The chip's temperature, m°C; `None`: it can't be read.
    fn chip_mc(&mut self) -> Option<i32>;
    /// Takes the ADC for `LED_K` and starts the boost at the bottom of its ramp.
    fn start(&mut self) -> Start;
    /// The boost's duty; 0 while it is off.
    fn duty(&mut self) -> u16;
    /// Moves the running boost to `duty`.
    fn hold(&mut self, duty: u16);
    /// `LED_EN` low at once and with the next triggers, then the boost off, and the ADC given back.
    /// Also when they are already.
    fn off(&mut self);
    /// Whether the next trigger may raise `LED_EN`. Returns whether it will: not without PoE.
    fn gate(&mut self, open: bool) -> bool;
    /// `LED_EN` low now, until the next trigger.
    fn drop_led_en(&mut self);
    /// Has `LED_K` read at `at_us`, in a pulse.
    fn read_at(&mut self, at_us: u64);
    /// Has it read now, between two pulses.
    fn read_now(&mut self);
    /// The last reading asked for, once, if it was for `when` and is done.
    fn reading(&mut self, when: When) -> Option<Reading>;
}

/// What the host asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Host {
    /// It wants them on.
    pub on: bool,
    /// How often a host has turned them off since boot. It ends a fault, however short.
    pub offs: u32,
}

/// What one look goes by.
#[derive(Clone, Copy, Debug)]
pub struct Now {
    /// µs since boot.
    pub us: u64,
    /// What the host asks for.
    pub host: Host,
    /// Frames are being triggered.
    pub triggering: bool,
    /// The last trigger, µs since boot.
    pub trigger_us: Option<u64>,
    /// Length of STROBE's pulses as set, ns.
    pub pulse_ns: u32,
}

/// What the LEDs do, for the camera stream's state and the status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// What they do.
    pub status: LedStatus,
    /// Length of their pulses as set, ns.
    pub pulse_ns: u32,
    /// The boost's.
    pub duty: u16,
    /// `LED_K` at the last pulse's end, mV.
    pub in_pulse_mv: u32,
    /// `LED_K` between the pulses, mV.
    pub between_mv: u32,
    /// Pulses since boot.
    pub pulses: u32,
    /// Those without a usable reading.
    pub unread: u32,
    /// Those left out for Q1's sake.
    pub left_out: u32,
    /// The longest pulse, ns.
    pub width_max_ns: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Off,
    /// The boost ramps up from its idle level (FW-7); the last step, µs.
    Ramp(u64),
    On,
}

/// The LEDs.
pub struct Lamp {
    phase: Phase,
    host: Host,
    fault: Option<LedFault>,
    headroom: Headroom,
    earned_uj: u32,
    /// The last pulse's reading, to be compared with the one after it.
    judged: Option<u32>,
    asked_between: bool,
    below_floor: u8,
    not_conducting: u8,
    blind: u16,
    chip_due_us: u64,
    r: Report,
}

/// The energy a pulse of `pulse_ns` may leave in Q1 when it ends with `led_k_mv`, µJ.
fn cost_uj(led_k_mv: u32, pulse_ns: u32) -> u32 {
    // mV x mA = µW.
    let uw = u64::from(led_k_mv + HALF_DROOP_MV) * u64::from(I_LED_MAX_MA);
    (uw * u64::from(pulse_ns) / 1_000_000_000) as u32
}

impl Default for Lamp {
    fn default() -> Self {
        Self::new()
    }
}

impl Lamp {
    /// Off.
    pub const fn new() -> Self {
        Self {
            phase: Phase::Off,
            host: Host { on: false, offs: 0 },
            fault: None,
            headroom: Headroom::new(),
            earned_uj: 0,
            judged: None,
            asked_between: false,
            below_floor: 0,
            not_conducting: 0,
            blind: 0,
            chip_due_us: 0,
            r: Report {
                status: LedStatus::Off,
                pulse_ns: 0,
                duty: 0,
                in_pulse_mv: 0,
                between_mv: 0,
                pulses: 0,
                unread: 0,
                left_out: 0,
                width_max_ns: 0,
            },
        }
    }

    /// What they do now.
    pub const fn report(&self) -> &Report {
        &self.r
    }

    /// Decides whether the trigger of frame `k` lights it, with a pulse of `pulse_ns`.
    pub fn light(&mut self, hw: &mut impl LampHw, k: u64, pulse_ns: u32) -> Light {
        let dark = self.host.on && k % DARK_EVERY == DARK_EVERY - 1;
        self.earned_uj = (self.earned_uj + EARNED_UJ).min(EARNED_MAX_UJ);
        let mut lit = self.phase == Phase::On
            && !dark
            && (LED_PULSE_MIN_NS..=PULSE_MAX_NS).contains(&pulse_ns);
        if lit {
            let cost = cost_uj(self.r.in_pulse_mv, pulse_ns);
            if cost <= self.earned_uj {
                self.earned_uj -= cost;
            } else {
                lit = false;
                self.r.left_out = self.r.left_out.wrapping_add(1);
            }
        }
        if hw.gate(lit) {
            self.r.pulses = self.r.pulses.wrapping_add(1);
            Light::Lit
        } else if dark {
            Light::Dark
        } else {
            Light::Unlit
        }
    }

    /// The next pulse starts at `start_us` and lasts `pulse_ns`: has `LED_K` read
    /// [`SAMPLE_LEAD_NS`] before its end.
    pub fn expect(&self, hw: &mut impl LampHw, start_us: u64, pulse_ns: u32) {
        hw.read_at(start_us + u64::from(pulse_ns.saturating_sub(SAMPLE_LEAD_NS) / 1000));
    }

    /// A lit pulse is over: it started at `start_us` and lasted `width_ns` (`None`: not seen in
    /// time).
    pub fn over(&mut self, hw: &mut impl LampHw, start_us: u64, width_ns: Option<u32>) {
        if width_ns.is_none() {
            // Perhaps no pulse came to lower it; the next one may be a dark frame's.
            hw.drop_led_en();
        }
        let reading = hw.reading(When::InPulse);
        self.asked_between = false;
        self.judged = None;
        if self.phase != Phase::On {
            return;
        }
        let read = width_ns.and_then(|width| {
            self.r.width_max_ns = self.r.width_max_ns.max(width);
            let r = reading?;
            let after = u32::try_from(r.at_us.saturating_sub(start_us)).ok()? * 1000;
            (after >= SAMPLE_SETTLE_NS && after + SAMPLE_HOLD_NS <= width).then_some(r.led_k_mv)
        });
        if width_ns.is_some_and(|w| w > PULSE_FAULT_NS) {
            return self.stop(hw, LedFault::LongPulse);
        }
        let Some(mv) = read else {
            self.r.unread = self.r.unread.wrapping_add(1);
            return self.missed(hw);
        };
        self.blind = 0;
        self.r.in_pulse_mv = mv;
        self.judged = Some(mv);
        match self.headroom.next(hw.duty(), mv) {
            Ok(duty) => hw.hold(duty),
            Err(headroom::Fault::LowSupply) => self.stop(hw, LedFault::LowSupply),
            Err(headroom::Fault::Shorted) => self.stop(hw, LedFault::Shorted),
        }
    }

    /// Every millisecond. Returns whether the status has changed.
    pub fn tick(&mut self, hw: &mut impl LampHw, now: &Now) -> bool {
        let turned_off = self.host.offs != now.host.offs;
        self.host = now.host;
        self.r.pulse_ns = now.pulse_ns;
        if !self.host.on || turned_off {
            (self.fault, self.chip_due_us) = (None, now.us);
        }
        if self.host.on && now.us >= self.chip_due_us {
            self.chip_due_us = now.us + CHIP_EVERY_US;
            if hw.chip_mc().is_none_or(|t| t >= CHIP_MAX_MC) && self.fault.is_none() {
                self.stop(hw, LedFault::Hot);
            }
        }
        let status = self.status(hw, now);
        if !matches!(status, LedStatus::On | LedStatus::Starting) {
            self.off(hw);
        }
        let changed = status != self.r.status;
        self.r.status = status;
        self.r.duty = hw.duty();
        changed
    }

    fn status(&mut self, hw: &mut impl LampHw, now: &Now) -> LedStatus {
        if !self.host.on {
            return LedStatus::Off;
        }
        if let Some(f) = self.fault {
            return LedStatus::Stopped(f);
        }
        match hw.supply() {
            Supply::Locked => return LedStatus::Waiting(LedWait::PowerLost),
            Supply::Usb => return LedStatus::Waiting(LedWait::Usb),
            Supply::Poe => {}
        }
        if !now.triggering {
            return LedStatus::Waiting(LedWait::NotTriggered);
        }
        if now.pulse_ns < LED_PULSE_MIN_NS {
            return LedStatus::Waiting(LedWait::ShortExposure);
        }
        self.run(hw, now);
        match (self.fault, self.phase) {
            (Some(f), _) => LedStatus::Stopped(f),
            (None, Phase::On) => LedStatus::On,
            (None, _) => LedStatus::Starting,
        }
    }

    /// The supply's ramp, then the readings between the pulses.
    fn run(&mut self, hw: &mut impl LampHw, now: &Now) {
        match self.phase {
            Phase::Off => {
                match hw.start() {
                    Start::Busy => return,
                    Start::Failed => return self.stop(hw, LedFault::NoSupply),
                    Start::Started => {}
                }
                self.headroom = Headroom::new();
                (self.earned_uj, self.judged, self.asked_between) = (0, None, true);
                (self.below_floor, self.not_conducting, self.blind) = (0, 0, 0);
                hw.read_now();
                self.phase = Phase::Ramp(now.us);
            }
            Phase::Ramp(step) if now.us - step >= RAMP_STEP_US => {
                let duty = hw.duty();
                if let Some(Reading { led_k_mv, .. }) = hw.reading(When::Between) {
                    self.blind = 0;
                    self.r.between_mv = led_k_mv;
                    if duty >= headroom::DUTY_MIN && led_k_mv >= headroom::START_MV {
                        // No pulse yet: it can't end higher than this.
                        self.r.in_pulse_mv = led_k_mv;
                        self.phase = Phase::On;
                        return;
                    }
                    if duty >= headroom::DUTY_MAX {
                        return self.stop(hw, LedFault::NoSupply);
                    }
                    hw.hold(duty + 1);
                } else {
                    self.missed(hw);
                    if self.fault.is_some() {
                        return;
                    }
                }
                hw.read_now();
                self.phase = Phase::Ramp(now.us);
            }
            Phase::Ramp(_) => {}
            Phase::On if !self.asked_between => {
                let recovered = |t| now.us.saturating_sub(t) >= u64::from(BETWEEN_NS / 1000);
                if now.trigger_us.is_some_and(recovered) {
                    self.asked_between = true;
                    hw.read_now();
                }
            }
            Phase::On => {
                if let Some(r) = hw.reading(When::Between) {
                    self.between(hw, r.led_k_mv);
                }
            }
        }
    }

    /// A reading that did not come, or could not be used.
    fn missed(&mut self, hw: &mut impl LampHw) {
        self.blind += 1;
        if self.blind >= BLIND_MAX {
            self.stop(hw, LedFault::NoReading);
        }
    }

    /// `LED_K` between two pulses: whether the supply is there, and the current flowed.
    fn between(&mut self, hw: &mut impl LampHw, mv: u32) {
        self.r.between_mv = mv;
        self.below_floor = if mv < FLOOR_MV {
            self.below_floor + 1
        } else {
            0
        };
        if self.below_floor >= FLOOR_MAX {
            return self.stop(hw, LedFault::NoSupply);
        }
        if let Some(inside) = self.judged.take() {
            self.not_conducting = if inside + SINK_ON_MV > mv {
                self.not_conducting + 1
            } else {
                0
            };
            if self.not_conducting >= SINK_OFF_MAX {
                self.stop(hw, LedFault::NoCurrent);
            }
        }
    }

    /// Off for `why`, until the host turns them off and on.
    fn stop(&mut self, hw: &mut impl LampHw, why: LedFault) {
        self.fault = Some(why);
        self.off(hw);
    }

    fn off(&mut self, hw: &mut impl LampHw) {
        self.phase = Phase::Off;
        hw.off();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::{Frames, Now as FrameNow, Setting, Settings};
    use crate::servo::Servo;
    use crate::sim::string::Unit;
    use crate::sim::{Board, Lights, MS, Rig};

    impl Lights for Lamp {
        fn light(&mut self, b: &mut Board, k: u64, pulse_ns: u32) -> Light {
            Self::light(self, b, k, pulse_ns)
        }
        fn expect(&mut self, b: &mut Board, start: u64, pulse_ns: u32) {
            Self::expect(self, b, start / 40, pulse_ns);
        }
        fn over(&mut self, b: &mut Board, start: u64, width_ns: Option<u32>) {
            Self::over(self, b, start / 40, width_ns);
        }
    }

    const UNIT: Unit = Unit {
        vf: 1.6,
        bank: 660e-6,
        full: 32.4,
        amps: 0.77,
    };

    /// A board with its host, run look by look.
    struct Bench {
        rig: Rig<Lamp>,
        frames: Frames,
        servo: Servo,
        settings: Settings,
        host: Host,
        triggering: bool,
        /// Status changes: when (ms) and to what.
        changes: Vec<(u64, LedStatus)>,
        /// The tenth of a second going on, and Q1's energy when it began, mJ; the most it took in
        /// one.
        tenth: (u64, f64),
        worst_mj: f64,
    }

    impl Bench {
        fn new(seed: u64, pulse_us: u32) -> Self {
            let mut b = Self {
                rig: Rig {
                    board: Board::new(seed),
                    lights: Lamp::new(),
                },
                frames: Frames::new(),
                servo: Servo::new(),
                settings: Settings::new(),
                host: Host { on: true, offs: 0 },
                triggering: true,
                changes: vec![],
                tenth: (0, 0.0),
                worst_mj: 0.0,
            };
            b.servo.edge(0, 0, 0, 0, 0);
            b.rig.board.string = UNIT;
            b.pulse(pulse_us);
            b
        }

        /// Pulses of `us` from now on.
        fn pulse(&mut self, us: u32) {
            self.rig.board.pulse = u64::from(us) * 40;
            let set = Setting {
                exposure_ns: us * 1000 + 40_000,
                pulse_ns: us * 1000,
            };
            self.settings.write(self.rig.board.t, set);
        }

        fn status(&self) -> LedStatus {
            self.rig.lights.report().status
        }

        /// `ms` looks. After each, what must hold whatever happens.
        fn run(&mut self, ms: u64) -> &mut Self {
            for _ in 0..ms {
                self.rig.board.pass(MS);
                if self.triggering {
                    let now = FrameNow {
                        servo: &self.servo,
                        ppt: 0,
                        locked: true,
                        settings: &self.settings,
                    };
                    self.frames.look(&mut self.rig, &now);
                } else {
                    self.frames.restart();
                    self.rig.board.cancel();
                }
                let b = &mut self.rig.board;
                let now = Now {
                    us: b.t / 40,
                    host: self.host,
                    triggering: self.triggering,
                    trigger_us: self.frames.last().map(|t| t / 40),
                    pulse_ns: self.settings.now().pulse_ns,
                };
                if self.rig.lights.tick(b, &now) {
                    self.changes
                        .push((b.t / MS, self.rig.lights.report().status));
                }
                self.check();
            }
            self
        }

        fn check(&mut self) {
            let status = self.status();
            let b = &self.rig.board;
            if !matches!(status, LedStatus::On | LedStatus::Starting) {
                assert!(!b.boost_on(), "{status:?} with the boost on");
                assert!(!b.may_light(), "{status:?}, and the next trigger lights");
            }
            // Q1's energy: its mean power, and one pulse at full scale at once.
            if b.t / (100 * MS) != self.tenth.0 {
                let mj = b.q1_mj - self.tenth.1;
                self.worst_mj = self.worst_mj.max(mj);
                self.tenth = (b.t / (100 * MS), b.q1_mj);
                assert!(
                    mj < f64::from(P_LIMIT_MW / 10 + EARNED_MAX_UJ / 1000),
                    "{mj:.0} mJ in Q1 in 0.1 s"
                );
            }
        }
    }

    const SEEDS: std::ops::Range<u64> = 1..6;

    #[test]
    fn they_come_up_and_stay_in_the_band() {
        for seed in SEEDS {
            for (vf, bank, amps) in [
                (1.55, 528e-6, 0.933),
                (1.6, 660e-6, 0.77),
                (2.3, 792e-6, 0.65),
            ] {
                for pulse in [150, 490] {
                    let mut b = Bench::new(seed, pulse);
                    b.rig.board.string = Unit {
                        vf,
                        bank,
                        amps,
                        ..UNIT
                    };
                    b.run(5_000);
                    assert_eq!(b.status(), LedStatus::On, "{vf} {bank} {pulse}");
                    let before = *b.rig.lights.report();
                    b.rig.board.ends.clear();
                    b.run(5_000);
                    let r = *b.rig.lights.report();
                    let (pulses, unread) = (r.pulses - before.pulses, r.unread - before.unread);
                    assert!(pulses > 560, "{pulses} pulses in 5 s");
                    assert!(unread * 5 < pulses, "{unread} of {pulses} unread");
                    // LED_K at each pulse's end, V: the current is all there and Q1 cool.
                    let ends = &b.rig.board.ends;
                    assert!(
                        ends.iter().all(|k| (0.45..1.1).contains(k)),
                        "{vf} {bank} {pulse}: {ends:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_reading_never_comes_from_outside_its_pulse() {
        for seed in SEEDS {
            let mut b = Bench::new(seed, 200);
            // The interrupt that starts the conversion comes up to 0.2 ms late, one time in 4.
            b.rig.board.adc_late = 4;
            b.run(4_000);
            for _ in 0..4_000 {
                b.run(1);
                if b.status() == LedStatus::On && b.rig.lights.judged.is_some() {
                    let mv = b.rig.lights.report().in_pulse_mv;
                    // Between the pulses it is 6 V and more.
                    assert!(mv < 1500, "{mv} mV");
                }
            }
            assert_eq!(b.status(), LedStatus::On);
        }
    }

    /// Runs until it stops: at most `ms`.
    fn stops(b: &mut Bench, ms: u64) -> LedFault {
        for _ in 0..ms {
            b.run(1);
            if let LedStatus::Stopped(f) = b.status() {
                return f;
            }
        }
        panic!("{:?} after {ms} ms", b.status());
    }

    /// Breaks a board of each seed once its LEDs are on, and expects `fault` within `ms`; then that
    /// only the host brings them back.
    fn breaks(fault: LedFault, ms: u64, fail: fn(&mut Board), mend: fn(&mut Board)) {
        for seed in SEEDS {
            let mut b = Bench::new(seed, 300);
            b.run(5_000);
            assert_eq!(b.status(), LedStatus::On);
            fail(&mut b.rig.board);
            assert_eq!(stops(&mut b, ms), fault, "seed {seed}");
            mend(&mut b.rig.board);
            let pulses = b.rig.lights.report().pulses;
            b.run(2_000);
            assert_eq!(b.status(), LedStatus::Stopped(fault));
            assert_eq!(b.rig.lights.report().pulses, pulses);
            // Off and on between two looks is enough.
            b.host.offs += 1;
            b.run(5_000);
            assert_eq!(b.status(), LedStatus::On, "seed {seed}: {fault:?}");
        }
    }

    #[test]
    fn a_pulse_that_does_not_end_stops_them() {
        let (fail, mend) = (
            |b: &mut Board| b.pulse = 100_000,
            |b: &mut Board| {
                b.pulse = 12_000;
            },
        );
        // The first one it can time.
        breaks(LedFault::LongPulse, 60, fail, mend);
    }

    #[test]
    fn a_transistor_that_does_not_conduct_stops_them() {
        let (fail, mend) = (
            |b: &mut Board| b.sink_off = true,
            |b: &mut Board| {
                b.sink_off = false;
            },
        );
        breaks(LedFault::NoCurrent, 500, fail, mend);
    }

    #[test]
    fn an_adc_that_does_not_answer_stops_them() {
        let (fail, mend) = (
            |b: &mut Board| b.adc_dead = true,
            |b: &mut Board| {
                b.adc_dead = false;
            },
        );
        breaks(LedFault::NoReading, 1_100, fail, mend);
        let mut b = Bench::new(1, 300);
        b.rig.board.adc_dead = true;
        assert_eq!(stops(&mut b, 1_000), LedFault::NoReading);
        assert_eq!(b.rig.lights.report().pulses, 0);
    }

    #[test]
    fn a_chip_too_hot_or_not_measured_stops_them() {
        let mend = |b: &mut Board| b.chip_mc = Some(40_000);
        breaks(LedFault::Hot, 600, |b| b.chip_mc = Some(CHIP_MAX_MC), mend);
        breaks(LedFault::Hot, 600, |b| b.chip_mc = None, mend);
        let mut b = Bench::new(1, 300);
        b.rig.board.chip_mc = None;
        assert_eq!(stops(&mut b, 5), LedFault::Hot);
        assert!(!b.rig.board.boost_on());
    }

    #[test]
    fn a_boost_that_gives_out_stops_them() {
        // At once, bank and all; and only the boost.
        let mend = |b: &mut Board| b.string.full = 32.4;
        breaks(
            LedFault::NoSupply,
            60,
            |b| (b.string.full, b.rail) = (5.0, 5.0),
            mend,
        );
        breaks(LedFault::LowSupply, 3_000, |b| b.string.full = 5.0, mend);
    }

    #[test]
    fn a_wrong_string_stops_them() {
        // Open: no current, so LED_K stays at 0 to the top of the ramp.
        let mut b = Bench::new(1, 300);
        b.rig.board.open = true;
        assert_eq!(stops(&mut b, 5_000), LedFault::NoSupply);
        assert_eq!(b.rig.lights.report().pulses, 0);
        // Half of the LEDs shorted.
        let mut b = Bench::new(1, 300);
        b.rig.board.string.vf = 0.8;
        assert_eq!(stops(&mut b, 8_000), LedFault::Shorted);
        // More voltage than the boost has.
        let mut b = Bench::new(1, 300);
        b.rig.board.string.vf = 2.85;
        assert_eq!(stops(&mut b, 8_000), LedFault::LowSupply);
    }

    #[test]
    fn without_poe_nothing_lights_from_that_moment_on() {
        for seed in 1..60 {
            let mut b = Bench::new(seed, 490);
            b.run(3_000);
            assert_eq!(b.status(), LedStatus::On);
            // Anywhere in a frame, a pulse too.
            b.rig.board.pass(seed * 7919 % 333_333);
            b.rig.board.lose_poe();
            let lit = b.rig.board.lit_ticks;
            b.run(500);
            assert_eq!(b.rig.board.lit_ticks, lit, "seed {seed}");
            assert_eq!(b.status(), LedStatus::Waiting(LedWait::PowerLost));
            // PoE back, off and on: the board restarts first (FW-7).
            b.rig.board.poe = true;
            b.host.offs += 1;
            b.run(500);
            assert_eq!(b.rig.board.lit_ticks, lit);
        }
    }

    #[test]
    fn they_wait_for_what_they_need() {
        let mut b = Bench::new(3, 100);
        b.run(100);
        assert_eq!(b.status(), LedStatus::Waiting(LedWait::ShortExposure));
        b.pulse(300);
        b.triggering = false;
        b.run(100);
        assert_eq!(b.status(), LedStatus::Waiting(LedWait::NotTriggered));
        b.triggering = true;
        b.run(4_000);
        assert_eq!(b.status(), LedStatus::On);
        b.triggering = false;
        b.run(2);
        assert_eq!(b.status(), LedStatus::Waiting(LedWait::NotTriggered));
        b.triggering = true;
        // Back on at once: the bank is still charged, and Q1 pays for it within its limit.
        b.run(4_000);
        assert_eq!(b.status(), LedStatus::On);
        b.host.on = false;
        b.run(2);
        assert_eq!(b.status(), LedStatus::Off);
        let lit = b.rig.board.lit_ticks;
        b.run(200);
        assert_eq!(b.rig.board.lit_ticks, lit);
        let mut b = Bench::new(3, 300);
        b.rig.board.poe = false;
        b.run(100);
        assert_eq!(b.status(), LedStatus::Waiting(LedWait::Usb));
        assert_eq!(b.changes.len(), 1);
    }

    #[test]
    fn a_bank_left_too_high_costs_pulses_not_heat() {
        for seed in SEEDS {
            let mut b = Bench::new(seed, 490);
            b.rig.board.string = Unit {
                vf: 1.55,
                bank: 792e-6,
                amps: 0.933,
                ..UNIT
            };
            b.rig.board.rail = 32.0;
            b.run(20_000);
            assert_eq!(b.status(), LedStatus::On);
            assert!(b.rig.lights.report().left_out > 0);
            assert!(b.worst_mj > 25.0, "{} mJ: nothing was at stake", b.worst_mj);
            let k = *b.rig.board.ends.last().unwrap();
            assert!((0.45..1.1).contains(&k), "{k} V");
        }
    }

    #[test]
    fn the_dark_frames_are_dark_and_the_others_lit() {
        let mut b = Bench::new(2, 300);
        // One that is not taken leaves `LED_EN` high.
        b.rig.board.misses = 5;
        b.run(20_000);
        let on = b.changes.iter().find(|c| c.1 == LedStatus::On).unwrap().0;
        let period = 1e9 / 120.0 / 25.0;
        let (mut lit, mut unlit) = (0, 0);
        for &(at, light) in &b.rig.board.raised {
            let k = (at as f64 / period).round() as u64;
            if k % DARK_EVERY == DARK_EVERY - 1 {
                assert!(!light, "frame {k} is dark on every board");
            } else if at / MS > on + 20 {
                if light { lit += 1 } else { unlit += 1 }
            }
        }
        assert!(lit > 1500 && unlit * 50 < lit, "{lit} lit, {unlit} not");
    }
}
