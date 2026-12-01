//! The counters' recent past: the pipeline counts from the start, the window shows what
//! happened over the last [`WINDOW`], so one old fault does not look like a fault now.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use espion_calib::Mac;
use espion_server::pipeline::BoardHealth;

use crate::worker::View;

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
    boards: Vec<(Mac, Rates)>,
    pipeline: PipelineRates,
}

#[derive(Default)]
pub struct History {
    samples: VecDeque<Sample>,
}

impl History {
    /// Samples the view's counters if it is time; starts over when they went back (a replay
    /// sought backwards).
    pub fn update(&mut self, view: &View, now: Instant) {
        let pipeline = PipelineRates::of(view);
        if self
            .samples
            .back()
            .is_some_and(|s| s.pipeline.frames > pipeline.frames)
        {
            self.samples.clear();
        }
        if self
            .samples
            .back()
            .is_some_and(|s| now.duration_since(s.at) < EVERY)
        {
            return;
        }
        self.samples.push_back(Sample {
            at: now,
            boards: view.boards.iter().map(|b| (b.mac, Rates::of(b))).collect(),
            pipeline,
        });
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|s| now.duration_since(s.at) >= WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// Seconds the rates cover (less than [`WINDOW`] at the start).
    pub fn span_s(&self) -> f64 {
        match (self.samples.front(), self.samples.back()) {
            (Some(a), Some(b)) => b.at.duration_since(a.at).as_secs_f64(),
            _ => 0.0,
        }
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
