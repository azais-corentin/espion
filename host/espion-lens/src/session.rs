//! One camera's measurement: frames in, progress and lens out. No threads, no clock: the caller
//! says when a frame was taken and runs the solves ([`Session::work`]) beside the video.

use nalgebra::Isometry3;

use crate::{
    board::Board,
    detect::Corner,
    keep::{CORNERS_MIN, Kept, View, spread},
    lens::{Apart, Lens, MAX_TERMS},
    progress::{Hint, Progress},
    solve::{self, Fit, Screen, Sight},
};

/// The focal length to start from, pixels at 1280 x 800 (the first lens measured).
const START_F: f64 = 979.0;
/// Radial terms while the frames come in; the end chooses.
const TERMS: usize = 4;
/// Fewest frames for a first fit, and new ones for the next.
const FIRST: usize = 8;
const NEXT: usize = 4;
/// Fewest frames for the halves to say something, and so for an end.
const HALVES: usize = 40;
/// Most movement during an exposure, pixels.
const BLUR: f64 = 0.8;
/// Frames in a row that must be blurred for the movement to be too fast, or sharp for it not to
/// be any more: a jerk is no reason to say so.
const FAST_FRAMES: i32 = 6;
/// The board is out of the picture when it was not seen for this long, µs: a frame exposed for the
/// dark edges may not show it.
const GONE_US: u64 = 1_000_000;
/// Corners used to follow the camera's pose.
const FOLLOWED: usize = 80;
/// Fewest radial terms worth trying, and by how much a further term must lower the error.
const TERMS_MIN: usize = 3;
const TERM_GAIN: f64 = 0.98;

/// What a frame showed.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub corners: Vec<Corner>,
    pub view: Option<View>,
    /// Movement during the exposure, pixels.
    pub blur: Option<f64>,
    pub kept: bool,
}

/// The frames of a solve, and where it starts.
#[derive(Debug, Clone)]
pub struct Work {
    fitted: Vec<Vec<Sight>>,
    left_out: Vec<Vec<Sight>>,
    lens: Lens,
    screen: Screen,
}

/// What a solve found.
#[derive(Debug, Clone, PartialEq)]
pub struct Solved {
    pub lens: Lens,
    pub screen: Screen,
    /// The error on the frames left out, pixels.
    pub error: Option<f64>,
    /// How far apart the lenses of two halves of the frames are.
    pub halves: Option<Apart>,
}

/// The lens at the end.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub lens: Lens,
    /// Radial terms used.
    pub terms: usize,
    /// The error on the frames left out with 3, 4 and 5 terms, pixels.
    pub errors: [f64; MAX_TERMS + 1 - TERMS_MIN],
    pub halves: Option<Apart>,
    /// How far the best lens of three terms (`espion-calib`'s model) is from this one.
    pub three_terms: Option<Apart>,
    pub frames: usize,
    pub left_out: usize,
}

impl Outcome {
    /// The error on the frames left out with the terms used, pixels.
    pub fn error(&self) -> f64 {
        self.errors[self.terms - TERMS_MIN]
    }
}

pub struct Session {
    board: Board,
    kept: Kept,
    progress: Progress,
    lens: Lens,
    screen: Screen,
    solved: Option<Solved>,
    /// Frames kept when the last solve was given out.
    asked: usize,
    last: Option<(u64, Vec<Corner>)>,
    pose: Option<Isometry3<f64>>,
    /// The last view of the board, and when.
    view: Option<(u64, View)>,
    hint: Hint,
    /// Blurred frames less sharp ones, 0..=[`FAST_FRAMES`]; and whether the movement is too fast.
    blurred: i32,
    fast: bool,
}

impl Session {
    /// A measurement of a camera sending frames of `width` x `height` pixels.
    pub fn new(board: Board, width: u16, height: u16) -> Self {
        let f = START_F * f64::from(width) / 1280.0;
        Self {
            board,
            kept: Kept::default(),
            progress: Progress::default(),
            lens: Lens::pinhole(width, height, f),
            screen: Screen::default(),
            solved: None,
            asked: 0,
            last: None,
            pose: None,
            view: None,
            hint: Hint::ShowBoard,
            blurred: 0,
            fast: false,
        }
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    pub fn solved(&self) -> Option<&Solved> {
        self.solved.as_ref()
    }

    /// What to do next, as of the last frame.
    pub fn hint(&self) -> Hint {
        self.hint
    }

    /// Frames kept, to fit and to check.
    pub fn frames(&self) -> (usize, usize) {
        (self.kept.fitted.len(), self.kept.left_out.len())
    }

    /// Takes the corners of the frame taken at `at_us` (the camera's clock) with an exposure of
    /// `exposure_us`.
    pub fn frame(&mut self, at_us: u64, exposure_us: f64, corners: Vec<Corner>) -> Seen {
        let blur = self
            .last
            .as_ref()
            .and_then(|(t, before)| speed(*t, before, at_us, &corners))
            .map(|v| v * exposure_us);
        let sight = |c: &Corner| Sight {
            screen: self.board.corner(c.id.0, c.id.1),
            pixel: c.pixel,
        };
        let pose = (corners.len() >= CORNERS_MIN)
            .then(|| {
                let step = corners.len().div_ceil(FOLLOWED);
                let some: Vec<Sight> = corners.iter().step_by(step).map(sight).collect();
                let at = |start| solve::locate(&self.lens, &self.screen, &some, start);
                at(self.pose).filter(|p| p.1 < 3.0).or_else(|| at(None))
            })
            .flatten()
            .map(|p| p.0);
        let view = pose.as_ref().map(View::of);
        // The first frame after a gap has no speed: its sharpness is not known.
        let sharp = blur.is_some_and(|b| b <= BLUR);
        let kept = match view {
            Some(v) if sharp => self.kept.offer(v, || {
                spread(&self.lens, &corners).iter().map(sight).collect()
            }),
            _ => false,
        };
        if kept {
            self.progress.kept(&self.kept, &self.lens);
        }
        self.pose = pose.or(self.pose);
        if let Some(v) = view {
            self.view = Some((at_us, v));
        } else if self
            .view
            .is_some_and(|(t, _)| at_us.saturating_sub(t) > GONE_US)
        {
            self.view = None;
        }
        if let Some(b) = blur {
            let step = if b > BLUR { 1 } else { -1 };
            self.blurred = (self.blurred + step).clamp(0, FAST_FRAMES);
            self.fast = self.blurred > if self.fast { 0 } else { FAST_FRAMES - 1 };
        }
        self.hint = self
            .progress
            .hint(self.view.as_ref().map(|v| &v.1), self.fast);
        self.last = Some((at_us, corners.clone()));
        Seen {
            corners,
            view,
            blur,
            kept,
        }
    }

    /// A solve to run, when there are enough new frames since the last one given out.
    pub fn work(&mut self) -> Option<Work> {
        let (n, due) = (self.kept.count, self.asked + NEXT);
        if self.kept.fitted.len() < FIRST || n < due {
            return None;
        }
        self.asked = n;
        Some(self.all())
    }

    /// All frames, for the end.
    pub fn all(&self) -> Work {
        let sights = |f: &[crate::keep::Frame]| f.iter().map(|f| f.sights.clone()).collect();
        Work {
            fitted: sights(&self.kept.fitted),
            left_out: sights(&self.kept.left_out),
            lens: self.lens,
            screen: self.screen,
        }
    }

    /// Takes what a solve found.
    pub fn take(&mut self, solved: Solved) {
        self.lens = solved.lens;
        self.screen = solved.screen;
        self.progress.halves(solved.halves);
        self.solved = Some(solved);
    }
}

/// The middle speed of the corners both frames show, pixels per microsecond.
fn speed(t0: u64, before: &[Corner], t1: u64, now: &[Corner]) -> Option<f64> {
    let dt = t1.checked_sub(t0).filter(|&dt| dt > 0 && dt < 300_000)?;
    let mut known: Vec<_> = before.iter().map(|c| (c.id, c.pixel)).collect();
    known.sort_by_key(|k| k.0);
    let mut moved: Vec<f64> = now
        .iter()
        .filter_map(|c| {
            let i = known.binary_search_by_key(&c.id, |k| k.0).ok()?;
            Some((known[i].1 - c.pixel).norm())
        })
        .collect();
    if moved.is_empty() {
        return None;
    }
    let mid = moved.len() / 2;
    Some(*moved.select_nth_unstable_by(mid, f64::total_cmp).1 / dt as f64)
}

impl Work {
    fn fit(&self, frames: &[Vec<Sight>], terms: usize) -> Option<Fit> {
        solve::fit(frames, &self.lens, &self.screen, None, terms)
    }

    /// The lenses of every other frame and of the rest, apart.
    fn halves(&self, terms: usize) -> Option<Apart> {
        if self.fitted.len() < HALVES {
            return None;
        }
        let half = |k: usize| -> Vec<Vec<Sight>> {
            self.fitted.iter().skip(k).step_by(2).cloned().collect()
        };
        let a = self.fit(&half(0), terms)?;
        a.lens.apart(&self.fit(&half(1), terms)?.lens)
    }

    /// The lens so far.
    pub fn solve(&self) -> Option<Solved> {
        let fit = self.fit(&self.fitted, TERMS)?;
        Some(Solved {
            error: (!self.left_out.is_empty())
                .then(|| solve::error_on(&fit.lens, &fit.screen, &self.left_out))
                .flatten(),
            lens: fit.lens,
            screen: fit.screen,
            halves: self.halves(TERMS),
        })
    }

    /// The lens at the end: the frames left out choose the number of radial terms.
    pub fn finish(&self) -> Option<Outcome> {
        if self.left_out.is_empty() {
            return None;
        }
        let fits: Vec<(Fit, f64)> = (TERMS_MIN..=MAX_TERMS)
            .map(|terms| {
                let fit = self.fit(&self.fitted, terms)?;
                let error = solve::error_on(&fit.lens, &fit.screen, &self.left_out)?;
                Some((fit, error))
            })
            .collect::<Option<_>>()?;
        let mut best = 0;
        for i in 1..fits.len() {
            if fits[i].1 < fits[best].1 * TERM_GAIN {
                best = i;
            }
        }
        let lens = fits[best].0.lens;
        Some(Outcome {
            lens,
            terms: TERMS_MIN + best,
            errors: std::array::from_fn(|i| fits[i].1),
            halves: self.halves(TERMS_MIN + best),
            three_terms: lens.apart(&fits[0].0.lens),
            frames: self.fitted.len(),
            left_out: self.left_out.len(),
        })
    }
}
