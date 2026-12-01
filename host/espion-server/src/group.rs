//! Grouping the boards' frames by `k`: frame `k` was triggered at the same network time on
//! every board (`docs/timing.md`), so the blobs of one instant are the frames of one `k`.
//!
//! A frame set closes when every expected board has delivered its frame, or a bounded wait
//! after its first frame arrived, whichever comes first; sets close in `k` order. A frame
//! arriving for a `k` already closed is late and counted, not used.

use std::collections::BTreeMap;

use espion_proto::cam::Blob;

/// One board's frame: what its `FrameBlobs` carried.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardFrame {
    /// The board, as the pipeline numbers them.
    pub board: usize,
    /// Frame number since the frame epoch.
    pub k: u64,
    /// Network time of mid-exposure, as the board's clock has it.
    pub capture_ns: u64,
    /// The board's clock and servo were locked.
    pub locked: bool,
    /// LEDs off: ambient light only.
    pub dark: bool,
    /// Blobs were lost on the board.
    pub overflow: bool,
    pub blobs: Vec<Blob>,
    /// Per blob: it sits on an ambient spot learnt from the board's dark frames, so it is not
    /// matched (empty: none masked).
    pub ambient: Vec<bool>,
    /// Arrival here, host clock ns.
    pub arrival_ns: u64,
}

/// The frames of one `k`.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameSet {
    pub k: u64,
    /// One per board that delivered, in board order.
    pub frames: Vec<BoardFrame>,
    /// Every expected board delivered.
    pub complete: bool,
    /// When the set closed, host clock ns.
    pub closed_ns: u64,
}

/// What the grouping counted since it started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupStats {
    /// Sets closed with every expected board.
    pub complete: u64,
    /// Sets given up after the wait with an expected board missing.
    pub incomplete: u64,
    /// Frames that arrived after their set closed.
    pub late: u64,
    /// Frames of a board already in their set (a repeated datagram).
    pub duplicate: u64,
}

/// What [`Grouper::push`] did with a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// Added to its set.
    Added,
    /// Its set had closed: late, dropped.
    Late,
    /// Its board was already in its set: dropped.
    Duplicate,
}

struct Open {
    first_ns: u64,
    frames: Vec<BoardFrame>,
}

/// Groups frames by `k`.
pub struct Grouper {
    wait_ns: u64,
    expected: Vec<usize>,
    open: BTreeMap<u64, Open>,
    /// The highest `k` closed.
    closed: Option<u64>,
    stats: GroupStats,
}

impl Grouper {
    /// A set waits at most `wait_ns` after its first frame for the others.
    pub fn new(wait_ns: u64) -> Self {
        Self {
            wait_ns,
            expected: Vec::new(),
            open: BTreeMap::new(),
            closed: None,
            stats: GroupStats::default(),
        }
    }

    /// The boards a set waits for (those delivering frames).
    pub fn set_expected(&mut self, boards: impl IntoIterator<Item = usize>) {
        self.expected.clear();
        self.expected.extend(boards);
        self.expected.sort_unstable();
        self.expected.dedup();
    }

    pub fn stats(&self) -> GroupStats {
        self.stats
    }

    /// Adds a board's frame; says what became of it.
    pub fn push(&mut self, f: BoardFrame) -> Pushed {
        if self.closed.is_some_and(|c| f.k <= c) {
            self.stats.late += 1;
            return Pushed::Late;
        }
        let open = self.open.entry(f.k).or_insert_with(|| Open {
            first_ns: f.arrival_ns,
            frames: Vec::new(),
        });
        open.first_ns = open.first_ns.min(f.arrival_ns);
        match open.frames.binary_search_by_key(&f.board, |g| g.board) {
            Ok(_) => {
                self.stats.duplicate += 1;
                Pushed::Duplicate
            }
            Err(at) => {
                open.frames.insert(at, f);
                Pushed::Added
            }
        }
    }

    fn complete(&self, o: &Open) -> bool {
        self.expected
            .iter()
            .all(|b| o.frames.binary_search_by_key(b, |g| g.board).is_ok())
    }

    /// The sets that close by `now_ns` (complete, or past their wait), in `k` order, into
    /// `out`.
    pub fn poll(&mut self, now_ns: u64, out: &mut Vec<FrameSet>) {
        while let Some((&k, o)) = self.open.first_key_value() {
            let complete = self.complete(o);
            if !complete && now_ns < o.first_ns.saturating_add(self.wait_ns) {
                return;
            }
            let o = self.open.pop_first().expect("there is a first").1;
            if complete {
                self.stats.complete += 1;
            } else {
                self.stats.incomplete += 1;
            }
            self.closed = Some(k);
            out.push(FrameSet {
                k,
                frames: o.frames,
                complete,
                closed_ns: now_ns,
            });
        }
    }

    /// When the oldest open set's wait ends (host clock ns), if any is open.
    pub fn deadline(&self) -> Option<u64> {
        self.open
            .first_key_value()
            .map(|(_, o)| o.first_ns.saturating_add(self.wait_ns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(board: usize, k: u64, arrival_ns: u64) -> BoardFrame {
        BoardFrame {
            board,
            k,
            capture_ns: k * 8_333_333,
            locked: true,
            dark: false,
            overflow: false,
            blobs: Vec::new(),
            ambient: Vec::new(),
            arrival_ns,
        }
    }

    #[test]
    fn a_set_closes_as_soon_as_every_board_delivered() {
        let mut g = Grouper::new(4_000_000);
        g.set_expected([0, 1, 2]);
        let mut out = Vec::new();
        g.push(frame(2, 10, 100));
        g.push(frame(0, 10, 200));
        g.poll(250, &mut out);
        assert!(out.is_empty());
        g.push(frame(1, 10, 300));
        g.poll(300, &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].complete);
        assert_eq!(
            out[0].frames.iter().map(|f| f.board).collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    #[test]
    fn a_set_missing_a_board_is_given_up_after_the_wait_and_its_late_frame_counted() {
        let mut g = Grouper::new(4_000_000);
        g.set_expected([0, 1]);
        let mut out = Vec::new();
        g.push(frame(0, 5, 1_000));
        g.poll(4_000_999, &mut out);
        assert!(out.is_empty());
        g.poll(4_001_000, &mut out);
        assert_eq!(out.len(), 1);
        assert!(!out[0].complete);
        assert_eq!(g.push(frame(1, 5, 4_002_000)), Pushed::Late);
        assert_eq!(g.push(frame(0, 5, 4_002_000)), Pushed::Late);
        assert_eq!(
            g.stats(),
            GroupStats {
                complete: 0,
                incomplete: 1,
                late: 2,
                duplicate: 0
            }
        );
    }

    #[test]
    fn sets_close_in_k_order_and_duplicates_are_counted() {
        let mut g = Grouper::new(1_000);
        g.set_expected([0, 1]);
        let mut out = Vec::new();
        g.push(frame(0, 7, 0));
        g.push(frame(0, 8, 10));
        g.push(frame(1, 8, 20));
        assert_eq!(g.push(frame(1, 8, 30)), Pushed::Duplicate);
        g.poll(500, &mut out);
        // 8 is complete but waits behind 7.
        assert!(out.is_empty());
        g.poll(1_000, &mut out);
        assert_eq!(out.iter().map(|s| s.k).collect::<Vec<_>>(), [7, 8]);
        assert_eq!(g.stats().duplicate, 1);
        assert_eq!(g.deadline(), None);
    }
}
