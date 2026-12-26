//! One frame through the board's detection, as the board does it (`docs/protocol.md`,
//! "Detection"): `espion-vision`'s detector finds the blobs at a threshold, split by their
//! peaks; `refine` measures each on the frame; the background is sampled for the automatic
//! threshold. The board engine's detector thread and the simulation's rendered frames both go
//! through it.

use espion_proto::cam::{Blob, CameraSettings, Format};
use espion_vision::{
    DefaultDetector, Split, Stats,
    auto::{self, Background, Histogram},
    order::{self, Brightest},
    refine,
};

/// Most blobs the detector returns per frame (its capacity, [`DefaultDetector`]).
pub const DETECT_BLOBS: usize = 256;

/// What a frame's detection found besides its blobs.
#[derive(Debug, Clone, Copy)]
pub struct Found {
    /// Blobs found (before the area filter), at most [`DETECT_BLOBS`].
    pub blobs: usize,
    /// The detector's counts: runs, components, items lost beyond its capacity (`overflow`).
    pub stats: Stats,
    /// The frame's background sample.
    pub background: Option<Background>,
}

/// The detector with its buffers, reused from frame to frame.
pub struct FrameDetector {
    detector: Box<DefaultDetector>,
    found: Vec<espion_vision::Blob>,
    n: usize,
    hist: Histogram,
}

impl Default for FrameDetector {
    fn default() -> Self {
        Self {
            detector: Box::default(),
            found: vec![espion_vision::Blob::default(); DETECT_BLOBS],
            n: 0,
            hist: Histogram::new(),
        }
    }
}

impl FrameDetector {
    /// Finds the blobs of frame `raw` (RAW8, or packed RAW10 for a RAW10 sensor, of `c`'s
    /// size) at `threshold` (the format's units), split by their peaks as `split` says, and
    /// samples its background. [`measure`](Self::measure) then measures them.
    pub fn find(&mut self, raw: &[u8], c: &CameraSettings, threshold: u16, split: Split) -> Found {
        let raw10 = c.format == Format::Raw10;
        self.detector.set_split(Some(split));
        self.n = if raw10 {
            self.detector
                .process_frame_raw10(raw, c.width, threshold, &mut self.found)
        } else {
            let t8 = threshold.min(255) as u8;
            self.detector
                .process_frame(raw, c.width, t8, &mut self.found)
        };
        let stats = self.detector.stats();
        self.hist.clear();
        if raw10 {
            auto::sample_raw10(raw, c.width, 0, &mut self.hist);
        } else {
            auto::sample_raw8(raw, c.width, 0, &mut self.hist);
        }
        Found {
            blobs: self.n,
            stats,
            background: Background::from_histogram(&self.hist),
        }
    }

    /// The blobs [`find`](Self::find) found in `raw` whose area is within `areas` (both
    /// inclusive), each measured (centre, width and flux from `refine`; area and peak
    /// from the threshold), into `out` (cleared), the brightest first, with ID 0: the tracker gives
    /// the IDs. One that is two touching markers is two blobs; one whose measure ends on a brighter
    /// one's light, or that does not stand out of what is around it, is left out. Returns how
    /// many the area filter dropped.
    pub fn measure(
        &self,
        raw: &[u8],
        c: &CameraSettings,
        areas: (u16, u16),
        out: &mut Vec<Blob>,
    ) -> usize {
        let raw10 = c.format == Format::Raw10;
        let found = &self.found[..self.n];
        let keep = |b: &espion_vision::Blob| (areas.0..=areas.1).contains(&b.area);
        out.clear();
        let mut spots = Vec::with_capacity(self.n);
        let mut order = Brightest::new();
        while let Some(i) = order.next(found, keep) {
            let b = &found[usize::from(i)];
            let measured = if raw10 {
                refine::refine_raw10(raw, c.width, c.height, b)
            } else {
                refine::refine_raw8(raw, c.width, c.height, b)
            };
            for s in measured.iter() {
                if order::same_light(&spots, s) {
                    continue;
                }
                spots.push(*s);
                out.push(Blob {
                    id: 0,
                    x: s.x,
                    y: s.y,
                    width: s.width,
                    flux: s.flux,
                    area: b.area,
                    peak: b.peak,
                });
            }
        }
        found.iter().filter(|b| !keep(b)).count()
    }
}

/// The split of a frame detected after one whose background median was `median` (8-bit), as
/// the board does: above that background, into blobs of at least `min_area` pixels.
pub fn split(format: Format, median: u8, min_area: u16) -> Split {
    Split {
        background: u16::from(median) << if format == Format::Raw10 { 2 } else { 0 },
        min_area,
    }
}
