//! Seeded, stateless randomness: every random number of the simulation is a hash of the seed,
//! a stream tag and the indices it belongs to (board, frame, marker...). So any one of them is
//! the same whatever was computed before it, and a run is a pure function of its
//! configuration.

/// splitmix64's finalizer: a bijective mix of 64 bits.
pub const fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The hash of `seed` and `parts`, in order.
pub fn key(seed: u64, parts: &[u64]) -> u64 {
    parts.iter().fold(mix(seed), |h, &p| mix(h ^ p))
}

/// A uniform number in `[0, 1)` from hash `h`.
pub fn unit(h: u64) -> f64 {
    (h >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
}

/// A uniform number in `[lo, hi)` from hash `h`.
pub fn uniform(h: u64, lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) * unit(h)
}

/// A standard normal number from hash `h` (Box-Muller on two numbers derived from it).
pub fn gauss(h: u64) -> f64 {
    let u1 = unit(mix(h ^ 0x51_7CC1_B727_220A)).max(f64::MIN_POSITIVE);
    let u2 = unit(mix(h ^ 0x2545_F491_4F6C_DD1D));
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

/// A Bernoulli draw: `true` with probability `p`.
pub fn chance(h: u64, p: f64) -> bool {
    unit(h) < p
}

/// Stream tags: one per use, so two uses of the same indices draw different numbers.
pub mod tag {
    pub const LENS: u64 = 1;
    pub const POSE: u64 = 2;
    pub const MAC: u64 = 3;
    pub const ACCEL: u64 = 4;
    pub const ACCEL_NOISE: u64 = 5;
    pub const BUMP: u64 = 6;
    pub const MARKER_PATH: u64 = 7;
    pub const WAND_PATH: u64 = 8;
    pub const OCCLUDER_PATH: u64 = 9;
    pub const CENTRE_NOISE: u64 = 10;
    pub const AMBIENT: u64 = 11;
    pub const FLICKER: u64 = 12;
    pub const LOSS: u64 = 13;
    pub const LATE: u64 = 14;
    pub const LATENCY: u64 = 15;
    pub const BOARD: u64 = 16;
    pub const PTP_JITTER: u64 = 17;
    pub const PTP_WANDER: u64 = 18;
    pub const PTP_RATE: u64 = 19;
    pub const PTP_MEASURE: u64 = 20;
    pub const PIXELS: u64 = 21;
    pub const DETECT_TIME: u64 = 22;
    pub const HOST: u64 = 23;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_have_their_distributions() {
        let n = 200_000u64;
        let (mut s, mut s2, mut u) = (0.0, 0.0, 0.0);
        for i in 0..n {
            let g = gauss(key(7, &[tag::CENTRE_NOISE, i]));
            s += g;
            s2 += g * g;
            u += unit(key(7, &[tag::LOSS, i]));
        }
        let n = n as f64;
        assert!((s / n).abs() < 0.01, "mean {}", s / n);
        assert!((s2 / n - 1.0).abs() < 0.01, "variance {}", s2 / n);
        assert!((u / n - 0.5).abs() < 0.005, "uniform mean {}", u / n);
    }

    #[test]
    fn keys_depend_on_every_part_and_its_place() {
        assert_ne!(key(1, &[2, 3]), key(1, &[3, 2]));
        assert_ne!(key(1, &[2, 3]), key(2, &[2, 3]));
        assert_eq!(key(1, &[2, 3]), key(1, &[2, 3]));
    }
}
