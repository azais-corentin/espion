//! The boards' live pictures: the frames of the camera stream put back together from
//! their chunks (`docs/protocol.md`, "Frame chunks"), each with the blobs the board found in
//! that same frame, and what the video takes of the network.
//!
//! A picture is kept as it came: whoever shows it decodes it ([`Whole::pixels`]), and only the newest is kept, so a slow window skips pictures instead of falling behind.

use std::{collections::VecDeque, sync::Arc};

use espion_proto::cam::{Blob, DARK_EVERY, Encoding, FrameChunk, WIRE_OVERHEAD, chunk_count};

use crate::jpeg::{self, JpegError};

/// Blob sets kept to be paired with the picture of their frame, which arrives after them: more
/// than the frames a picture is behind.
const RECENT: usize = 16;
/// A picture or blobs older than this are no longer live.
const LIVE_NS: u64 = 1_000_000_000;
/// The period the rates are counted over.
const RATE_NS: u64 = 1_000_000_000;
/// A chunk at most this many frames behind the newest is late; further behind, the board's
/// counter started over (it restarted).
const LATE: u32 = 64;

/// The blobs of one frame, as the board sent them.
#[derive(Debug, Clone, PartialEq)]
pub struct Spots {
    /// The board's frame number.
    pub frame: u32,
    /// The frame's size, px.
    pub width: u16,
    pub height: u16,
    pub blobs: Vec<Blob>,
    /// The boards left it dark, to see the ambient light ([`FrameBlobs::DARK`]).
    ///
    /// [`FrameBlobs::DARK`]: espion_proto::cam::FrameBlobs::DARK
    pub dark: bool,
    /// When it arrived (host clock).
    pub at_ns: u64,
}

/// A frame's picture put back together from its chunks.
#[derive(Clone, PartialEq)]
pub struct Whole {
    /// The board's frame number.
    pub frame: u32,
    /// The board's settings generation it was taken with.
    pub generation: u32,
    /// The board's capture time, µs since its boot.
    pub timestamp_us: u64,
    /// How [`data`](Self::data) holds the pixels.
    pub encoding: Encoding,
    /// Its size, px.
    pub width: u16,
    pub height: u16,
    /// The JPEG file, or the pixels.
    pub data: Vec<u8>,
}

impl Whole {
    /// Its pixels, 8 bits each, into `out`.
    pub fn pixels(&self, out: &mut Vec<u8>) -> Result<(), JpegError> {
        if self.encoding == Encoding::Jpeg {
            return jpeg::decode(&self.data, self.width, self.height, out);
        }
        out.clear();
        out.extend_from_slice(&self.data);
        Ok(())
    }
}

impl std::fmt::Debug for Whole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} of frame {}", self.encoding, self.frame)
    }
}

/// One whole picture, as shown.
#[derive(Clone, PartialEq)]
pub struct Picture {
    pub whole: Whole,
    /// The same frame's blobs, if they arrived.
    pub spots: Option<Arc<Spots>>,
    /// When its last chunk arrived (host clock).
    pub at_ns: u64,
}

impl std::ops::Deref for Picture {
    type Target = Whole;

    fn deref(&self) -> &Whole {
        &self.whole
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Picture {} ({}x{}, {:?}, {} bytes)",
            self.frame,
            self.width,
            self.height,
            self.encoding,
            self.data.len()
        )
    }
}

/// What a board's video did since the start, and in the last whole second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoHealth {
    /// Bytes on the wire, every header included.
    pub bytes: u64,
    /// Pictures received whole.
    pub whole: u64,
    /// Pictures begun and never finished: a datagram was lost.
    pub cut: u64,
    /// The last second's bandwidth on the wire, kbit/s.
    pub kbps: u32,
    /// The last second's whole pictures.
    pub fps: u32,
}

/// The picture being put together.
struct Partial {
    whole: Whole,
    /// One bit per chunk received.
    have: Vec<u64>,
    missing: u32,
}

/// Puts one board's pictures back together, one at a time.
#[derive(Default)]
pub struct Assembler {
    partial: Option<Partial>,
    /// The newest frame number a chunk had.
    newest: Option<u32>,
    /// Pictures begun and never finished: a datagram was lost.
    pub cut: u64,
}

impl Assembler {
    /// A chunk; the picture it completes, if it does. RAW10 pictures are left out: nothing asks for
    /// them.
    pub fn chunk(&mut self, c: &FrameChunk<'_>) -> Option<Whole> {
        if c.encoding == Encoding::Raw10 {
            return None;
        }
        let same = self.partial.as_ref().is_some_and(|p| {
            let w = &p.whole;
            (w.frame, w.generation, w.encoding, w.data.len())
                == (c.frame, c.generation, c.encoding, c.frame_len as usize)
        });
        if !same {
            if self.newest.is_some_and(|n| n.wrapping_sub(c.frame) < LATE) {
                return None;
            }
            // Another generation: the board gave the frame up for a change of settings.
            if self
                .partial
                .take()
                .is_some_and(|p| p.whole.generation == c.generation)
            {
                self.cut += 1;
            }
            let chunks = chunk_count(c.frame_len);
            self.newest = Some(c.frame);
            self.partial = Some(Partial {
                whole: Whole {
                    frame: c.frame,
                    generation: c.generation,
                    timestamp_us: c.timestamp_us,
                    encoding: c.encoding,
                    width: c.width,
                    height: c.height,
                    data: vec![0; c.frame_len as usize],
                },
                have: vec![0; chunks.div_ceil(64) as usize],
                missing: chunks,
            });
        }
        let p = self.partial.as_mut()?;
        let (word, bit) = (c.index() as usize / 64, 1 << (c.index() % 64));
        if p.have[word] & bit != 0 {
            return None;
        }
        p.have[word] |= bit;
        p.missing -= 1;
        // `Message::decode` checked the chunk against the frame's length.
        let at = c.offset as usize;
        p.whole.data[at..at + c.data.len()].copy_from_slice(c.data);
        if p.missing > 0 {
            return None;
        }
        self.partial.take().map(|p| p.whole)
    }
}

/// One board's video.
#[derive(Default)]
pub struct Video {
    assembler: Assembler,
    recent: VecDeque<Arc<Spots>>,
    /// The last frame known to be dark.
    dark: Option<u32>,
    picture: Option<Arc<Picture>>,
    health: VideoHealth,
    /// Where the current rate period started: its time, the bytes and whole pictures then.
    period: Option<(u64, u64, u64)>,
}

impl Video {
    /// The newest whole picture, while live.
    pub fn picture(&self) -> Option<&Arc<Picture>> {
        self.picture.as_ref()
    }

    /// The newest frame's blobs, while live.
    pub fn spots(&self) -> Option<&Arc<Spots>> {
        self.recent.back()
    }

    pub fn health(&self) -> VideoHealth {
        self.health
    }

    /// A frame's blobs.
    pub fn blobs(&mut self, s: Spots) {
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        if s.dark {
            self.dark = Some(s.frame);
        }
        self.recent.push_back(Arc::new(s));
    }

    /// Whether a frame whose blobs did not arrive is dark: every [`DARK_EVERY`]th is, while the
    /// last ones were.
    fn dark_by_turn(&self, frame: u32) -> bool {
        self.dark.is_some_and(|d| {
            let since = u64::from(frame.wrapping_sub(d));
            since <= 3 * DARK_EVERY && since.is_multiple_of(DARK_EVERY)
        })
    }

    /// A chunk, arrived at `at_ns` in a datagram of `datagram` bytes.
    pub fn chunk(&mut self, at_ns: u64, c: &FrameChunk<'_>, datagram: usize) {
        self.health.bytes += datagram as u64 + WIRE_OVERHEAD as u64;
        self.period.get_or_insert((at_ns, 0, 0));
        let whole = self.assembler.chunk(c);
        self.health.cut = self.assembler.cut;
        let Some(whole) = whole else {
            return;
        };
        self.health.whole += 1;
        let spots = self.recent.iter().find(|s| s.frame == whole.frame).cloned();
        // A dark frame among the lit ones would only blink.
        if spots
            .as_ref()
            .map_or_else(|| self.dark_by_turn(whole.frame), |s| s.dark)
        {
            return;
        }
        self.picture = Some(Arc::new(Picture {
            whole,
            spots,
            at_ns,
        }));
    }

    /// Time passed: the rates of a period that ended; a picture or blobs too old are dropped.
    pub fn tick(&mut self, now_ns: u64) {
        let old = |at_ns: u64| now_ns.saturating_sub(at_ns) > LIVE_NS;
        if self.picture.as_ref().is_some_and(|p| old(p.at_ns)) {
            self.picture = None;
        }
        if self.recent.back().is_some_and(|s| old(s.at_ns)) {
            self.recent.clear();
        }
        let h = &mut self.health;
        if let Some((start, bytes, whole)) = self.period {
            let ns = now_ns.saturating_sub(start);
            if ns >= RATE_NS {
                let per_s = |n: u64, unit: u64| {
                    let r = (u128::from(n) * 1_000_000_000 + u128::from(ns) / 2)
                        / (u128::from(ns) * u128::from(unit));
                    u32::try_from(r).unwrap_or(u32::MAX)
                };
                h.kbps = per_s((h.bytes - bytes) * 8, 1000);
                h.fps = per_s(h.whole - whole, 1);
                self.period = Some((now_ns, h.bytes, h.whole));
            }
        }
    }
}

/// How bright a picture is: the level 99 % of its pixels are at or below, so a small lamp in it
/// does not count.
pub fn level(pixels: &[u8]) -> u8 {
    let mut counts = [0usize; 256];
    for &p in pixels {
        counts[usize::from(p)] += 1;
    }
    let mut left = pixels.len() / 100;
    for (l, &n) in counts.iter().enumerate().rev() {
        if n > left {
            return l as u8;
        }
        left -= n;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use espion_proto::cam::CHUNK_MAX;

    fn send(v: &mut Video, at_ns: u64, frame: u32, file: &[u8], skip: &[usize]) {
        for (i, data) in file.chunks(CHUNK_MAX).enumerate() {
            if skip.contains(&i) {
                continue;
            }
            let c = FrameChunk {
                frame,
                generation: 1,
                encoding: Encoding::Jpeg,
                width: 640,
                height: 400,
                timestamp_us: 0,
                frame_len: file.len() as u32,
                offset: (i * CHUNK_MAX) as u32,
                data,
            };
            v.chunk(at_ns, &c, data.len() + 30);
        }
    }

    fn spots(frame: u32, at_ns: u64) -> Spots {
        Spots {
            frame,
            width: 640,
            height: 400,
            blobs: Vec::new(),
            dark: false,
            at_ns,
        }
    }

    #[test]
    fn a_picture_comes_whole_with_its_own_frames_blobs() {
        let file: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let mut v = Video::default();
        v.blobs(spots(7, 0));
        v.blobs(spots(8, 0));
        v.blobs(spots(9, 0));
        send(&mut v, 10, 8, &file, &[]);
        let p = v.picture().unwrap();
        assert_eq!((p.frame, &p.data), (8, &file));
        assert_eq!(p.spots.as_ref().unwrap().frame, 8);
        // Its chunks again: already done.
        send(&mut v, 11, 8, &file, &[]);
        assert_eq!((v.health().whole, v.health().cut), (1, 0));
    }

    #[test]
    fn a_dark_frames_picture_is_not_shown() {
        let file = vec![7u8; 3000];
        let mut v = Video::default();
        for frame in 1..=2 {
            v.blobs(Spots {
                dark: frame == 2,
                ..spots(frame, 0)
            });
            send(&mut v, u64::from(frame), frame, &file, &[]);
        }
        assert_eq!(v.picture().unwrap().frame, 1);
        assert_eq!((v.health().whole, v.health().cut), (2, 0));
        // The next dark one, its blobs lost; then the one after it.
        send(&mut v, 3, 122, &file, &[]);
        assert_eq!(v.picture().unwrap().frame, 1);
        send(&mut v, 4, 123, &file, &[]);
        assert_eq!(v.picture().unwrap().frame, 123);
        // None was dark for long: the LEDs are off.
        send(&mut v, 5, 482, &file, &[]);
        assert_eq!(v.picture().unwrap().frame, 482);
    }

    #[test]
    fn a_picture_missing_a_chunk_is_counted_and_never_shown() {
        let file = vec![7u8; 5000];
        let mut v = Video::default();
        send(&mut v, 0, 1, &file, &[]);
        send(&mut v, 1, 2, &file, &[1]);
        assert_eq!(v.picture().unwrap().frame, 1);
        send(&mut v, 2, 3, &file, &[]);
        assert_eq!(v.picture().unwrap().frame, 3);
        assert_eq!((v.health().whole, v.health().cut), (2, 1));
        // The lost chunk late: frame 2 stays lost, frame 3 stays shown.
        send(&mut v, 3, 2, &file, &[0, 2, 3]);
        assert_eq!(v.picture().unwrap().frame, 3);
        assert_eq!((v.health().whole, v.health().cut), (2, 1));
    }

    #[test]
    fn a_restarted_boards_counter_starts_over() {
        let file = vec![7u8; 3000];
        let mut v = Video::default();
        send(&mut v, 0, 90_000, &file, &[]);
        send(&mut v, 1, 3, &file, &[]);
        assert_eq!(v.picture().unwrap().frame, 3);
    }

    #[test]
    fn the_rates_are_the_last_seconds_and_a_silent_board_has_no_picture() {
        let file = vec![7u8; 2 * CHUNK_MAX];
        let mut v = Video::default();
        for f in 0..60u64 {
            send(&mut v, f * 16_666_667, f as u32, &file, &[]);
        }
        v.tick(1_000_000_000);
        let on_wire = 120 * (CHUNK_MAX as u64 + 30 + WIRE_OVERHEAD as u64);
        assert_eq!(v.health().bytes, on_wire);
        assert_eq!(u64::from(v.health().kbps), (on_wire * 8 + 500) / 1000);
        assert_eq!(v.health().fps, 60);
        assert!(v.picture().is_some());
        v.tick(2_100_000_000);
        assert_eq!((v.health().kbps, v.health().fps), (0, 0));
        assert!(v.picture().is_none());
    }

    #[test]
    fn a_small_lamp_does_not_make_a_picture_bright() {
        let mut dark = vec![10u8; 1000];
        dark[..8].fill(255);
        assert_eq!(level(&dark), 10);
        dark[..20].fill(255);
        assert_eq!(level(&dark), 255);
    }
}
