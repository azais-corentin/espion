//! How far the detector has come with a frame whose strips arrive faster than it takes them.
//!
//! Every strip is copied into the frame buffer before it is released, so the detector may fall
//! behind: rows it could not take from the strip itself, it takes from the frame buffer, between
//! two strips, while the copy of a strip runs, and after the last strip until the next frame's
//! first one. Only what is left then is lost ([`Rows::done`] is false).
//!
//! The detector takes the rows strictly in order. No dependency, so the host tests run without the
//! firmware build: `rustc --edition 2024 --test src/rows.rs -o /tmp/rows-test && /tmp/rows-test`.

/// The rows of the frame being assembled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rows {
    height: u16,
    /// Rows of a full strip.
    strip: u16,
    /// Rows in the frame buffer, from the top.
    copied: u16,
    /// Of these, the rows whose cache lines were dropped since: the CPU reads what the copy wrote.
    fresh: u16,
    /// Rows the detector has taken, from the top.
    detected: u16,
}

impl Rows {
    /// A frame of `height` rows in strips of `strip` (the last one shorter), nothing copied yet.
    pub const fn new(height: u16, strip: u16) -> Self {
        Self {
            height,
            strip,
            copied: 0,
            fresh: 0,
            detected: 0,
        }
    }

    /// The strip starting at row `first` holds the row the detector takes next: it reads the
    /// strip itself. Otherwise it is behind.
    pub const fn at_strip(&self, first: u16) -> bool {
        self.detected == first
    }

    /// The rows up to `end` are in the frame buffer.
    pub const fn copied_to(&mut self, end: u16) {
        self.copied = end;
    }

    /// The detector took the next `rows` rows.
    pub const fn took(&mut self, rows: u16) {
        self.detected += rows;
    }

    /// The rows the detector takes next from the frame buffer: the first one and how many, those of
    /// one strip at most, so that no jump of its dark skip is longer than on a strip. `None` if it
    /// is not behind the copies.
    pub fn behind(&self) -> Option<(u16, u16)> {
        let end = (self.detected / self.strip.max(1) + 1)
            .saturating_mul(self.strip)
            .min(self.copied);
        (self.detected < end).then(|| (self.detected, end - self.detected))
    }

    /// The copied rows whose cache lines are still to be dropped before the CPU reads them (the
    /// first one and how many), which the caller then does.
    pub fn refresh(&mut self) -> Option<(u16, u16)> {
        let from = core::mem::replace(&mut self.fresh, self.copied);
        (from < self.copied).then(|| (from, self.copied - from))
    }

    /// The detector could not take every row up to `end` and never will: the frame buffer does not
    /// have them.
    pub const fn lost(&self, end: u16) -> bool {
        self.detected < end && self.copied < end
    }

    /// Every strip of the frame has come.
    pub const fn whole(&self) -> bool {
        self.copied >= self.height
    }

    /// The detector has taken the whole frame.
    pub const fn done(&self) -> bool {
        self.detected >= self.height
    }

    /// Rows the detector has taken.
    pub const fn detected(&self) -> u16 {
        self.detected
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::Rows;
    use std::vec::Vec;

    /// A frame of the rig's mode: 13 strips, the last of 16 rows, one every 291 us, a frame every 8333.
    const HEIGHT: u16 = 400;
    const STRIP: u16 = 32;
    const STRIP_US: u32 = 291;
    const FRAME_US: u32 = 8333;
    /// The strips in the ring: the DMA writes strip `k` again this many strips later.
    const RING: u32 = 9;
    /// A strip's copy, and the oldest a strip may be for the detector to start another row on it
    /// (`runner`'s limit for this mode).
    const COPY_US: u32 = 52;
    const LIMIT_US: u32 = 1782;

    /// What core 1 made of one frame.
    #[derive(Debug)]
    struct Frame {
        detected: u16,
        /// From the frame's last strip to the detector's end.
        end_us: u32,
        /// The oldest strip at its release.
        hold_us: u32,
    }

    /// Core 1's loop on frames whose rows cost the detector `row_us(frame, row)`, in the order of
    /// `runner`: strips first, then the rows behind; every row checked to be there and fresh when it is
    /// read.
    fn run(frames: u32, row_us: impl Fn(u32, u16) -> u32) -> Vec<Frame> {
        let mut out = Vec::new();
        let mut t = 0;
        let mut open: Option<(u32, Rows, u32)> = None;
        let close = |(f, r, hold_us): (u32, Rows, u32), t: u32| Frame {
            detected: r.detected(),
            end_us: t.saturating_sub(f * FRAME_US + u32::from(HEIGHT) * STRIP_US / 32),
            hold_us,
        };
        // Takes rows from the frame buffer from `t` until `stop`: when it is done. `None`: there were
        // none.
        let behind = |mut t: u32, f: u32, r: &mut Rows, stop: u32| {
            let (first, rows) = r.behind()?;
            assert!(first == r.detected() && first + rows <= r.copied);
            assert!(rows <= STRIP);
            let fresh = r.fresh;
            if let Some((from, n)) = r.refresh() {
                assert_eq!((from, from + n), (fresh, r.copied));
            }
            assert!(
                first + rows <= r.fresh,
                "rows read before their lines are dropped"
            );
            let mut taken = 0;
            while taken < rows && t < stop {
                t += row_us(f, first + taken);
                taken += 1;
            }
            r.took(taken);
            Some(t)
        };
        for f in 0..frames {
            let mut first = 0;
            while first < HEIGHT {
                let rows = STRIP.min(HEIGHT - first);
                let ready = f * FRAME_US + u32::from(first + rows) * STRIP_US / 32;
                if t < ready {
                    // No strip: the rows behind, or the next look.
                    let then = open
                        .as_mut()
                        .and_then(|(g, r, _)| behind(t, *g, r, t + LIMIT_US));
                    t = then.unwrap_or(t + 10);
                    if open.is_some_and(|(_, r, _)| r.done()) {
                        out.extend(open.take().map(|o| close(o, t)));
                    }
                    continue;
                }
                if first == 0 {
                    // What the last frame still lacks is lost.
                    out.extend(open.take().map(|o| close(o, t)));
                    open = Some((f, Rows::new(HEIGHT, STRIP), 0));
                }
                let (_, r, hold) = open.as_mut().unwrap();
                let copy_end = t + COPY_US;
                if r.at_strip(first) {
                    let mut taken = 0;
                    while taken < rows && t < ready + LIMIT_US {
                        t += row_us(f, first + taken);
                        taken += 1;
                    }
                    r.took(taken);
                } else {
                    t = behind(t, f, r, copy_end).unwrap_or(t);
                }
                t = t.max(copy_end);
                r.copied_to(first + rows);
                assert!(!r.lost(first + rows));
                *hold = (*hold).max(t - ready);
                assert!(t < ready + (RING - 1) * STRIP_US, "lapped");
                first += rows;
                if r.whole() && r.done() {
                    out.push(close(open.take().unwrap(), t));
                }
            }
        }
        let last = (frames - 1) * FRAME_US;
        while let Some((g, r, _)) = &mut open
            && !r.done()
            && t < last + FRAME_US + STRIP_US
            && let Some(then) = behind(t, *g, r, t + LIMIT_US)
        {
            t = then;
        }
        out.extend(open.take().map(|o| close(o, t)));
        out
    }

    #[test]
    fn a_dark_frame_is_detected_on_its_strips() {
        for f in run(20, |_, _| 1) {
            assert_eq!(f.detected, HEIGHT);
            assert!(
                f.end_us <= COPY_US + 10 && f.hold_us <= COPY_US + 10,
                "{f:?}"
            );
        }
    }

    #[test]
    fn a_bright_band_no_longer_costs_the_frame() {
        // A glare on the floor in the first strips: 1.2 ms a strip, as measured on 78:65 on
        // 2026-12-25; it holds the third strip past the limit.
        let glare = |_, row: u16| if row < 128 { 38 } else { 1 };
        let frames = run(20, glare);
        assert_eq!(frames.len(), 20);
        for f in frames {
            assert_eq!(f.detected, HEIGHT);
            assert!(f.end_us < 2500, "{f:?}");
        }
    }

    #[test]
    fn a_frame_too_bright_for_its_period_keeps_what_was_detected() {
        // Every other frame costs the detector 12 ms: more than a frame period.
        let frames = run(20, |f, _| if f % 2 == 0 { 30 } else { 1 });
        assert_eq!(frames.len(), 20);
        for (i, f) in frames.iter().enumerate() {
            if i % 2 == 0 {
                assert!((200..HEIGHT).contains(&f.detected), "{f:?}");
            } else {
                // It does not pull the next frame down with it.
                assert_eq!(f.detected, HEIGHT);
            }
        }
    }

    #[test]
    fn whatever_the_rows_cost_no_strip_is_lapped_and_no_row_skipped() {
        // `run` checks each step.
        let mut x = 1u32;
        for _ in 0..200 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (seed, dear) = (x, 1 + (x >> 8) % 60);
            let frames = run(6, |f, row| {
                let h = (seed ^ (f << 16) ^ u32::from(row / 8)).wrapping_mul(2_654_435_761);
                if h >> 30 == 0 { dear } else { 1 + (h >> 28) }
            });
            assert_eq!(frames.len(), 6);
        }
    }

    #[test]
    fn without_a_copy_the_rows_left_are_lost() {
        let mut r = Rows::new(HEIGHT, STRIP);
        r.took(20);
        // The strip was released with no copy.
        assert!(r.lost(32));
        r.copied_to(32);
        assert!(!r.lost(32));
        assert_eq!(r.behind(), Some((20, 12)));
        // The strip after it: only the rows of one strip at a time.
        r.copied_to(64);
        assert_eq!(r.behind(), Some((20, 12)));
        assert_eq!(r.refresh(), Some((0, 64)));
        assert_eq!(r.refresh(), None);
        r.took(12);
        assert!(r.at_strip(32) && !r.at_strip(64));
        assert_eq!(r.behind(), Some((32, 32)));
    }
}
