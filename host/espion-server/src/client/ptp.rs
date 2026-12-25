//! The board's PTP state over its last states ([`State::ptp`], one per answered request, so
//! one per poll at rest): the offset from the master and the PPS capture spacing, which one
//! state alone shows only as its last value. The client feeds it, a window shows
//! its [`PtpSummary`].

use espion_proto::cam::PtpState;

/// States the summary covers: 30 s of polls ([`POLL_INTERVAL`](super::POLL_INTERVAL), 250 ms).
pub const PTP_STATES: usize = 120;

/// The offset from the master over the states that carried one.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OffsetStats {
    /// States with an offset.
    pub count: usize,
    /// Smallest offset, ns.
    pub min_ns: i64,
    /// Largest offset, ns.
    pub max_ns: i64,
    /// Mean offset, ns.
    pub mean_ns: f64,
}

/// The PTP figures of the last [`PTP_STATES`] states.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PtpSummary {
    /// States held (at most [`PTP_STATES`]).
    pub states: usize,
    /// The offsets; `None` when no state held carried one.
    pub offset: Option<OffsetStats>,
    /// Shortest and longest PPS capture spacing of the states held, timer ticks; `None` when
    /// no state held carried one.
    pub spacing_ticks: Option<(u32, u32)>,
}

/// What one state adds.
#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    offset_ns: Option<i64>,
    spacing_ticks: Option<(u32, u32)>,
}

/// The last [`PTP_STATES`] states' figures. Starts over when the board runs no PTP or
/// restarted (its uptime went back).
#[derive(Debug, Clone)]
pub struct PtpHistory {
    samples: [Sample; PTP_STATES],
    /// Samples held.
    len: usize,
    /// Where the next one goes.
    next: usize,
    /// Uptime of the last state taken, µs.
    uptime_us: u64,
}

impl Default for PtpHistory {
    fn default() -> Self {
        Self {
            samples: [Sample::default(); PTP_STATES],
            len: 0,
            next: 0,
            uptime_us: 0,
        }
    }
}

impl PtpHistory {
    /// Takes one state's figures: its `uptime_us` and its `ptp`.
    pub fn push(&mut self, uptime_us: u64, ptp: Option<&PtpState>) {
        if uptime_us < self.uptime_us {
            self.clear();
        }
        self.uptime_us = uptime_us;
        let Some(ptp) = ptp else {
            self.clear();
            return;
        };
        let spacing_ticks = ptp
            .pps
            .filter(|p| p.spacing_max_ticks != 0)
            .map(|p| (p.spacing_min_ticks, p.spacing_max_ticks));
        self.samples[self.next] = Sample {
            offset_ns: ptp.offset_ns,
            spacing_ticks,
        };
        self.next = (self.next + 1) % PTP_STATES;
        self.len = (self.len + 1).min(PTP_STATES);
    }

    fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
    }

    /// The figures of the states held.
    pub fn summary(&self) -> PtpSummary {
        let start = (self.next + PTP_STATES - self.len) % PTP_STATES;
        let held = (0..self.len).map(|i| &self.samples[(start + i) % PTP_STATES]);
        let mut offset: Option<OffsetStats> = None;
        let mut sum = 0i128;
        let mut spacing_ticks: Option<(u32, u32)> = None;
        for s in held {
            if let Some(o) = s.offset_ns {
                sum += i128::from(o);
                let st = offset.get_or_insert(OffsetStats {
                    count: 0,
                    min_ns: o,
                    max_ns: o,
                    mean_ns: 0.0,
                });
                st.count += 1;
                st.min_ns = st.min_ns.min(o);
                st.max_ns = st.max_ns.max(o);
            }
            if let Some((lo, hi)) = s.spacing_ticks {
                let sp = spacing_ticks.get_or_insert((lo, hi));
                *sp = (sp.0.min(lo), sp.1.max(hi));
            }
        }
        if let Some(st) = &mut offset {
            st.mean_ns = sum as f64 / st.count as f64;
        }
        PtpSummary {
            states: self.len,
            offset,
            spacing_ticks,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use espion_sim::board;

    fn ptp(offset_ns: Option<i64>) -> PtpState {
        PtpState {
            offset_ns,
            ..board::ptp_state(Duration::from_secs(10), &mut 0)
        }
    }

    #[test]
    fn keeps_the_last_states_and_starts_over_at_a_restart() {
        let mut h = PtpHistory::default();
        // One more than held: the first (an outlier) falls out.
        h.push(1, Some(&ptp(Some(1_000_000))));
        for i in 0..PTP_STATES as u64 {
            let o = if i % 2 == 0 { -30 } else { 31 };
            h.push(2 + i, Some(&ptp(Some(o))));
        }
        let s = h.summary();
        assert_eq!(s.states, PTP_STATES);
        let o = s.offset.expect("offsets");
        assert_eq!((o.count, o.min_ns, o.max_ns), (PTP_STATES, -30, 31));
        assert!((o.mean_ns - 0.5).abs() < 1e-9, "{}", o.mean_ns);

        // A state without an offset counts, adds none.
        h.push(1_000, Some(&ptp(None)));
        assert_eq!(h.summary().offset.expect("offsets").count, PTP_STATES - 1);

        // The board restarted.
        h.push(5, Some(&ptp(Some(7))));
        let s = h.summary();
        assert_eq!(s.states, 1);
        assert_eq!(s.offset.map(|o| (o.min_ns, o.max_ns)), Some((7, 7)));
    }
}
