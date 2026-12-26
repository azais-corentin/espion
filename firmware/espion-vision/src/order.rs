//! Which of a frame's blobs to measure ([`crate::refine`]), and in what order: the brightest first.
//!
//! Measuring takes longer than finding, and a frame with much dim light (clothes, a lit wall) has
//! more blobs than there is time for. In the detector's order, from the top of the picture down, the
//! markers low in the picture would go; the brightest first, only the dim ones do.
//!
//! The measure moves to the light around a blob, so a dim blob next to a marker can end on the
//! marker. [`same_light`] tells, once the marker itself is measured.

use crate::{
    Blob,
    refine::{SUBPIXEL, Spot},
};

/// Most blobs of a frame.
const BLOBS: usize = 256;

/// Gives a frame's blobs one at a time, the brightest first.
#[derive(Clone, Debug, Default)]
pub struct Brightest {
    /// A bit for each blob given.
    given: [u32; BLOBS / 32],
}

impl Brightest {
    /// None given yet.
    pub const fn new() -> Self {
        Self {
            given: [0; BLOBS / 32],
        }
    }

    /// The index in `blobs` of the brightest one that `keep` takes and that was not given yet, the
    /// first of equals; `None` when there is none left. `blobs` is the same at every call, at most 256.
    #[cfg_attr(feature = "ram", unsafe(link_section = ".rwtext"))]
    pub fn next(&mut self, blobs: &[Blob], keep: impl Fn(&Blob) -> bool) -> Option<u8> {
        let mut best: Option<(usize, u8)> = None;
        for (i, b) in blobs.iter().enumerate().take(BLOBS) {
            if best.is_some_and(|(_, peak)| b.peak <= peak) || !keep(b) {
                continue;
            }
            if self
                .given
                .get(i / 32)
                .is_some_and(|g| g >> (i % 32) & 1 == 0)
            {
                best = Some((i, b.peak));
            }
        }
        let (i, _) = best?;
        if let Some(g) = self.given.get_mut(i / 32) {
            *g |= 1 << (i % 32);
        }
        Some(i as u8)
    }
}

/// Whether `spot` is one of `measured` again: their centres less than a pixel apart, which two
/// markers told apart never are.
#[cfg_attr(feature = "ram", unsafe(link_section = ".rwtext"))]
pub fn same_light(measured: &[Spot], spot: &Spot) -> bool {
    measured
        .iter()
        .any(|m| m.x.abs_diff(spot.x) < SUBPIXEL && m.y.abs_diff(spot.y) < SUBPIXEL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brightest_come_first_and_each_once() {
        let mut blobs = [Blob::default(); BLOBS];
        for (i, b) in blobs.iter_mut().enumerate() {
            // Every peak four times over, scattered.
            b.peak = (i * 37 % 64) as u8;
            b.area = i as u16;
        }
        let mut order = Brightest::new();
        let keep = |b: &Blob| b.area != 7;
        let mut last = (u8::MAX, 0);
        let mut n = 0;
        while let Some(i) = order.next(&blobs, keep) {
            let b = &blobs[usize::from(i)];
            assert!(keep(b));
            assert!(b.peak < last.0 || b.peak == last.0 && i > last.1);
            last = (b.peak, i);
            n += 1;
        }
        assert_eq!(n, BLOBS - 1);
    }
}
