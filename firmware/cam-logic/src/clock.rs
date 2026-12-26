//! The second core's cycle counter on the board's own time.
//!
//! Core 1 times the frames with its cycle counter, which only it can read; it stores the count at
//! every turn of its loop. A reading is therefore late, by nothing worth noting or by all of what core
//! 1 is doing, and one taken as the present puts the frame's capture as much too late. But the counter
//! runs from the crystal the board's time runs from, so the two never drift apart: the reading that
//! was least late in the last seconds gives the counter at any time.

/// How long the least late reading is looked for. The last one found stays in use for as long again.
const WINDOW_US: u64 = 1_000_000;

/// Core 1's cycle counter, foretold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    /// The counter's cycles per microsecond.
    mhz: u32,
    /// The board's time in cycles less the counter (both modulo 2^32): the least seen since `since`,
    /// and in the window before.
    least: Option<u32>,
    before: Option<u32>,
    since: u64,
}

impl Clock {
    /// Nothing read yet from a counter of `mhz` cycles per microsecond.
    pub const fn new(mhz: u32) -> Self {
        Self {
            mhz,
            least: None,
            before: None,
            since: 0,
        }
    }

    /// The board's time `us` in cycles, modulo 2^32.
    const fn cycles(&self, us: u64) -> u32 {
        (us as u32).wrapping_mul(self.mhz)
    }

    /// The counter was read as `cycles`, and after that the board's time as `now_us`.
    pub fn read(&mut self, cycles: u32, now_us: u64) {
        if now_us.saturating_sub(self.since) >= WINDOW_US {
            (self.before, self.least, self.since) = (self.least, None, now_us);
        }
        let ahead = self.cycles(now_us).wrapping_sub(cycles);
        self.least = Some(self.least.map_or(ahead, |l| lesser(l, ahead)));
    }

    /// The board's time when the counter was at `cycles`, no later than `now_us` and at most 2^31
    /// cycles before it (5 s at 400 MHz). `now_us` before the first reading.
    pub fn time_of(&self, cycles: u32, now_us: u64) -> u64 {
        let ahead = match (self.least, self.before) {
            (Some(a), Some(b)) => lesser(a, b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => return now_us,
        };
        let age = self.cycles(now_us).wrapping_sub(ahead).wrapping_sub(cycles) as i32;
        now_us - u64::from(age.max(0) as u32 / self.mhz.max(1)).min(now_us)
    }
}

/// The lesser of two differences less than 2^31 apart.
const fn lesser(a: u32, b: u32) -> u32 {
    if (b.wrapping_sub(a) as i32) < 0 { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MHZ: u32 = 400;

    /// The counter at `us`: started before the board's time was 0, and past its wraps.
    fn counter(us: u64) -> u32 {
        (us * u64::from(MHZ) + 3_987_654_321) as u32
    }

    #[test]
    fn a_busy_core_does_not_move_the_times() {
        // As on 78:74 on 2026-12-25: readings up to 9 ms late, after which two frames were given
        // the same place on the rig's timeline.
        let mut c = Clock::new(MHZ);
        for ms in 0..60_000u64 {
            let now = ms * 1000 + 17;
            let late = if ms % 7 == 0 { 10 } else { ms * 37 % 9000 };
            c.read(counter(now.saturating_sub(late)), now);
            if ms > 10 {
                for age in [0, 700, 8_333, 20_000] {
                    let then = (now - age.min(now)).max(1);
                    let got = c.time_of(counter(then), now);
                    assert!(got.abs_diff(then) <= 11, "at {now}: {got} for {then}");
                }
            }
        }
    }

    #[test]
    fn a_counter_that_starts_again_is_followed() {
        // Core 1 restarted: its counter jumped back, which makes every reading look late.
        let mut c = Clock::new(MHZ);
        for ms in 0..3000u64 {
            c.read(counter(ms * 1000), ms * 1000);
        }
        for ms in 3000..6000u64 {
            c.read(counter(ms * 1000 - 700_000), ms * 1000);
        }
        let now = 6_000_000;
        assert_eq!(c.time_of(counter(now - 700_000 - 5000), now), now - 5000);
    }

    #[test]
    fn it_is_never_in_the_future_and_answers_before_the_first_reading() {
        let mut c = Clock::new(MHZ);
        assert_eq!(c.time_of(5, 1000), 1000);
        c.read(counter(1000), 1000);
        // A block's end may be put a little after the last look.
        assert_eq!(c.time_of(counter(1003), 1000), 1000);
    }
}
