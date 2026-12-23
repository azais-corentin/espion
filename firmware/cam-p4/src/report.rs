//! The bring-up report: one `CHECK` line per check, `EVENT` lines for what happens between
//! checks, and the table of verdicts that the summary and the status LED read.
//!
//! Line format (one line each, so a log can be filtered with `grep`):
//! - `CHECK <id> PASS|FAIL|SKIP|INFO <details>`, with `[covers …]` naming the first-board
//!   checks of `docs/hardware/` it answers;
//! - `EVENT <id> <details>`;
//! - `STATUS …` (built in `main`).

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use critical_section::Mutex;

/// A check's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The hardware did what the design says.
    Pass,
    /// It did not: the details say what was seen.
    Fail,
    /// The check could not run (a part not fitted, a precondition missing).
    Skip,
    /// A reading for a person or a later test to judge.
    Info,
}

impl Verdict {
    /// The word in the log line.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
            Self::Info => "INFO",
        }
    }

    /// `Pass` when `ok`, else `Fail`.
    pub const fn of(ok: bool) -> Self {
        if ok { Self::Pass } else { Self::Fail }
    }
}

/// Most checks the table holds; a check past it is still logged, only left out of the
/// summary.
const MAX_CHECKS: usize = 48;

#[derive(Clone, Copy)]
struct Entry {
    id: &'static str,
    verdict: Verdict,
}

struct Table {
    entries: [Option<Entry>; MAX_CHECKS],
    len: usize,
}

static TABLE: Mutex<RefCell<Table>> = Mutex::new(RefCell::new(Table {
    entries: [None; MAX_CHECKS],
    len: 0,
}));
static FAILED: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);

/// Records a verdict in the table (the `check!` macro logs the line and calls this). A check
/// run again (a re-link, a second soak) replaces its earlier verdict.
pub fn record(id: &'static str, verdict: Verdict) {
    if verdict == Verdict::Fail {
        FAILED.store(true, Ordering::Relaxed);
    }
    critical_section::with(|cs| {
        let mut t = TABLE.borrow_ref_mut(cs);
        let len = t.len;
        if let Some(e) = t.entries[..len].iter_mut().flatten().find(|e| e.id == id) {
            e.verdict = verdict;
        } else if len < MAX_CHECKS {
            t.entries[len] = Some(Entry { id, verdict });
            t.len = len + 1;
        }
    });
}

/// Every check so far, in order.
pub fn each(mut f: impl FnMut(&'static str, Verdict)) {
    critical_section::with(|cs| {
        let t = TABLE.borrow_ref(cs);
        for e in t.entries[..t.len].iter().flatten() {
            f(e.id, e.verdict);
        }
    });
}

/// Whether any check failed so far.
pub fn any_failed() -> bool {
    FAILED.load(Ordering::Relaxed)
}

/// Whether the boot sequence has finished (the summary was printed).
pub fn sequence_done() -> bool {
    DONE.load(Ordering::Relaxed)
}

/// The boot sequence's length, in ms: set by [`finish`].
static TOOK_MS: AtomicU32 = AtomicU32::new(0);

/// Marks the boot sequence done and prints its summary.
pub fn finish() {
    let ms = embassy_time::Instant::now().as_millis();
    TOOK_MS.store(ms as u32, Ordering::Relaxed);
    DONE.store(true, Ordering::Relaxed);
    summary();
}

/// Prints the summary of every check so far.
pub fn summary() {
    let (mut pass, mut fail, mut skip, mut info) = (0u32, 0u32, 0u32, 0u32);
    log::info!("SUMMARY begin");
    critical_section::with(|cs| {
        let t = TABLE.borrow_ref(cs);
        for e in t.entries[..t.len].iter().flatten() {
            match e.verdict {
                Verdict::Pass => pass += 1,
                Verdict::Fail => fail += 1,
                Verdict::Skip => skip += 1,
                Verdict::Info => info += 1,
            }
            log::info!("SUMMARY {:<20} {}", e.id, e.verdict.as_str());
        }
    });
    log::info!(
        "SUMMARY end: {pass} pass, {fail} fail, {skip} skip, {info} info in {} ms -> {}",
        TOOK_MS.load(Ordering::Relaxed),
        if fail == 0 {
            "BOARD OK"
        } else {
            "BOARD FAILED"
        }
    );
}

/// Logs `CHECK <id> <verdict> <details> [covers <c>]` and records the verdict.
///
/// `check!(Verdict::Pass, "chip.rev", "MCU", "v{}.{}", major, minor)`
#[macro_export]
macro_rules! check {
    ($verdict:expr, $id:literal, $covers:literal, $($arg:tt)+) => {
        $crate::report::check_line($id, $covers, $verdict, format_args!($($arg)+))
    };
}

/// Logs `EVENT <id> <details>`.
#[macro_export]
macro_rules! event {
    ($id:literal, $($arg:tt)+) => {
        $crate::report::event_line($id, format_args!($($arg)+))
    };
}

/// The line [`check!`] logs, and the verdict it records. Out of line: each call site only
/// builds its `Arguments`, so the many checks of one function don't each inline log's record
/// (the crate denies `clippy::large_stack_frames`).
#[inline(never)]
pub fn check_line(
    id: &'static str,
    covers: &'static str,
    verdict: Verdict,
    details: core::fmt::Arguments<'_>,
) {
    if verdict == Verdict::Fail {
        log::error!(
            "CHECK {id} {} {details} [covers {covers}]",
            verdict.as_str()
        );
    } else {
        log::info!(
            "CHECK {id} {} {details} [covers {covers}]",
            verdict.as_str()
        );
    }
    record(id, verdict);
}

/// The line [`event!`] logs.
#[inline(never)]
pub fn event_line(id: &'static str, details: core::fmt::Arguments<'_>) {
    log::info!("EVENT {id} {details}");
}
