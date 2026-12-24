//! What the next start gets to know: a crash report, the end of the log and the count of crash
//! restarts in a row, in LP RAM. It keeps its contents across a software or watchdog reset
//! (checked on the three boards), not across a power cut or RESET.
//!
//! The formats are `espion_ota::crash`'s: another image may read what this one wrote.

use core::cell::RefCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use critical_section::Mutex;
use esp_hal::rtc_cntl::SocResetReason;
use espion_ota::crash::{self, Loop, Report};

/// Bytes for the crash report.
const REPORT_LEN: usize = 14 * 1024;
/// Bytes of log text kept for a restart that leaves no report (a watchdog's).
const TAIL_LEN: usize = 4096;
/// Bytes written to it at once, with the interrupts masked.
const TAIL_CHUNK: usize = 16;

/// The layout is fixed: an older or newer image reads it. A field's meaning changes only
/// with [`MAGIC`].
#[repr(C, align(4))]
struct Kept {
    magic: u32,
    /// [`Loop::to_word`].
    crashes: u32,
    /// The build that wrote the tail.
    build: [u8; 32],
    /// Its uptime at the last line, ms.
    uptime_ms: u32,
    /// Bytes ever written to `tail`, modulo 2³².
    written: u32,
    tail: [u8; TAIL_LEN],
    report: [u8; REPORT_LEN],
}

const MAGIC: u32 = 0x3150_454B;

/// In LP RAM. The start-up code clears it after a power-on only.
#[unsafe(link_section = ".rtc_fast.persistent")]
static mut KEPT: core::mem::MaybeUninit<Kept> = core::mem::MaybeUninit::uninit();

static ACCESS: Mutex<RefCell<()>> = Mutex::new(RefCell::new(()));
/// Bytes of the report of an earlier run; 0: none. Worked out once: its CRC takes too long to
/// check with interrupts masked at every request.
static REPORT_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Runs `f` on the kept memory. `None` from inside itself.
fn with<R>(f: impl FnOnce(&mut Kept) -> R) -> Option<R> {
    critical_section::with(|cs| {
        let _guard = ACCESS.borrow(cs).try_borrow_mut().ok()?;
        // SAFETY: the critical section and the borrow above make this the only reference.
        // `Kept` holds integers only, so any memory contents are a valid value.
        Some(f(unsafe { &mut *(&raw mut KEPT).cast::<Kept>() }))
    })
}

/// What [`boot`] found.
pub struct Boot {
    /// The restart was a crash's: a panic or a watchdog.
    pub crashed: bool,
    /// Crash restarts in a row, this one included.
    pub crashes: Loop,
}

/// At boot, before anything is logged: takes stock of the previous run and starts this one's log
/// tail. A watchdog restart, which could not leave a report, gets one from the log tail.
pub fn boot(reset: Option<SocResetReason>, build: &[u8; 32]) -> Boot {
    let watchdog = matches!(
        reset,
        Some(
            SocResetReason::CoreRtcWdt
                | SocResetReason::SysRtcWdt
                | SocResetReason::Cpu0RtcWdt
                | SocResetReason::CoreMwdt0
                | SocResetReason::CoreMwdt1
                | SocResetReason::Cpu0Mwdt0
                | SocResetReason::Cpu0Mwdt1
                | SocResetReason::SysSuperWdt
        )
    );
    with(|k| {
        if k.magic != MAGIC {
            k.magic = MAGIC;
            k.crashes = 0;
            k.written = 0;
            k.report[..4].fill(0);
        }
        if watchdog {
            save(
                k,
                b"watchdog: the firmware hung",
                &[0; crash::REGISTERS],
                &[],
            );
        }
        let panicked = k.crashes & PANICKED == PANICKED;
        let crashed = watchdog || panicked;
        let crashes =
            Loop::from_word(k.crashes ^ if panicked { PANICKED } else { 0 }).boot(crashed);
        k.crashes = crashes.to_word();
        k.build = *build;
        k.written = 0;
        let bytes = crash::length(&k.report).unwrap_or(0);
        REPORT_BYTES.store(bytes, Ordering::Relaxed);
        Boot { crashed, crashes }
    })
    .unwrap_or(Boot {
        crashed: false,
        crashes: Loop { crashes: 0 },
    })
}

/// Set in the count by a panic. [`Loop::to_word`] leaves this bit clear (its last byte is `L`).
const PANICKED: u32 = 0x8000_0000;

/// Forgets the crash restarts: the image has run long enough, or gives way to another.
pub fn clear_crashes() {
    with(|k| k.crashes = Loop { crashes: 0 }.to_word());
}

/// Crash restarts in a row.
pub fn crashes() -> u8 {
    with(|k| Loop::from_word(k.crashes).crashes).unwrap_or(0)
}

/// Adds a log line to the tail, a few bytes at a time: LP RAM is slow, and the interrupts wait
/// meanwhile. A line logged by one of them in between ends up inside this one.
pub fn log_line(uptime_ms: u32, level: &str, text: &str) {
    with(|k| k.uptime_ms = uptime_ms);
    let parts = [level, " - ", text, "\n"];
    for bytes in parts.iter().flat_map(|s| s.as_bytes().chunks(TAIL_CHUNK)) {
        with(|k| {
            let at = k.written as usize % TAIL_LEN;
            let (now, wrapped) = bytes.split_at(bytes.len().min(TAIL_LEN - at));
            k.tail[at..][..now.len()].copy_from_slice(now);
            k.tail[..wrapped.len()].copy_from_slice(wrapped);
            k.written = k.written.wrapping_add(bytes.len() as u32);
        });
    }
}

/// Writes the report of a crash (or of an image given up) with the log's end.
fn save(k: &mut Kept, message: &[u8], registers: &[u32; crash::REGISTERS], stack: &[u8]) {
    // The tail in order: rotated in place, its oldest byte first.
    let len = (k.written as usize).min(TAIL_LEN);
    if k.written as usize > TAIL_LEN {
        k.tail.rotate_left(k.written as usize % TAIL_LEN);
        k.written = TAIL_LEN as u32;
    }
    let report = Report {
        build: k.build,
        uptime_ms: k.uptime_ms,
        registers: *registers,
        message,
        log: &k.tail[..len],
        stack,
    };
    report.encode(&mut k.report);
}

/// Saves the report of a panic; the restart after it counts as a crash.
pub fn panicked(message: &[u8], registers: &[u32; crash::REGISTERS], stack: &[u8]) {
    with(|k| {
        save(k, message, registers, stack);
        k.crashes |= PANICKED;
    });
}

/// Saves why the firmware restarts on purpose into the previous image. Not a crash.
pub fn gave_up(message: &str) {
    with(|k| save(k, message.as_bytes(), &[0; crash::REGISTERS], &[]));
}

/// Copies the saved report from `offset` on into `out`: its whole length (0: none) and the bytes
/// copied.
pub fn report(offset: usize, out: &mut [u8]) -> (usize, usize) {
    with(|k| {
        let total = REPORT_BYTES.load(Ordering::Relaxed);
        let part = k.report[..total].get(offset..).unwrap_or(&[]);
        let n = part.len().min(out.len());
        out[..n].copy_from_slice(&part[..n]);
        (total, n)
    })
    .unwrap_or((0, 0))
}

/// Forgets the saved report.
pub fn clear_report() {
    with(|k| {
        k.report[..4].fill(0);
        REPORT_BYTES.store(0, Ordering::Relaxed);
    });
}
