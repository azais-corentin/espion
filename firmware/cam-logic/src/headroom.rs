//! The headroom loop (FW-22): the `BST_EN` duty that leaves Q1 only the voltage it needs to
//! hold the LED current, from `LED_K` at the end of each lit pulse.
//!
//! It works up from below: the boost ramps to [`START_MV`], a few volts short of what the
//! string takes at the pulse current, and the first pulses raise it into the band. Q1 is
//! starved until then (the LEDs are dim), never hot. One step up is smaller than the band, so it
//! cannot jump over it. The boost cannot sink current: only the pulses lower +32V, each by more
//! than one tick, so one tick down per pulse is never ahead of the rail.
//!
//! The tests run it with a model of the boost, the bank and the string.

/// V(`LED_K`) at the end of a pulse, in mV (FW-22).
const BAND_MV: core::ops::RangeInclusive<u32> = 600..=900;
/// Where a step up aims: the middle of the band.
const AIM_MV: u32 = 750;
/// +32V per duty tick: 1.229 V × (1 + R65/R66) / 800, nominal.
const MV_PER_TICK: u32 = 41;
/// The largest step up: with +5 % on [`MV_PER_TICK`] still under the band's width.
const RAISE_MAX: u16 = 6;
/// The lowest duty (D_min), below any string's need.
pub const DUTY_MIN: u16 = 320;
/// Duty 1.
pub const DUTY_MAX: u16 = 800;
/// The between-pulse `LED_K` that ends the power-up ramp: twice FW-22's sink-off threshold, so
/// the first pulse can be judged, and less than `LED_K` falls in a pulse (about 6 V on the
/// second board), so that pulse starts below the band.
pub const START_MV: u32 = 3000;
/// Readings above the band at [`DUTY_MIN`] before it is a fault: what the shortest pulses
/// need to bring a bank down that was left charged at full scale.
const HIGH_AT_MIN: u16 = 250;
/// Readings below the band at [`DUTY_MAX`] before it is a fault.
const LOW_AT_MAX: u16 = 8;

/// Why the loop gives up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// `LED_K` stays under the band at duty 1: the string needs more.
    LowSupply,
    /// `LED_K` stays over the band at the lowest duty: a shorted LED.
    Shorted,
}

/// Whether `end_mv` is inside the band.
pub fn in_band(end_mv: u32) -> bool {
    BAND_MV.contains(&end_mv)
}

/// The loop's fault counters; the duty is the boost's.
#[derive(Default)]
pub struct Headroom {
    high_at_min: u16,
    low_at_max: u16,
}

impl Headroom {
    /// Nothing counted yet.
    pub const fn new() -> Self {
        Self {
            high_at_min: 0,
            low_at_max: 0,
        }
    }

    /// The duty for the next pulse after one at `duty` that ended with `end_mv` on `LED_K`.
    pub fn next(&mut self, duty: u16, end_mv: u32) -> Result<u16, Fault> {
        let (low, high) = (end_mv < *BAND_MV.start(), end_mv > *BAND_MV.end());
        self.low_at_max = if low && duty >= DUTY_MAX {
            self.low_at_max + 1
        } else {
            0
        };
        self.high_at_min = if high && duty <= DUTY_MIN {
            self.high_at_min + 1
        } else {
            0
        };
        if self.low_at_max >= LOW_AT_MAX {
            return Err(Fault::LowSupply);
        }
        if self.high_at_min >= HIGH_AT_MIN {
            return Err(Fault::Shorted);
        }
        let next = if low {
            let ticks = (AIM_MV - end_mv) / MV_PER_TICK;
            duty + RAISE_MAX.min(ticks as u16)
        } else if high {
            duty.saturating_sub(1)
        } else {
            duty
        };
        Ok(next.clamp(DUTY_MIN, DUTY_MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::string::Unit;

    /// How a unit is pulsed.
    #[derive(Clone, Copy, Debug)]
    struct Pulsed {
        unit: Unit,
        pulse: f64,
        fps: f64,
    }

    impl Pulsed {
        /// `t` seconds.
        fn run(&self, v: &mut f64, duty: u16, load: impl Fn(f64) -> f64, t: f64) {
            const DT: f64 = 10e-6;
            for _ in 0..(t / DT).round() as u32 {
                *v = self.unit.step(*v, duty, load(*v), DT);
            }
        }

        /// One frame at `duty`. Returns the end-of-pulse LED_K in mV and the current there.
        fn frame(&self, v: &mut f64, duty: u16) -> (f64, f64) {
            self.run(v, duty, |v| self.unit.sink(v).1, self.pulse);
            let (k, i) = self.unit.sink(*v);
            (k * 1000.0, i)
        }

        fn rest(&self, v: &mut f64, duty: u16) {
            self.run(v, duty, |_| 60e-6, 1.0 / self.fps - self.pulse);
        }

        /// The rail and duty at which the power-up ramp ends.
        fn power_up(&self) -> (f64, u16) {
            let v = f64::from(START_MV) / 1000.0 + self.unit.string(3e-5);
            let duty = ((v / self.unit.full * 800.0).ceil() as u16).max(DUTY_MIN);
            (self.unit.full * f64::from(duty) / 800.0, duty)
        }
    }

    fn corners() -> impl Iterator<Item = Pulsed> {
        let mut all = Vec::new();
        for vf in [1.55, 1.6, 1.95, 2.4] {
            for bank in [528e-6, 660e-6, 792e-6] {
                for full in [31.2, 32.4, 33.9] {
                    for amps in [0.65, 0.77, 0.933] {
                        for (pulse, fps) in [
                            (100e-6, 120.0),
                            (500e-6, 120.0),
                            (500e-6, 30.0),
                            (250e-6, 10.0),
                        ] {
                            all.push(Pulsed {
                                unit: Unit {
                                    vf,
                                    bank,
                                    full,
                                    amps,
                                },
                                pulse,
                                fps,
                            });
                        }
                    }
                }
            }
        }
        all.into_iter()
    }

    /// The ADC's error at LED_K, mV: noise of one conversion, alternating through its range.
    fn noise(n: u32) -> f64 {
        [0.0, 55.0, -55.0, 30.0, -20.0, -55.0, 55.0][n as usize % 7]
    }

    #[test]
    fn comes_up_from_below_into_the_band_on_every_unit() {
        for u in corners() {
            let (mut v, mut duty) = u.power_up();
            let mut h = Headroom::new();
            let mut settled = None;
            for n in 0..150 {
                let (k, i) = u.frame(&mut v, duty);
                assert!(k < 900.0, "{u:?}: pulse {n} at {k:.0} mV");
                if k >= 500.0 && settled.is_none() {
                    settled = Some(n);
                }
                if settled.is_some_and(|s| n > s + 5) {
                    assert!(
                        (500.0..1000.0).contains(&k),
                        "{u:?}: pulse {n} at {k:.0} mV"
                    );
                    assert!(i > 0.999 * u.unit.amps, "{u:?}: pulse {n} at {i:.3} A");
                }
                duty = h.next(duty, (k + noise(n)).max(0.0) as u32).unwrap();
                u.rest(&mut v, duty);
            }
            let s = settled.unwrap_or_else(|| panic!("{u:?} never settled"));
            assert!(s < 60, "{u:?}: {s} pulses to the band");
        }
    }

    #[test]
    fn follows_a_warming_string() {
        // 1.5 V less over the string in 10 s, then back.
        let mut u = Pulsed {
            unit: Unit {
                vf: 1.95,
                bank: 660e-6,
                full: 32.4,
                amps: 0.77,
            },
            pulse: 500e-6,
            fps: 120.0,
        };
        let (mut v, mut duty) = u.power_up();
        let mut h = Headroom::new();
        for n in 0..2460u32 {
            if n >= 60 {
                u.unit.vf += if n < 1260 { -0.125 } else { 0.125 } / 1200.0;
                let (k, _) = u.frame(&mut v.clone(), duty);
                assert!((480.0..1020.0).contains(&k), "pulse {n}: {k:.0} mV");
            }
            let (k, _) = u.frame(&mut v, duty);
            duty = h.next(duty, (k + noise(n)).max(0.0) as u32).unwrap();
            u.rest(&mut v, duty);
        }
    }

    #[test]
    fn brings_a_charged_bank_down_without_starving_the_leds() {
        for pulse in [100e-6, 500e-6] {
            let u = Pulsed {
                unit: Unit {
                    vf: 1.6,
                    bank: 792e-6,
                    full: 32.4,
                    amps: 0.65,
                },
                pulse,
                fps: 120.0,
            };
            let (mut v, mut duty) = (27.5, 680);
            let mut h = Headroom::new();
            for n in 0..400 {
                let (k, _) = u.frame(&mut v, duty);
                assert!(k > 500.0, "pulse {n}: {k:.0} mV");
                duty = h.next(duty, (k + noise(n)).max(0.0) as u32).unwrap();
                u.rest(&mut v, duty);
            }
            let (k, _) = u.frame(&mut v, duty);
            assert!(k < 1000.0, "{k:.0} mV after 400 pulses");
        }
    }

    #[test]
    fn faults_at_the_ends_of_the_range() {
        let mut h = Headroom::new();
        for _ in 1..LOW_AT_MAX {
            assert_eq!(h.next(DUTY_MAX, 100), Ok(DUTY_MAX));
        }
        assert!(h.next(DUTY_MAX, 100).is_err());
        let mut h = Headroom::new();
        for _ in 1..HIGH_AT_MIN {
            assert_eq!(h.next(DUTY_MIN, 5000), Ok(DUTY_MIN));
        }
        assert!(h.next(DUTY_MIN, 5000).is_err());
        // One good reading clears the count.
        let mut h = Headroom::new();
        for _ in 0..3 * LOW_AT_MAX {
            assert!(h.next(DUTY_MAX, 100).is_ok());
            assert!(h.next(DUTY_MAX, 700).is_ok());
        }
    }
}
