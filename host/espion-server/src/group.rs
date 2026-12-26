//! Grouping the boards' frames by `k`: frame `k` was triggered at the same network time on
//! every board (`docs/timing.md`), so the blobs of one instant are the frames of one `k`.
//!
//! A frame set closes when no board's frame is still to be waited for; sets close in `k` order.
//! A board is not waited for
//!
//! - once it delivered the frame, or a later one: a board sends its frames in order, so that one
//!   isn't coming (it skips the blobs of a frame it had no time for);
//! - once the frame's capture is longer ago than the board's own wait. It follows how late the
//!   board's frames arrive, so that 1 in 100 comes after it, and is bounded
//!   ([`Grouper::new`]): a slow board costs its own frames, not the others' time.
//!
//! The wait counts from the capture (network time on the host's clock, [`NetClock`]), not from
//! the set's first arrival: a board that is quick with a frame would leave the others less time
//! for it. A frame arriving for a `k` already closed is late and counted, not used.
//!
//! The boards' common time can start over: when every board restarts, or a new grandmaster
//! doesn't have the old one's time. Frames more than a second from the present ones are on
//! another timeline. A board that is still joining has one of its own, so they are left out;
//! but once a locked board is there and none is left on the old one, the grouping moves over
//! ([`Pushed::Restarted`]).

use std::collections::BTreeMap;

use espion_proto::cam::Blob;

use crate::clock::NetClock;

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
    /// Sets closed with an expected board missing.
    pub incomplete: u64,
    /// Frames that arrived after their set closed.
    pub late: u64,
    /// Frames of a board already in their set (a repeated datagram).
    pub duplicate: u64,
}

/// Frames farther than this (1 s) from the last locked frame's `k` are on another timeline.
const FAR: u64 = 120;
/// The timeline is left once no locked frame came on it for this long, ns.
const LEFT_NS: u64 = 500_000_000;
/// The window of the [`NetClock`]: long enough to hold a quiet datagram, short enough that a host
/// clock off by tens of ppm drifts by tens of µs only.
const CLOCK_WINDOW_NS: u64 = 2_000_000_000;
/// A board's wait grows by this with each of its frames that arrives after it, ns: a few frames
/// reach any new lateness.
const LATER_NS: u64 = 1_000_000;
/// It shrinks by this with each that arrives in time, so it rests where 1 frame in 100 is late,
/// ns.
const SOONER_NS: u64 = LATER_NS / 99;

/// What [`Grouper::push`] did with a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// Added to its set.
    Added,
    /// Its set had closed: late, dropped.
    Late,
    /// Its board was already in its set: dropped.
    Duplicate,
    /// It is on another timeline: dropped.
    Astray,
    /// Added, the first on a new timeline: what was open on the old one is dropped.
    Restarted,
}

struct Open {
    /// The capture on the host's clock, ns: at the latest its first frame's arrival.
    capture_ns: u64,
    /// In board order.
    frames: Vec<BoardFrame>,
}

impl Open {
    fn has(&self, board: usize) -> bool {
        self.frames
            .binary_search_by_key(&board, |f| f.board)
            .is_ok()
    }
}

/// What a board's frames so far say about its next ones.
#[derive(Clone)]
struct Pace {
    /// The last `k` it sent.
    last: Option<u64>,
    /// How long after its capture a frame is waited for, ns.
    wait_ns: u64,
}

/// Groups frames by `k`.
pub struct Grouper {
    wait_max_ns: u64,
    clock: NetClock,
    /// By board number.
    paces: Vec<Pace>,
    expected: Vec<usize>,
    open: BTreeMap<u64, Open>,
    /// The highest `k` closed.
    closed: Option<u64>,
    /// The last locked frame on the present timeline: its `k` and arrival.
    locked: Option<(u64, u64)>,
    stats: GroupStats,
}

impl Grouper {
    /// No frame is waited for longer than `wait_max_ns` after its capture. A board's wait starts
    /// there.
    pub fn new(wait_max_ns: u64) -> Self {
        Self {
            wait_max_ns,
            clock: NetClock::new(CLOCK_WINDOW_NS),
            paces: Vec::new(),
            expected: Vec::new(),
            open: BTreeMap::new(),
            closed: None,
            locked: None,
            stats: GroupStats::default(),
        }
    }

    /// The boards a set waits for (those delivering frames).
    pub fn set_expected(&mut self, boards: impl IntoIterator<Item = usize>) {
        self.expected.clear();
        self.expected.extend(boards);
        self.expected.sort_unstable();
        self.expected.dedup();
        if let Some(&last) = self.expected.last() {
            self.know(last);
        }
    }

    /// The pace of `board`, new if need be.
    fn know(&mut self, board: usize) -> &mut Pace {
        if self.paces.len() <= board {
            let new = Pace {
                last: None,
                wait_ns: self.wait_max_ns,
            };
            self.paces.resize(board + 1, new);
        }
        &mut self.paces[board]
    }

    /// The present timeline on the host's clock.
    pub fn clock(&self) -> &NetClock {
        &self.clock
    }

    pub fn stats(&self) -> GroupStats {
        self.stats
    }

    /// Adds a board's frame, which it sent at network time `sent_ns`; says what became of it.
    pub fn push(&mut self, f: BoardFrame, sent_ns: u64) -> Pushed {
        let mut added = Pushed::Added;
        let here = self.locked.map(|(k, _)| k).or(self.closed);
        if here.is_some_and(|k| f.k.abs_diff(k) > FAR) {
            let left = self
                .locked
                .is_none_or(|(_, t)| f.arrival_ns.saturating_sub(t) > LEFT_NS);
            if !(f.locked && left) {
                return Pushed::Astray;
            }
            self.open.clear();
            self.closed = None;
            self.clock = NetClock::new(CLOCK_WINDOW_NS);
            for p in &mut self.paces {
                p.last = None;
            }
            added = Pushed::Restarted;
        }
        let wait_max_ns = self.wait_max_ns;
        self.know(f.board).last = Some(f.k);
        // An unlocked board's capture time may be on a clock of its own.
        let mut capture_ns = f.arrival_ns;
        if f.locked {
            self.locked = Some((f.k, f.arrival_ns));
            self.clock.sample(f.arrival_ns, sent_ns);
            if let Some(at) = self.clock.host_ns(f.capture_ns) {
                capture_ns = capture_ns.min(at.max(0) as u64);
            }
            let wait = &mut self.know(f.board).wait_ns;
            *wait = if f.arrival_ns - capture_ns > *wait {
                (*wait + LATER_NS).min(wait_max_ns)
            } else {
                wait.saturating_sub(SOONER_NS)
            };
        }
        if self.closed.is_some_and(|c| f.k <= c) {
            self.stats.late += 1;
            return Pushed::Late;
        }
        let open = self.open.entry(f.k).or_insert_with(|| Open {
            capture_ns,
            frames: Vec::new(),
        });
        open.capture_ns = open.capture_ns.min(capture_ns);
        match open.frames.binary_search_by_key(&f.board, |g| g.board) {
            Ok(_) => {
                self.stats.duplicate += 1;
                Pushed::Duplicate
            }
            Err(at) => {
                open.frames.insert(at, f);
                added
            }
        }
    }

    /// When set `k` closes if nothing more arrives (host clock ns): once the longest wait of the
    /// boards still to come is over; at once without any.
    fn due_ns(&self, k: u64, o: &Open) -> u64 {
        let to_come = self
            .expected
            .iter()
            .filter(|&&b| !o.has(b))
            .map(|&b| &self.paces[b])
            .filter(|p| p.last.is_none_or(|last| last < k));
        o.capture_ns + to_come.map(|p| p.wait_ns).max().unwrap_or(0)
    }

    /// The sets that close by `now_ns`, in `k` order, into `out`.
    pub fn poll(&mut self, now_ns: u64, out: &mut Vec<FrameSet>) {
        while let Some((&k, o)) = self.open.first_key_value() {
            if now_ns < self.due_ns(k, o) {
                return;
            }
            let complete = self.expected.iter().all(|&b| o.has(b));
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
        self.open.first_key_value().map(|(&k, o)| self.due_ns(k, o))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    /// The frame period, ns.
    const PERIOD: u64 = 8_333_333;
    /// The host's clock is this far ahead of network time, ns.
    const AHEAD: u64 = 5_000_000_000;
    const MAX: u64 = 18 * MS;

    /// The host's time `late` after frame `k`'s capture.
    fn at(k: u64, late: u64) -> u64 {
        AHEAD + k * PERIOD + late
    }

    /// Board `board`'s frame `k`, arrived at `arrival_ns` as soon as it was sent. `ahead` places its
    /// timeline on the host's clock.
    fn arrive(
        g: &mut Grouper,
        (board, k): (usize, u64),
        arrival_ns: u64,
        ahead: u64,
        locked: bool,
    ) -> Pushed {
        let f = BoardFrame {
            board,
            k,
            capture_ns: k * PERIOD,
            locked,
            dark: false,
            overflow: false,
            blobs: Vec::new(),
            ambient: Vec::new(),
            arrival_ns,
        };
        g.push(f, arrival_ns - ahead)
    }

    /// Board `board`'s frame `k` arrives `late` after its capture.
    fn push(g: &mut Grouper, board: usize, k: u64, late: u64) -> Pushed {
        arrive(g, (board, k), at(k, late), AHEAD, true)
    }

    /// The boards send frames `ks`, each `late` of its board after the capture, in the order they
    /// arrive, the sets closing in time as they do live.
    fn run(
        g: &mut Grouper,
        ks: std::ops::Range<u64>,
        late: impl Fn(usize, u64) -> Option<u64>,
    ) -> Vec<FrameSet> {
        let mut frames: Vec<_> = ks
            .flat_map(|k| (0..2).map(move |b| (b, k)))
            .filter_map(|(b, k)| Some((at(k, late(b, k)?), b, k)))
            .collect();
        frames.sort_unstable();
        let mut out = Vec::new();
        for (arrival, b, k) in frames {
            while let Some(d) = g.deadline().filter(|d| *d < arrival) {
                g.poll(d, &mut out);
            }
            g.poll(arrival, &mut out);
            arrive(g, (b, k), arrival, AHEAD, true);
            g.poll(arrival, &mut out);
        }
        while let Some(d) = g.deadline() {
            g.poll(d, &mut out);
        }
        out
    }

    /// How long after its capture a set closed.
    fn latency(s: &FrameSet) -> u64 {
        s.closed_ns - at(s.k, 0)
    }

    fn grouper() -> Grouper {
        let mut g = Grouper::new(MAX);
        g.set_expected([0, 1]);
        g
    }

    #[test]
    fn a_set_closes_as_soon_as_every_board_delivered() {
        let mut g = Grouper::new(MAX);
        g.set_expected([0, 1, 2]);
        let mut out = Vec::new();
        push(&mut g, 2, 10, 5 * MS);
        push(&mut g, 0, 10, 6 * MS);
        g.poll(at(10, 6 * MS), &mut out);
        assert!(out.is_empty());
        push(&mut g, 1, 10, 7 * MS);
        g.poll(at(10, 7 * MS), &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].complete);
        assert_eq!(
            out[0].frames.iter().map(|f| f.board).collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    #[test]
    fn a_silent_board_is_given_up_after_the_wait_and_its_late_frame_counted() {
        let mut g = grouper();
        let mut out = Vec::new();
        push(&mut g, 0, 5, 7 * MS);
        // From the capture, not from the first arrival.
        assert_eq!(g.deadline(), Some(at(5, MAX)));
        g.poll(at(5, MAX) - 1, &mut out);
        assert!(out.is_empty());
        g.poll(at(5, MAX), &mut out);
        assert_eq!(out.len(), 1);
        assert!(!out[0].complete);
        assert_eq!(push(&mut g, 1, 5, 19 * MS), Pushed::Late);
        assert_eq!(push(&mut g, 0, 5, 19 * MS), Pushed::Late);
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

    /// The wait follows how late a board's frames are, down and up again.
    #[test]
    fn a_board_is_waited_for_as_long_as_its_frames_take() {
        let mut g = grouper();
        let skips = |k: u64| k % 10 == 9;
        let sets = run(&mut g, 0..3_000, |b, k| match b {
            0 => Some(6 * MS),
            _ => (!skips(k)).then_some(8 * MS),
        });
        assert_eq!(sets.len(), 3_000);
        let late = g.stats().late;
        assert!(late <= 30, "{late} late");
        for s in &sets[2_500..] {
            let (min, max) = if skips(s.k) {
                (7 * MS, 9 * MS + MS / 10)
            } else {
                (7 * MS, 8 * MS)
            };
            let l = latency(s);
            assert!((min..=max).contains(&l), "{}: {l}", s.k);
        }
        // More to do on the board: a few frames later the sets have it again.
        let sets = run(&mut g, 3_000..3_200, |b, _| Some([6, 14][b] * MS));
        let short = sets.iter().filter(|s| !s.complete).count();
        assert!((1..=10).contains(&short), "{short} without it");
        assert!(sets[20..].iter().filter(|s| !s.complete).count() <= 4);
    }

    #[test]
    fn a_boards_later_frame_ends_the_wait_for_a_skipped_one() {
        let mut g = grouper();
        let mut out = Vec::new();
        push(&mut g, 0, 7, 6 * MS);
        g.poll(at(7, 6 * MS), &mut out);
        push(&mut g, 1, 8, 3 * MS);
        g.poll(at(8, 3 * MS), &mut out);
        // 7 closed at once; 8 waits for board 0.
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].k, out[0].complete), (7, false));
        assert!(latency(&out[0]) < MAX);
        assert!(g.deadline() > Some(at(8, MAX - MS)));
        push(&mut g, 0, 8, 6 * MS);
        g.poll(at(8, 6 * MS), &mut out);
        assert!(out[1].complete);
    }

    /// Every frame of a board comes half a second late: it loses its own frames, the others' sets close
    /// in order, none later than the longest wait.
    #[test]
    fn a_very_late_board_holds_nobody_back_for_longer_than_the_bound() {
        let mut g = grouper();
        let sets = run(&mut g, 0..600, |b, _| Some([6, 500][b] * MS));
        let ks: Vec<_> = sets.iter().map(|s| s.k).collect();
        assert_eq!(ks, (0..600).collect::<Vec<_>>());
        assert!(sets.iter().all(|s| latency(s) <= MAX && !s.complete));
        assert_eq!(g.stats().late, 600);
    }

    /// A joining board counts from 0 beside the others: left out, and the others undisturbed.
    #[test]
    fn a_board_on_its_own_time_disturbs_nobody() {
        let mut g = grouper();
        let mut out = Vec::new();
        for i in 0..200 {
            let (k, now) = (100_000 + i, at(100_000 + i, 6 * MS));
            assert_eq!(push(&mut g, 0, k, 6 * MS), Pushed::Added);
            let was = arrive(&mut g, (1, i), now, now - i * PERIOD, false);
            assert_eq!(was, Pushed::Astray, "{i}");
            g.poll(now, &mut out);
        }
        g.poll(at(100_200, MAX), &mut out);
        let ks: Vec<_> = out.iter().map(|s| s.k).collect();
        assert_eq!(ks, (100_000..100_200).collect::<Vec<_>>());
    }

    /// The common time starts over: the sets go on, once the old time has no locked board left,
    /// and wait for each board as before.
    #[test]
    fn the_sets_follow_a_restarted_time() {
        let mut g = grouper();
        let mut out = Vec::new();
        let mut restarts = 0;
        for i in 0..400u64 {
            // Board 0 moves at 100, board 1 at 160: until then they disagree. Frame i of the new
            // time is captured when frame 50 000 + i of the old one would have been.
            for (b, moved) in [(0, 100), (1, 160)] {
                let now = at(50_000 + i, [4, 7][b] * MS);
                let (k, ahead) = if i < moved {
                    (50_000 + i, AHEAD)
                } else {
                    (i, AHEAD + 50_000 * PERIOD)
                };
                g.poll(now, &mut out);
                restarts +=
                    u32::from(arrive(&mut g, (b, k), now, ahead, true) == Pushed::Restarted);
                g.poll(now, &mut out);
            }
        }
        assert_eq!(restarts, 1);
        let last: Vec<_> = out.iter().rev().take(150).collect();
        assert!(last.iter().all(|s| s.complete), "both boards in every set");
        assert_eq!((last[0].k, last[149].k), (399, 250));
        // Until board 1 moved, its sets went on.
        assert!(out.iter().any(|s| s.k == 50_159));
    }

    #[test]
    fn sets_close_in_k_order_and_duplicates_are_counted() {
        let mut g = Grouper::new(MAX);
        g.set_expected([0, 1, 2]);
        let mut out = Vec::new();
        push(&mut g, 0, 7, 16 * MS);
        push(&mut g, 1, 7, 16 * MS);
        for b in [0, 1, 2] {
            assert_eq!(push(&mut g, b, 8, 8 * MS), Pushed::Added);
        }
        // Set 8 is whole and board 2 will not send 7 any more: both close, in order.
        assert_eq!(push(&mut g, 1, 8, 9 * MS), Pushed::Duplicate);
        g.poll(at(8, 9 * MS), &mut out);
        assert_eq!(out.iter().map(|s| s.k).collect::<Vec<_>>(), [7, 8]);
        assert_eq!(g.stats().duplicate, 1);
        assert_eq!(g.deadline(), None);
    }
}
