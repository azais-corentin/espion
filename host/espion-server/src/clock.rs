//! Network time placed on the host's clock, to measure how long a frame takes from its
//! capture to its triangulation.
//!
//! Each frame says when it was captured in network time (`FrameSync::capture_ns`, the PTP
//! grandmaster's clock) and how long after it the board queued its datagram
//! (`DetectTiming::queued_us`); the host knows when the datagram arrived on its own clock.
//! Arrival minus the send time is the clocks' offset plus the datagram's transit. Over a
//! sliding window the smallest difference is the offset plus the smallest transit: the host's
//! clock is not the grandmaster's, so that smallest one-way transit stays unknown, and
//! latencies measured against this map are short by it (tens of µs on a quiet link). A window
//! of seconds follows the host clock's drift (ppm) while it keeps a quiet datagram in view.

use std::collections::VecDeque;

/// The map of network time onto host time.
#[derive(Debug, Clone)]
pub struct NetClock {
    window_ns: u64,
    /// (arrival, arrival − capture), the differences increasing: the window's minimum first.
    mins: VecDeque<(u64, i64)>,
}

impl NetClock {
    /// The minimum is taken over the last `window_ns` of arrivals.
    pub fn new(window_ns: u64) -> Self {
        Self {
            window_ns,
            mins: VecDeque::new(),
        }
    }

    /// A frame captured at network time `capture_ns` arrived at host time `arrival_ns`.
    pub fn sample(&mut self, arrival_ns: u64, capture_ns: u64) {
        let d = arrival_ns as i64 - capture_ns as i64;
        while self.mins.back().is_some_and(|&(_, b)| b >= d) {
            self.mins.pop_back();
        }
        self.mins.push_back((arrival_ns, d));
        while self
            .mins
            .front()
            .is_some_and(|&(a, _)| a + self.window_ns < arrival_ns)
        {
            self.mins.pop_front();
        }
    }

    /// Host time minus network time (plus the smallest transit), ns; `None` before a sample.
    pub fn offset_ns(&self) -> Option<i64> {
        self.mins.front().map(|&(_, d)| d)
    }

    /// Network time `t_ns` on the host's clock.
    pub fn host_ns(&self, t_ns: u64) -> Option<i64> {
        self.offset_ns().map(|o| t_ns as i64 + o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offset_is_the_windows_smallest_difference() {
        let mut c = NetClock::new(1_000);
        assert_eq!(c.offset_ns(), None);
        c.sample(100, 0); // 100
        c.sample(250, 200); // 50
        c.sample(400, 300); // 100
        assert_eq!(c.offset_ns(), Some(50));
        // 250 leaves the window after 1250.
        c.sample(1_260, 1_180); // 80
        assert_eq!(c.offset_ns(), Some(80));
        assert_eq!(c.host_ns(2_000), Some(2_080));
    }
}
