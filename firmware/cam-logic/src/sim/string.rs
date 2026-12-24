//! The LEDs' supply for the tests: the boost, the bank, the string of 12 LEDs and the current sink
//! under it.

/// One unit.
#[derive(Clone, Copy, Debug)]
pub struct Unit {
    /// VF of one LED at 1 A.
    pub vf: f64,
    /// The bank, F.
    pub bank: f64,
    /// +32V at duty 1.
    pub full: f64,
    /// LED current set by the sink, A.
    pub amps: f64,
}

/// The sink's path when it is starved: RDS(on) hot, and R69.
const R_ON: f64 = 0.19;
const R69: f64 = 0.1;

impl Unit {
    /// The string's voltage at `i`.
    pub fn string(&self, i: f64) -> f64 {
        // 1.06 V at 35 uA and 1.58 V at 0.77 A on the boards measured (vf 1.6 here).
        12.0 * (self.vf + 0.040 * i.max(1e-6).ln() + 0.12 * (i - 1.0))
    }

    /// LED_K and the current with the sink on, at a rail of `v`.
    pub fn sink(&self, v: f64) -> (f64, f64) {
        let k = v - self.string(self.amps);
        if k >= self.amps * (R_ON + R69) {
            return (k, self.amps);
        }
        let (mut lo, mut hi) = (0.0, self.amps);
        for _ in 0..40 {
            let i = (lo + hi) / 2.0;
            if v - self.string(i) > i * (R_ON + R69) {
                lo = i;
            } else {
                hi = i;
            }
        }
        (lo * (R_ON + R69), lo)
    }

    /// The rail `v` after `dt` seconds (10 µs or less) with the boost at `duty` of 800, `load` drawn
    /// from it. The boost only sources, up to its current limit.
    pub fn step(&self, v: f64, duty: u16, load: f64, dt: f64) -> f64 {
        let target = self.full * f64::from(duty) / 800.0;
        // 300 Hz crossover on the bank; 0.96 A switch limit, eta 0.8, 5 V in.
        let source = ((target - v) * self.bank * 1885.0).clamp(0.0, 3.4 / v);
        v + (source - load) * dt / self.bank
    }
}
