//! What a crash leaves for the next start, in memory a restart does not clear: the crash report
//! and the count of crash restarts in a row.
//!
//! The report is written by one image and may be read by another (a rollback) and by the
//! host, so it is plain bytes with a version: [`HEADER`] bytes of little-endian fields, then
//! the message, the end of the log and the stack.
//!
//! | Offset | Bytes | Field |
//! |---|---|---|
//! | 0 | 4 | [`MAGIC`] |
//! | 4 | 4 | CRC-32 of everything after it |
//! | 8 | 2 | format, [`FORMAT`] |
//! | 10 | 2, 2, 2 | bytes of the message, the log and the stack |
//! | 16 | 32 | build of the image that crashed |
//! | 48 | 4 | time since its boot, ms |
//! | 52 | 4 × 15 | `pc`, `ra`, `sp`, `s0` to `s11` |

/// First word of a report.
pub const MAGIC: u32 = 0x4853_4352;
/// Version of the format.
pub const FORMAT: u16 = 1;
/// Bytes before the message.
pub const HEADER: usize = 52 + 4 * REGISTERS;
/// Registers kept: `pc`, `ra`, `sp`, `s0` to `s11`.
pub const REGISTERS: usize = 15;

/// CRC-32 (IEEE, reflected) of `bytes`, continuing the register value `crc` (0 to start as
/// the ROM's `crc32_le` does from `u32::MAX`; the result is its return value).
pub(crate) fn crc32(bytes: &[u8], crc: u32) -> u32 {
    !bytes.iter().fold(crc, |crc, &b| {
        (0..8).fold(crc ^ u32::from(b), |c, _| {
            if c & 1 == 1 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            }
        })
    })
}

/// A crash report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report<'a> {
    /// Build of the image that crashed.
    pub build: [u8; 32],
    /// Since its boot, ms.
    pub uptime_ms: u32,
    /// `pc`, `ra`, `sp`, `s0` to `s11` where the report was made.
    pub registers: [u32; REGISTERS],
    /// The panic message.
    pub message: &'a [u8],
    /// The last log text.
    pub log: &'a [u8],
    /// Memory from `sp` up.
    pub stack: &'a [u8],
}

impl<'a> Report<'a> {
    /// Writes the report into `buf`; its length. Log and stack are cut to what fits, the log at
    /// its beginning.
    pub fn encode(&self, buf: &mut [u8]) -> Option<usize> {
        let room = buf.len().min(usize::from(u16::MAX)).checked_sub(HEADER)?;
        let message = &self.message[..self.message.len().min(room)];
        let room = room - message.len();
        let log = &self.log[self.log.len() - self.log.len().min(room)..];
        let stack = &self.stack[..self.stack.len().min(room - log.len())];
        buf[..4].copy_from_slice(&MAGIC.to_le_bytes());
        buf[8..10].copy_from_slice(&FORMAT.to_le_bytes());
        for (i, part) in [message, log, stack].into_iter().enumerate() {
            buf[10 + 2 * i..][..2].copy_from_slice(&(part.len() as u16).to_le_bytes());
        }
        buf[16..48].copy_from_slice(&self.build);
        buf[48..52].copy_from_slice(&self.uptime_ms.to_le_bytes());
        for (r, to) in self.registers.iter().zip(buf[52..HEADER].chunks_mut(4)) {
            to.copy_from_slice(&r.to_le_bytes());
        }
        let mut end = HEADER;
        for part in [message, log, stack] {
            buf[end..end + part.len()].copy_from_slice(part);
            end += part.len();
        }
        let crc = crc32(&buf[8..end], u32::MAX);
        buf[4..8].copy_from_slice(&crc.to_le_bytes());
        Some(end)
    }

    /// The report at the start of `bytes`; `None` when there is none or it is damaged.
    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let len = length(bytes)?;
        let head = bytes.first_chunk::<HEADER>()?;
        let word =
            |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let part = |i: usize| usize::from(u16::from_le_bytes([head[10 + 2 * i], head[11 + 2 * i]]));
        let (message, rest) = bytes[HEADER..len].split_at(part(0));
        let (log, stack) = rest.split_at(part(1));
        Some(Self {
            build: *head[16..].first_chunk()?,
            uptime_ms: word(48),
            registers: core::array::from_fn(|i| word(52 + 4 * i)),
            message,
            log,
            stack,
        })
    }
}

/// Length of the whole, undamaged report at the start of `bytes`.
pub fn length(bytes: &[u8]) -> Option<usize> {
    let head = bytes.first_chunk::<HEADER>()?;
    let half = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]);
    let len = HEADER
        + [10, 12, 14]
            .map(half)
            .map(usize::from)
            .iter()
            .sum::<usize>();
    let whole = head[..4] == MAGIC.to_le_bytes()
        && half(8) == FORMAT
        && head[4..8] == crc32(bytes.get(8..len)?, u32::MAX).to_le_bytes();
    whole.then_some(len)
}

/// Crash restarts in a row, each within [`Loop::WINDOW_MS`] of its boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loop {
    /// How many.
    pub crashes: u8,
}

impl Loop {
    /// A crash later than this after its boot starts the count again.
    pub const WINDOW_MS: u32 = 60_000;
    /// This many in a row: the image is given up for the previous one.
    pub const LIMIT: u8 = 5;

    /// The count kept as `word` (0 after power-on or when it is damaged).
    pub fn from_word(word: u32) -> Self {
        let [n, check, m, k] = word.to_le_bytes();
        let sound = check == !n && [m, k] == *b"CL";
        Self {
            crashes: if sound { n } else { 0 },
        }
    }

    /// The word to keep.
    pub fn to_word(self) -> u32 {
        u32::from_le_bytes([self.crashes, !self.crashes, b'C', b'L'])
    }

    /// At boot: counts a restart after a crash (`crashed`), forgets the count otherwise. The
    /// count also goes once the image has run for [`Self::WINDOW_MS`].
    pub fn boot(self, crashed: bool) -> Self {
        Self {
            crashes: if crashed {
                self.crashes.saturating_add(1)
            } else {
                0
            },
        }
    }

    /// Whether the running image should be given up.
    pub fn is_loop(self) -> bool {
        self.crashes >= Self::LIMIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: Report<'static> = Report {
        build: [3; 32],
        uptime_ms: 1234,
        registers: [0x4000_1234; REGISTERS],
        message: b"panicked at src/main.rs:1:2",
        log: b"line 1\nline 2\n",
        stack: &[0xA5; 256],
    };

    #[test]
    fn crc32_is_the_standard_one() {
        assert_eq!(crc32(b"123456789", u32::MAX), 0xCBF4_3926);
    }

    #[test]
    fn report_comes_back() {
        let mut buf = [0; 1024];
        let len = REPORT.encode(&mut buf).unwrap();
        assert_eq!(length(&buf), Some(len));
        assert_eq!(Report::decode(&buf), Some(REPORT));
    }

    #[test]
    fn small_buffer_keeps_the_message_and_the_end_of_the_log() {
        let mut buf = [0; HEADER + REPORT.message.len() + 7];
        REPORT.encode(&mut buf).unwrap();
        let r = Report::decode(&buf).unwrap();
        assert_eq!((r.message, r.log), (REPORT.message, &b"line 2\n"[..]));
        assert!(r.stack.is_empty());
    }

    #[test]
    fn damaged_or_missing_report_is_none() {
        let mut buf = [0; 1024];
        assert_eq!(Report::decode(&buf), None);
        let len = REPORT.encode(&mut buf).unwrap();
        for at in [0, 5, 9, 12, 40, len - 1] {
            let mut bad = buf;
            bad[at] ^= 0x10;
            assert_eq!(Report::decode(&bad), None, "byte {at}");
        }
        assert_eq!(Report::decode(&buf[..len - 1]), None);
    }

    #[test]
    fn fifth_crash_in_a_row_is_a_loop() {
        let mut kept = 0u32;
        for n in 1..=5 {
            let count = Loop::from_word(kept).boot(true);
            assert_eq!(count.is_loop(), n == 5, "crash {n}");
            kept = count.to_word();
        }
        assert_eq!(Loop::from_word(kept).boot(false).crashes, 0);
    }

    #[test]
    fn random_memory_is_no_count() {
        assert_eq!(Loop::from_word(0xFFFF_FFFF).crashes, 0);
        assert_eq!(Loop::from_word(0x1234_5678).crashes, 0);
    }
}
