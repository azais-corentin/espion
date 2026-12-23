//! The log: every line goes into a ring in RAM, from which one task copies it to USB
//! Serial/JTAG and the management service ([`crate::net`]) to the hosts that follow it. So a
//! line costs its caller a copy, not the milliseconds USB takes, and a host that connects late
//! still gets the lines since boot (as many as the ring holds).
//!
//! Logging wakes nobody: a line may come from inside esp-rtos's scheduler, which a wake-up would
//! enter again (it panics). The readers look into the ring every [`LOOK`].
//!
//! Records are `espion_proto::mgmt::Record`s, as they go on the wire. USB keeps the text of
//! esp-println's logger (`INFO - CHECK …`).

use core::cell::RefCell;
use core::fmt::{self, Write as _};
use core::sync::atomic::{AtomicU32, Ordering};

use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_println::Printer;
use espion_proto::mgmt::{Record, append};
use log::{Level, LevelFilter};
use static_cell::ConstStaticCell;

use crate::keep;
use crate::ring::{Cursor, Ring};

/// Bytes of records kept.
const RING: usize = 32 * 1024;
/// The longest text of a line; a longer one is cut and ends in [`CUT`].
const TEXT_MAX: usize = 512;
const CUT: &str = " …";
/// The longest module path sent with a line.
const TARGET_MAX: usize = 64;
/// Room for one record: text, module path, time, level and lengths.
pub const RECORD_MAX: usize = TEXT_MAX + CUT.len() + TARGET_MAX + 16;
/// Module levels set at run time ([`set_level`]).
const LEVELS: usize = 4;
/// How often the readers look for new lines.
pub const LOOK: Duration = Duration::from_millis(20);

/// The level built in (`ESP_LOG`, `.cargo/esp-config.toml`).
const DEFAULT: LevelFilter = match option_env!("ESP_LOG") {
    Some(s) => match s.as_bytes() {
        b"off" => LevelFilter::Off,
        b"error" => LevelFilter::Error,
        b"warn" => LevelFilter::Warn,
        b"debug" => LevelFilter::Debug,
        b"trace" => LevelFilter::Trace,
        _ => LevelFilter::Info,
    },
    None => LevelFilter::Info,
};

/// A module path (or its beginning) and its level.
#[derive(Clone, Copy)]
struct Rule {
    target: [u8; TARGET_MAX],
    len: usize,
    level: LevelFilter,
}

struct State {
    ring: Ring<RING>,
    text: Text,
    record: [u8; RECORD_MAX],
    rules: [Option<Rule>; LEVELS],
}

/// A line's text as it is formatted.
struct Text {
    buf: [u8; TEXT_MAX + CUT.len()],
    len: usize,
}

impl fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.len > TEXT_MAX {
            return Ok(());
        }
        let mut n = s.len().min(TEXT_MAX - self.len);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.buf[self.len..][..n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        if n < s.len() {
            self.buf[self.len..][..CUT.len()].copy_from_slice(CUT.as_bytes());
            // Past TEXT_MAX: nothing more goes in.
            self.len = (self.len + CUT.len()).max(TEXT_MAX + 1);
        }
        Ok(())
    }
}

impl Text {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State {
    ring: Ring::new(),
    text: Text {
        buf: [0; _],
        len: 0,
    },
    record: [0; _],
    rules: [None; _],
}));
/// The USB task's place, for [`flush_usb`]: the number of the next line to print.
static USB_NEXT: AtomicU32 = AtomicU32::new(0);

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        critical_section::with(|cs| {
            STATE
                .borrow(cs)
                .try_borrow()
                .is_ok_and(|s| metadata.level() <= s.level(metadata.target()))
        })
    }

    fn log(&self, record: &log::Record<'_>) {
        let t_ms = Instant::now().as_millis() as u32;
        critical_section::with(|cs| {
            // A line logged while another is being formatted (from inside a `Display`) is lost.
            let Ok(mut state) = STATE.borrow(cs).try_borrow_mut() else {
                return;
            };
            let s = &mut *state;
            if record.level() > s.level(record.target()) {
                return;
            }
            s.text.len = 0;
            let _ = s.text.write_fmt(*record.args());
            let text = s.text.as_str();
            let target = record.target();
            let mut cut = target.len().min(TARGET_MAX);
            while !target.is_char_boundary(cut) {
                cut -= 1;
            }
            let line = Record {
                t_ms,
                level: record.level() as u8,
                target: &target[..cut],
                text,
            };
            if let Some(len) = append(&line, &mut s.record, 0) {
                s.ring.push(&s.record[..len]);
            }
            keep::log_line(t_ms, record.level().as_str(), text);
        });
    }

    fn flush(&self) {}
}

impl State {
    /// The level of `target`: the longest rule that begins it, else the built-in one.
    fn level(&self, target: &str) -> LevelFilter {
        self.rules
            .iter()
            .flatten()
            .filter(|r| target.as_bytes().starts_with(&r.target[..r.len]))
            .max_by_key(|r| r.len)
            .map_or(DEFAULT, |r| r.level)
    }
}

/// Installs the logger. Lines wait in the ring until [`start_usb`]'s task runs.
pub fn init() {
    // The logger is set once, here, before anything logs; a second call would change nothing.
    let _ = log::set_logger(&Logger);
    log::set_max_level(DEFAULT);
}

/// Logs `target` (a module path or its beginning; empty: everything) up to `level` until the
/// next restart. False when the path is too long or [`LEVELS`] others are set.
pub fn set_level(target: &str, level: LevelFilter) -> bool {
    let mut rule = Rule {
        target: [0; _],
        len: target.len(),
        level,
    };
    let Some(to) = rule.target.get_mut(..target.len()) else {
        return false;
    };
    to.copy_from_slice(target.as_bytes());
    critical_section::with(|cs| {
        let mut s = STATE.borrow_ref_mut(cs);
        let same = |r: &Option<Rule>| r.is_some_and(|r| r.target[..r.len] == *target.as_bytes());
        let Some(i) = s
            .rules
            .iter()
            .position(same)
            .or_else(|| s.rules.iter().position(Option::is_none))
        else {
            return false;
        };
        s.rules[i] = Some(rule);
        let max = s.rules.iter().flatten().map(|r| r.level).max();
        log::set_max_level(max.unwrap_or(DEFAULT).max(DEFAULT));
        true
    })
}

/// The place of line `seq` ([`Ring::cursor`]).
pub fn cursor(seq: u32) -> Cursor {
    critical_section::with(|cs| STATE.borrow_ref(cs).ring.cursor(seq))
}

/// Copies the record at `at` ([`Ring::read`]).
pub fn read(at: Cursor, out: &mut [u8]) -> Option<(u32, usize, Cursor)> {
    critical_section::with(|cs| STATE.borrow_ref(cs).ring.read(at, out))
}

/// Whether a record waits at `at`.
pub fn has(at: Cursor) -> bool {
    critical_section::with(|cs| STATE.borrow_ref(cs).ring.has(at))
}

const COLOURS: [&str; 5] = ["\x1b[31m", "\x1b[33m", "\x1b[32m", "\x1b[34m", "\x1b[35m"];
const RESET: &str = "\x1b[0m";

/// The pieces of a record's line on the console.
fn console_line(record: &[u8]) -> Option<[&str; 6]> {
    let r = espion_proto::mgmt::records(record).next()?;
    let i = usize::from(r.level).clamp(1, 5);
    let level = Level::iter().nth(i - 1)?.as_str();
    Some([COLOURS[i - 1], level, " - ", r.text, RESET, "\n"])
}

/// Starts copying the log to USB.
pub fn start_usb(spawner: Spawner) {
    spawner.spawn(usb_task().unwrap());
}

/// Copies the log to USB Serial/JTAG through its 64-byte FIFO, never waiting on the CPU. Without
/// a host the FIFO stays full: the lines wait in the ring, and a monitor opened later gets those
/// still there.
#[embassy_executor::task]
async fn usb_task() -> ! {
    static BUF: ConstStaticCell<[u8; RECORD_MAX]> = ConstStaticCell::new([0; _]);
    let buf = BUF.take();
    let mut at = cursor(0);
    loop {
        let Some((seq, len, next)) = read(at, buf) else {
            Timer::after(LOOK).await;
            continue;
        };
        if seq != at.seq {
            usb_write(b"... log lines lost\n").await;
        }
        for part in console_line(&buf[..len]).iter().flatten() {
            usb_write(part.as_bytes()).await;
        }
        usb_push();
        at = next;
        USB_NEXT.store(at.seq, Ordering::Relaxed);
    }
}

fn usb() -> esp32p4::USB_DEVICE {
    // SAFETY: only the FIFO and its two flags are used, by the USB task and, once nothing else
    // runs, by the panic handler.
    unsafe { esp32p4::USB_DEVICE::steal() }
}

/// Hands the FIFO's bytes to the host's next poll.
fn usb_push() {
    usb().ep1_conf().write(|w| w.wr_done().set_bit());
}

async fn usb_write(bytes: &[u8]) {
    for &b in bytes {
        while usb()
            .ep1_conf()
            .read()
            .serial_in_ep_data_free()
            .bit_is_clear()
        {
            usb_push();
            Timer::after_micros(200).await;
        }
        // SAFETY: any byte is valid.
        usb().ep1().write(|w| unsafe { w.rdwr_byte().bits(b) });
    }
}

/// For the panic handler: prints what the USB task has not, waiting for the host as long as
/// esp-println does.
pub fn flush_usb() {
    static BUF: Mutex<RefCell<[u8; RECORD_MAX]>> = Mutex::new(RefCell::new([0; _]));
    critical_section::with(|cs| {
        // The panic may come from inside the logger.
        let (Ok(state), Ok(mut buf)) = (
            STATE.borrow(cs).try_borrow(),
            BUF.borrow(cs).try_borrow_mut(),
        ) else {
            return;
        };
        let mut at = state.ring.cursor(USB_NEXT.load(Ordering::Relaxed));
        Printer::write_bytes(b"\n");
        while let Some((_, len, next)) = state.ring.read(at, &mut *buf) {
            for part in console_line(&buf[..len]).iter().flatten() {
                Printer::write_bytes(part.as_bytes());
            }
            at = next;
        }
    });
}
