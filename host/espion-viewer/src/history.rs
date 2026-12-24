//! The counters' recent past: the pipeline counts from the start, the window shows what
//! happened over the last [`WINDOW`], so one old fault does not look like a fault now.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use espion_calib::Mac;
use espion_server::pipeline::BoardHealth;

use crate::worker::{Mode, View};

/// How far back the rates look.
pub const WINDOW: Duration = Duration::from_secs(10);
/// How often the counters are sampled.
const EVERY: Duration = Duration::from_millis(500);

/// A board's counters, or their change over the window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rates {
    pub frames: u64,
    pub lost: u64,
    pub late: u64,
    pub unlocked: u64,
    pub dark: u64,
    pub unsynced: u64,
    pub masked: u64,
    pub size_mismatch: u64,
}

impl Rates {
    fn of(b: &BoardHealth) -> Self {
        Self {
            frames: b.frames,
            lost: b.lost,
            late: b.late,
            unlocked: b.unlocked,
            dark: b.dark,
            unsynced: b.unsynced,
            masked: b.masked,
            size_mismatch: b.size_mismatch,
        }
    }

    fn since(&self, old: &Self) -> Self {
        Self {
            frames: self.frames.saturating_sub(old.frames),
            lost: self.lost.saturating_sub(old.lost),
            late: self.late.saturating_sub(old.late),
            unlocked: self.unlocked.saturating_sub(old.unlocked),
            dark: self.dark.saturating_sub(old.dark),
            unsynced: self.unsynced.saturating_sub(old.unsynced),
            masked: self.masked.saturating_sub(old.masked),
            size_mismatch: self.size_mismatch.saturating_sub(old.size_mismatch),
        }
    }
}

/// The pipeline's own counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PipelineRates {
    pub frames: u64,
    pub complete: u64,
    pub incomplete: u64,
    pub late: u64,
    pub duplicate: u64,
    pub unknown: u64,
    pub malformed: u64,
}

impl PipelineRates {
    fn of(v: &View) -> Self {
        let g = v.health.group;
        Self {
            frames: v.frames,
            complete: g.complete,
            incomplete: g.incomplete,
            late: g.late,
            duplicate: g.duplicate,
            unknown: v.health.unknown,
            malformed: v.health.malformed,
        }
    }

    fn since(&self, o: &Self) -> Self {
        Self {
            frames: self.frames.saturating_sub(o.frames),
            complete: self.complete.saturating_sub(o.complete),
            incomplete: self.incomplete.saturating_sub(o.incomplete),
            late: self.late.saturating_sub(o.late),
            duplicate: self.duplicate.saturating_sub(o.duplicate),
            unknown: self.unknown.saturating_sub(o.unknown),
            malformed: self.malformed.saturating_sub(o.malformed),
        }
    }
}

struct Sample {
    at: Instant,
    /// The newest frame's time then, ns.
    t_ns: Option<u64>,
    boards: Vec<(Mac, Rates)>,
    pipeline: PipelineRates,
}

#[derive(Default)]
pub struct History {
    samples: VecDeque<Sample>,
}

impl History {
    /// Samples the view's counters if it is time; starts over when they went back (a replay
    /// sought backwards). The window is in frame time, so a paused replay keeps its rates; live
    /// boards whose frames are not grouped (no locked clock) are counted in real time.
    pub fn update(&mut self, view: &View, now: Instant) {
        let pipeline = PipelineRates::of(view);
        let t_ns = view.frame.as_ref().map(|f| f.t_ns);
        if self.samples.back().is_some_and(|s| {
            s.pipeline.frames > pipeline.frames || s.t_ns.zip(t_ns).is_some_and(|(a, b)| a > b)
        }) {
            self.samples.clear();
        }
        // The first frame set: from real time to frame time.
        if t_ns.is_some() && self.samples.back().is_some_and(|s| s.t_ns.is_none()) {
            self.samples.clear();
        }
        // A replay has nothing to measure before its first frame.
        if t_ns.is_none() && !matches!(view.mode, Mode::Live { .. })
            || self.samples.back().is_some_and(|s| {
                now.duration_since(s.at) < EVERY || t_ns.is_some() && s.t_ns == t_ns
            })
        {
            return;
        }
        self.samples.push_back(Sample {
            at: now,
            t_ns,
            boards: view.boards.iter().map(|b| (b.mac, Rates::of(b))).collect(),
            pipeline,
        });
        let window = WINDOW.as_nanos() as u64;
        while self.samples.len() > 2
            && self.samples.get(1).is_some_and(|s| match s.t_ns.zip(t_ns) {
                Some((a, b)) => b.saturating_sub(a) >= window,
                None => now.duration_since(s.at) >= WINDOW,
            })
        {
            self.samples.pop_front();
        }
    }

    /// Seconds of frame time the rates cover, up to the newest frame (less than [`WINDOW`]
    /// at the start, or after a seek).
    pub fn span_s(&self, view: &View) -> f64 {
        match (
            self.samples.front().and_then(|s| s.t_ns),
            view.frame.as_ref().map(|f| f.t_ns),
        ) {
            (Some(a), Some(b)) => b.saturating_sub(a) as f64 * 1e-9,
            // Live, in real time.
            (None, None) => self
                .samples
                .front()
                .map_or(0.0, |a| a.at.elapsed().as_secs_f64()),
            _ => 0.0,
        }
    }

    /// The window is full: the rates cover [`WINDOW`].
    pub fn full(&self, view: &View) -> bool {
        self.span_s(view) >= WINDOW.as_secs_f64() - EVERY.as_secs_f64()
    }

    /// The board's counters' change over the window, from its current counters.
    pub fn board(&self, b: &BoardHealth) -> Option<Rates> {
        let first = self.samples.front()?;
        let old = first
            .boards
            .iter()
            .find(|(m, _)| *m == b.mac)
            .map_or_else(Rates::default, |(_, r)| *r);
        Some(Rates::of(b).since(&old))
    }

    /// The pipeline's counters' change over the window.
    pub fn pipeline(&self, view: &View) -> Option<PipelineRates> {
        let first = self.samples.front()?;
        Some(PipelineRates::of(view).since(&first.pipeline))
    }
}
