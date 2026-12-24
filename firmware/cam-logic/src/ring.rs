//! A byte ring of numbered records: the newest ones, the oldest making room. Readers keep their
//! own place, so a slow one loses records and sees it in their numbers.

/// Bytes before each record: its length.
const PREFIX: usize = 2;

/// The ring. `N` is a power of two.
pub struct Ring<const N: usize> {
    buf: [u8; N],
    /// Byte positions, counted on without end; `% N` in `buf`.
    start: u32,
    end: u32,
    /// Number of the oldest record kept, and of the next one.
    first: u32,
    next: u32,
}

/// A reader's place: the next record it wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The record's number.
    pub seq: u32,
    pos: u32,
}

impl<const N: usize> Default for Ring<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Ring<N> {
    /// An empty ring.
    pub const fn new() -> Self {
        assert!(N.is_power_of_two() && N <= 1 << 16);
        Self {
            buf: [0; N],
            start: 0,
            end: 0,
            first: 0,
            next: 0,
        }
    }

    /// Adds a record. One longer than the ring is dropped, but keeps its number.
    pub fn push(&mut self, record: &[u8]) {
        let need = record.len() + PREFIX;
        self.next = self.next.wrapping_add(1);
        if need > N {
            self.start = self.end;
            self.first = self.next;
            return;
        }
        while self.used() + need > N {
            let len = self.len_at(self.start);
            self.start = self.start.wrapping_add((PREFIX + len) as u32);
            self.first = self.first.wrapping_add(1);
        }
        self.append(&(record.len() as u16).to_le_bytes());
        self.append(record);
    }

    fn append(&mut self, bytes: &[u8]) {
        let at = self.end as usize % N;
        let (now, wrapped) = bytes.split_at(bytes.len().min(N - at));
        self.buf[at..][..now.len()].copy_from_slice(now);
        self.buf[..wrapped.len()].copy_from_slice(wrapped);
        self.end = self.end.wrapping_add(bytes.len() as u32);
    }

    fn used(&self) -> usize {
        self.end.wrapping_sub(self.start) as usize
    }

    fn byte(&self, pos: u32) -> u8 {
        self.buf[pos as usize % N]
    }

    fn len_at(&self, pos: u32) -> usize {
        usize::from(u16::from_le_bytes([
            self.byte(pos),
            self.byte(pos.wrapping_add(1)),
        ]))
    }

    /// The place of record `seq`, or of the oldest one kept when it is gone or not made yet.
    pub fn cursor(&self, seq: u32) -> Cursor {
        let mut at = Cursor {
            seq: self.first,
            pos: self.start,
        };
        if seq.wrapping_sub(self.first) <= self.next.wrapping_sub(self.first) {
            while at.seq != seq {
                at = self.after(at);
            }
        }
        at
    }

    fn after(&self, at: Cursor) -> Cursor {
        Cursor {
            seq: at.seq.wrapping_add(1),
            pos: at.pos.wrapping_add((PREFIX + self.len_at(at.pos)) as u32),
        }
    }

    /// Copies the record at `at`, or the oldest one kept if that is gone, into `out`: its number,
    /// its length and the place after it. `None` at the end, or when `out` is too small.
    pub fn read(&self, at: Cursor, out: &mut [u8]) -> Option<(u32, usize, Cursor)> {
        let kept = at.seq.wrapping_sub(self.first) <= self.next.wrapping_sub(self.first);
        let at = if kept {
            at
        } else {
            Cursor {
                seq: self.first,
                pos: self.start,
            }
        };
        if at.seq == self.next {
            return None;
        }
        let len = self.len_at(at.pos);
        let from = at.pos.wrapping_add(PREFIX as u32) as usize % N;
        let (first, wrapped) = out.get_mut(..len)?.split_at_mut(len.min(N - from));
        first.copy_from_slice(&self.buf[from..][..first.len()]);
        wrapped.copy_from_slice(&self.buf[..wrapped.len()]);
        Some((at.seq, len, self.after(at)))
    }

    /// Whether a record waits at `at`.
    pub fn has(&self, at: Cursor) -> bool {
        at.seq != self.next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all<const N: usize>(ring: &Ring<N>, mut at: Cursor) -> Vec<(u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut buf = [0; 64];
        while let Some((seq, len, next)) = ring.read(at, &mut buf) {
            out.push((seq, buf[..len].to_vec()));
            at = next;
        }
        out
    }

    #[test]
    fn keeps_the_newest_records_across_many_wraps() {
        let mut ring = Ring::<64>::new();
        let mut made = Vec::new();
        for i in 0..1000u32 {
            let record = vec![i as u8; (i % 13) as usize];
            ring.push(&record);
            made.push((i, record));
            let kept = all(&ring, ring.cursor(0));
            assert!(made.ends_with(&kept), "after {i}");
            let next = made.len() - kept.len();
            let bytes: usize = kept.iter().map(|(_, r)| r.len() + 2).sum();
            assert!(next == 0 || bytes + made[next - 1].1.len() + 2 > 64);
        }
    }

    #[test]
    fn slow_reader_sees_the_gap() {
        let mut ring = Ring::<32>::new();
        ring.push(b"zero");
        let at = ring.cursor(0);
        for i in 0..20 {
            ring.push(&[i; 6]);
        }
        let (seq, _, _) = ring.read(at, &mut [0; 32]).unwrap();
        assert_eq!(seq, 17);
    }

    #[test]
    fn reader_at_the_end_gets_what_comes_next() {
        let mut ring = Ring::<64>::new();
        ring.push(b"a");
        let mut buf = [0; 8];
        let (_, _, at) = ring.read(ring.cursor(0), &mut buf).unwrap();
        assert!(!ring.has(at));
        assert_eq!(ring.read(at, &mut buf), None);
        ring.push(b"bc");
        assert_eq!(ring.read(at, &mut buf).map(|r| (r.0, r.1)), Some((1, 2)));
        assert_eq!(&buf[..2], b"bc");
    }

    #[test]
    fn cursor_of_a_record_not_made_yet_is_the_oldest() {
        let mut ring = Ring::<64>::new();
        ring.push(b"a");
        ring.push(b"b");
        assert_eq!(ring.cursor(1).seq, 1);
        assert_eq!(ring.cursor(2).seq, 2);
        assert_eq!(ring.cursor(900).seq, 0);
    }

    #[test]
    fn oversized_record_is_dropped_with_its_number() {
        let mut ring = Ring::<16>::new();
        ring.push(b"a");
        ring.push(&[0; 15]);
        ring.push(b"b");
        assert_eq!(all(&ring, ring.cursor(0)), [(2, b"b".to_vec())]);
    }

    #[test]
    fn small_buffer_leaves_the_record() {
        let mut ring = Ring::<64>::new();
        ring.push(b"abcdef");
        assert_eq!(ring.read(ring.cursor(0), &mut [0; 3]), None);
        assert!(ring.has(ring.cursor(0)));
    }
}
