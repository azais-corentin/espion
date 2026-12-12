//! The soak datagram: a header naming the run and the sequence number, then a payload whose
//! every byte follows from (run, sequence number), so an echo is checked byte for byte without
//! keeping a copy of what was sent. The datagram's size follows from them too.
//!
//! Layout, little-endian:
//!
//! | Bytes | Field |
//! |---|---|
//! | 0..4 | magic `EBS1` |
//! | 4..8 | run id |
//! | 8..12 | sequence number |
//! | 12..16 | datagram length |
//! | 16..20 | check: FNV-1a of bytes 0..16 |
//! | 20.. | payload: SplitMix64 keyed by (run, sequence number) |
//!
//! The check tells a damaged sequence number or length apart from a damaged payload: a datagram
//! whose header fails it is not attributed to any sequence number.

use std::{fmt, str::FromStr};

use espion_proto::cam::MAX_DATAGRAM;

/// The first four bytes of every soak datagram.
pub const MAGIC: [u8; 4] = *b"EBS1";

/// Bytes of the header; the smallest datagram is this long.
pub const HEADER_LEN: usize = 20;

/// Offset reported when the header's check fails while magic and run id are intact: the
/// sequence number, the length or the check itself differ, and which one is unknown.
pub const HEADER_FIELDS_OFFSET: usize = 8;

/// Salts that keep the size stream apart from the payload stream of the same datagram.
const PAYLOAD_SALT: u64 = 0x6573_7069_6f6e_0001;
const SIZE_SALT: u64 = 0x6573_7069_6f6e_0002;

/// SplitMix64 (Steele, Lea and Flood, "Fast splittable pseudorandom number generators", 2014):
/// one 64-bit state, every seed gives a full-period stream.
struct SplitMix(u64);

impl SplitMix {
    fn keyed(run: u32, seq: u32, salt: u64) -> Self {
        Self((u64::from(run) << 32 | u64::from(seq)) ^ salt)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// FNV-1a, 32 bits.
fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// The range of datagram sizes (UDP payload bytes, both ends included) a soak draws from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    min: usize,
    max: usize,
}

impl Sizes {
    /// `min..=max`, refused unless `HEADER_LEN <= min <= max <= MAX_DATAGRAM` (1452: a
    /// 1500-byte IPv6 packet, never fragmented).
    pub fn new(min: usize, max: usize) -> Result<Self, String> {
        if min < HEADER_LEN {
            return Err(format!("sizes start at {HEADER_LEN} bytes (the header)"));
        }
        if max > MAX_DATAGRAM {
            return Err(format!(
                "sizes end at {MAX_DATAGRAM} bytes (a 1500-byte IPv6 packet)"
            ));
        }
        if min > max {
            return Err(format!("empty size range {min}..{max}"));
        }
        Ok(Self { min, max })
    }

    pub fn min(self) -> usize {
        self.min
    }

    pub fn max(self) -> usize {
        self.max
    }

    /// The size of datagram `seq` of run `run`: uniform over the range.
    pub fn pick(self, run: u32, seq: u32) -> usize {
        let span = (self.max - self.min + 1) as u64;
        self.min + (SplitMix::keyed(run, seq, SIZE_SALT).next() % span) as usize
    }
}

impl Default for Sizes {
    fn default() -> Self {
        Self {
            min: 64,
            max: MAX_DATAGRAM,
        }
    }
}

/// `MIN..MAX` (both included) or a single size `N`.
impl FromStr for Sizes {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let num = |t: &str| {
            t.trim()
                .parse::<usize>()
                .map_err(|_| format!("not a size: {t:?} (expected MIN..MAX or N)"))
        };
        match s.split_once("..") {
            Some((a, b)) => Self::new(num(a)?, num(b)?),
            None => {
                let n = num(s)?;
                Self::new(n, n)
            }
        }
    }
}

impl fmt::Display for Sizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.min, self.max)
    }
}

/// Where an echo first differs from what was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Corrupt {
    /// The datagram's sequence number; `None` when its header is damaged, so the number can't
    /// be trusted.
    pub seq: Option<u32>,
    /// The first byte that differs from the datagram it claims to be (for a damaged sequence
    /// number, length or check: [`HEADER_FIELDS_OFFSET`]). A datagram cut short or grown
    /// reports the first byte missing or extra.
    pub offset: usize,
}

impl fmt::Display for Corrupt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.seq {
            Some(seq) => write!(f, "seq {seq}, first differing byte {}", self.offset),
            None if self.offset == HEADER_FIELDS_OFFSET => write!(
                f,
                "header damaged (sequence number, length or check, bytes 8..20)"
            ),
            None => write!(f, "header damaged, first differing byte {}", self.offset),
        }
    }
}

/// Writes datagram `seq` of run `run` into `buf`, as long as `buf`.
///
/// # Panics
///
/// If `buf` is shorter than [`HEADER_LEN`] or longer than `u32::MAX`.
pub fn fill(run: u32, seq: u32, buf: &mut [u8]) {
    let len = u32::try_from(buf.len()).expect("datagram length fits u32");
    let (header, payload) = buf.split_at_mut(HEADER_LEN);
    header[0..4].copy_from_slice(&MAGIC);
    header[4..8].copy_from_slice(&run.to_le_bytes());
    header[8..12].copy_from_slice(&seq.to_le_bytes());
    header[12..16].copy_from_slice(&len.to_le_bytes());
    let check = fnv1a(&header[..16]);
    header[16..20].copy_from_slice(&check.to_le_bytes());
    let mut rng = SplitMix::keyed(run, seq, PAYLOAD_SALT);
    for chunk in payload.chunks_mut(8) {
        chunk.copy_from_slice(&rng.next().to_le_bytes()[..chunk.len()]);
    }
}

/// Checks an echo against the datagram of run `run` it claims to be: its sequence number, or
/// where it first differs.
pub fn check(run: u32, datagram: &[u8]) -> Result<u32, Corrupt> {
    let n = datagram.len();
    let damaged = |offset| Corrupt { seq: None, offset };
    let mut known = [0u8; 8];
    known[..4].copy_from_slice(&MAGIC);
    known[4..].copy_from_slice(&run.to_le_bytes());
    if let Some(i) = known.iter().zip(datagram).position(|(a, b)| a != b) {
        return Err(damaged(i));
    }
    if n < HEADER_LEN {
        return Err(damaged(n.min(HEADER_FIELDS_OFFSET)));
    }
    let field = |at: usize| u32::from_le_bytes(datagram[at..at + 4].try_into().unwrap());
    if fnv1a(&datagram[..16]) != field(16) {
        return Err(damaged(HEADER_FIELDS_OFFSET));
    }
    let seq = field(8);
    let len = field(12) as usize;
    let corrupt = |offset| Corrupt {
        seq: Some(seq),
        offset,
    };
    let common = n.min(len);
    let mut rng = SplitMix::keyed(run, seq, PAYLOAD_SALT);
    for (i, chunk) in datagram[HEADER_LEN..common].chunks(8).enumerate() {
        let want = rng.next().to_le_bytes();
        if let Some(j) = chunk.iter().zip(want).position(|(a, b)| *a != b) {
            return Err(corrupt(HEADER_LEN + i * 8 + j));
        }
    }
    if n != len {
        return Err(corrupt(common));
    }
    Ok(seq)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn datagram(run: u32, seq: u32, len: usize) -> Vec<u8> {
        let mut buf = vec![0; len];
        fill(run, seq, &mut buf);
        buf
    }

    #[test]
    fn every_size_checks_clean() {
        for len in HEADER_LEN..=MAX_DATAGRAM {
            let d = datagram(7, len as u32, len);
            assert_eq!(check(7, &d), Ok(len as u32), "length {len}");
        }
    }

    #[test]
    fn a_flipped_bit_is_found_where_it_is() {
        let d = datagram(1, 42, 300);
        for offset in 0..d.len() {
            let mut bad = d.clone();
            bad[offset] ^= 0x10;
            let c = check(1, &bad).unwrap_err();
            match offset {
                0..8 => assert_eq!(c, Corrupt { seq: None, offset }),
                8..HEADER_LEN => assert_eq!(
                    c,
                    Corrupt {
                        seq: None,
                        offset: HEADER_FIELDS_OFFSET
                    }
                ),
                _ => assert_eq!(
                    c,
                    Corrupt {
                        seq: Some(42),
                        offset
                    }
                ),
            }
        }
    }

    #[test]
    fn another_run_or_a_cut_echo_is_corrupt() {
        let d = datagram(1, 5, 100);
        assert_eq!(check(2, &d).unwrap_err().seq, None);
        assert_eq!(
            check(1, &d[..60]),
            Err(Corrupt {
                seq: Some(5),
                offset: 60
            })
        );
        let mut long = d.clone();
        long.push(0);
        assert_eq!(
            check(1, &long),
            Err(Corrupt {
                seq: Some(5),
                offset: 100
            })
        );
        assert_eq!(check(1, &d[..12]).unwrap_err().seq, None);
    }

    #[test]
    fn payloads_differ_between_datagrams() {
        let a = datagram(3, 10, 64);
        let b = datagram(3, 11, 64);
        let c = datagram(4, 10, 64);
        assert_ne!(a[HEADER_LEN..], b[HEADER_LEN..]);
        assert_ne!(a[HEADER_LEN..], c[HEADER_LEN..]);
    }

    #[test]
    fn sizes_parse_and_stay_in_range() {
        let s: Sizes = "64..1452".parse().unwrap();
        assert_eq!((s.min(), s.max()), (64, 1452));
        assert_eq!(
            "100".parse::<Sizes>().unwrap(),
            Sizes::new(100, 100).unwrap()
        );
        assert!("10..100".parse::<Sizes>().is_err());
        assert!("64..1453".parse::<Sizes>().is_err());
        assert!("200..100".parse::<Sizes>().is_err());
        assert!("a..b".parse::<Sizes>().is_err());
        let picks: Vec<usize> = (0..10_000).map(|seq| s.pick(9, seq)).collect();
        assert!(picks.iter().all(|p| (64..=1452).contains(p)));
        assert!(picks.contains(&64) && picks.contains(&1452));
        assert_eq!(s.pick(9, 77), s.pick(9, 77));
    }
}
