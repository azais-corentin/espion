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

    /// How long after its start a turn of the detector between two strips may start another row:
    /// `last_start`, how old a strip may be for that, less what comes after the turn before a strip
    /// that arrived meanwhile is released. That is the strip's copy (`copy`), and once every strip of
    /// the frame has come its end (`end`), done in this turn or on the next frame's first strip.
    pub const fn turn_limit(&self, last_start: u32, copy: u32, end: u32) -> u32 {
        let end = if self.whole() { end } else { 0 };
        last_start.saturating_sub(copy).saturating_sub(end)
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

    /// A mode's strips, and what core 1's work on them costs at most.
    #[derive(Clone, Copy)]
    struct Mode {
        height: u16,
        /// Rows of a strip; the last one of a frame has fewer.
        strip: u16,
        strip_us: u32,
        frame_us: u32,
        /// The strips in the ring: the DMA writes strip `k` again this many strips later.
        ring: u32,
        /// A strip's copy, and the time `runner` allows for it.
        copy_us: u32,
        copy_allowed_us: u32,
        /// The end of a frame, and the time allowed for it.
        end_us: u32,
        /// The oldest a strip may be for the detector to start another row on it.
        limit_us: u32,
    }

    /// The rig's mode, 640x400: 13 strips, the last of 16 rows, a frame every 8333 us.
    const RIG: Mode = Mode {
        height: 400,
        strip: 32,
        strip_us: 291,
        frame_us: 8333,
        ring: 9,
        copy_us: 52,
        copy_allowed_us: 102,
        end_us: 130,
        limit_us: 1782,
    };

    /// The mode at boot, 1280x800: 17 strips, the last of 32 rows, three in the ring. The longest copy
    /// and the longest row ([`ROW_US`]) measured.
    const BOOT: Mode = Mode {
        height: 800,
        strip: 48,
        strip_us: 437,
        frame_us: 8333,
        ring: 3,
        copy_us: 248,
        copy_allowed_us: 307,
        end_us: 130,
        limit_us: 252,
    };
    const ROW_US: u32 = 387;

    /// What core 1 made of one frame.
    #[derive(Debug)]
    struct Frame {
        detected: u16,
        /// From the frame's last strip to the detector's end.
        end_us: u32,
        /// The oldest strip at its release.
        hold_us: u32,
    }

    /// Core 1's loop on frames of mode `m` whose rows cost the detector `row_us(frame, row)`, in the
    /// order of `runner`: strips first, then the rows behind; every row checked to be there and fresh
    /// when it is read, every strip to be released before the DMA is back at it.
    fn run(m: Mode, frames: u32, row_us: impl Fn(u32, u16) -> u32) -> Vec<Frame> {
        let after = |rows: u16| u32::from(rows) * m.strip_us / u32::from(m.strip);
        let mut out = Vec::new();
        let mut t = 0;
        let mut open: Option<(u32, Rows, u32)> = None;
        // The frame's end, from `t`: when it is done.
        let close = |(f, r, hold_us): (u32, Rows, u32), t: &mut u32, out: &mut Vec<Frame>| {
            out.push(Frame {
                detected: r.detected(),
                end_us: t.saturating_sub(f * m.frame_us + after(m.height)),
                hold_us,
            });
            *t += m.end_us;
        };
        // Takes at most `most` rows from the frame buffer from `t` until `stop`: when it is done.
        // `None`: there were none.
        let behind = |mut t: u32, f: u32, r: &mut Rows, most: u16, stop: u32| {
            let (first, rows) = r.behind()?;
            assert!(first == r.detected() && first + rows <= r.copied);
            assert!(rows <= m.strip);
            let fresh = r.fresh;
            if let Some((from, n)) = r.refresh() {
                assert_eq!((from, from + n), (fresh, r.copied));
            }
            assert!(
                first + rows <= r.fresh,
                "rows read before their lines are dropped"
            );
            let mut taken = 0;
            while taken < rows.min(most) && t < stop {
                t += row_us(f, first + taken);
                taken += 1;
            }
            r.took(taken);
            Some(t)
        };
        // A turn between two strips (`runner::catch_up`): one row in any case.
        let turn = |t: u32, f: u32, r: &mut Rows| {
            let stop = t + r.turn_limit(m.limit_us, m.copy_allowed_us, m.end_us);
            let before = r.detected();
            let one = behind(t, f, r, 1, u32::MAX)?;
            assert!(r.detected() > before, "a turn without a row");
            Some(behind(one, f, r, u16::MAX, stop).unwrap_or(one))
        };
        for f in 0..frames {
            let mut first = 0;
            while first < m.height {
                let rows = m.strip.min(m.height - first);
                let ready = f * m.frame_us + after(first + rows);
                if t < ready {
                    // No strip: the rows behind, or the next look.
                    let then = open.as_mut().and_then(|(g, r, _)| turn(t, *g, r));
                    t = then.unwrap_or(t + 10);
                    if let Some(o) = open.take_if(|(_, r, _)| r.done()) {
                        close(o, &mut t, &mut out);
                    }
                    continue;
                }
                if first == 0 {
                    // What the last frame still lacks is lost.
                    if let Some(o) = open.take() {
                        close(o, &mut t, &mut out);
                    }
                    open = Some((f, Rows::new(m.height, m.strip), 0));
                }
                let (_, r, hold) = open.as_mut().unwrap();
                let copy_end = t + m.copy_us;
                let stop = ready + m.limit_us;
                if r.at_strip(first) {
                    let mut taken = 0;
                    while taken < rows && t < stop {
                        t += row_us(f, first + taken);
                        taken += 1;
                    }
                    r.took(taken);
                } else {
                    t = behind(t, f, r, u16::MAX, copy_end.min(stop)).unwrap_or(t);
                }
                t = t.max(copy_end);
                r.copied_to(first + rows);
                assert!(!r.lost(first + rows));
                *hold = (*hold).max(t - ready);
                assert!(
                    t < ready + (m.ring - 1) * m.strip_us,
                    "lapped: frame {f} row {first} held {} us",
                    t - ready
                );
                first += rows;
                if let Some(o) = open.take_if(|(_, r, _)| r.whole() && r.done()) {
                    close(o, &mut t, &mut out);
                }
            }
        }
        let next = frames * m.frame_us + m.strip_us;
        while let Some((g, r, _)) = &mut open
            && !r.done()
            && t < next
            && let Some(then) = turn(t, *g, r)
        {
            t = then;
        }
        if let Some(o) = open.take() {
            close(o, &mut t, &mut out);
        }
        out
    }

    #[test]
    fn a_dark_frame_is_detected_on_its_strips() {
        for f in run(RIG, 20, |_, _| 1) {
            assert_eq!(f.detected, RIG.height);
            assert!(
                f.end_us <= RIG.copy_us + 10 && f.hold_us <= RIG.copy_us + 10,
                "{f:?}"
            );
        }
    }

    #[test]
    fn a_bright_band_no_longer_costs_the_frame() {
        // A glare on the floor in the first strips: 1.2 ms a strip, as measured on 78:65 on
        // 2026-12-25; it holds the third strip past the limit.
        let glare = |_, row: u16| if row < 128 { 38 } else { 1 };
        let frames = run(RIG, 20, glare);
        assert_eq!(frames.len(), 20);
        for f in frames {
            assert_eq!(f.detected, RIG.height);
            assert!(f.end_us < 2500, "{f:?}");
        }
    }

    #[test]
    fn a_frame_too_bright_for_its_period_keeps_what_was_detected() {
        // Every other frame costs the detector 12 ms: more than a frame period.
        let frames = run(RIG, 20, |f, _| if f % 2 == 0 { 30 } else { 1 });
        assert_eq!(frames.len(), 20);
        for (i, f) in frames.iter().enumerate() {
            if i % 2 == 0 {
                assert!((200..RIG.height).contains(&f.detected), "{f:?}");
            } else {
                // It does not pull the next frame down with it.
                assert_eq!(f.detected, RIG.height);
            }
        }
    }

    #[test]
    fn whatever_the_rows_cost_no_strip_is_lapped_and_no_row_skipped() {
        // `run` checks each step.
        let mut x = 1u32;
        for (m, dearest) in [(RIG, 60), (BOOT, ROW_US)] {
            for _ in 0..300 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (seed, dear, often) = (x, 1 + (x >> 8) % dearest, 1 + (x >> 28));
                let frames = run(m, 6, |f, row| {
                    let h = (seed ^ (f << 16) ^ u32::from(row / 8)).wrapping_mul(2_654_435_761);
                    if h >> 28 < often {
                        dear
                    } else {
                        1 + ((h >> 24) & 15)
                    }
                });
                assert_eq!(frames.len(), 6);
            }
        }
    }

    #[test]
    fn the_boot_mode_holds_no_strip_too_long_when_every_row_is_the_dearest() {
        for f in run(BOOT, 6, |_, _| ROW_US) {
            assert!((8..BOOT.height).contains(&f.detected), "{f:?}");
        }
    }

    #[test]
    fn a_turn_leaves_time_for_the_copy_and_the_frames_end() {
        let mut r = Rows::new(96, 48);
        assert_eq!(r.turn_limit(500, 200, 100), 300);
        r.copied_to(96);
        assert_eq!(r.turn_limit(500, 200, 100), 200);
        assert_eq!(r.turn_limit(250, 200, 100), 0);
    }

    #[test]
    fn without_a_copy_the_rows_left_are_lost() {
        let mut r = Rows::new(RIG.height, RIG.strip);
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
