//! Ambient IR spots of one camera, learnt from its dark frames.
//!
//! A board turns its LEDs off now and then (`FrameBlobs::DARK`): what it still sees then is
//! not a marker (lamps, sunlight, reflections of other cameras' rings). Each dark frame's
//! blobs are remembered as ambient spots; a lit frame's blob on one of them is masked out of
//! the matching, so two cameras' ambient spots whose rays happen to cross never make a ghost.
//! A spot no dark frame has shown for `keep_frames` is forgotten (a lamp turned off), so a
//! flickering spot stays masked as long as it shows up in some dark frames.

use espion_proto::cam::Blob;

/// How ambient spots are kept.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    /// A blob this close (px) to an ambient spot is masked.
    pub radius_px: f64,
    /// A spot not seen in a dark frame for this many frames is forgotten.
    pub keep_frames: u64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            radius_px: 2.0,
            keep_frames: 600,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Spot {
    x: f64,
    y: f64,
    /// The last dark frame that showed it.
    k: u64,
}

/// One camera's ambient spots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ambient {
    pub params: Params,
    spots: Vec<Spot>,
}

fn centre(b: &Blob) -> (f64, f64) {
    (f64::from(b.x) / 256.0, f64::from(b.y) / 256.0)
}

impl Ambient {
    pub fn new(params: Params) -> Self {
        Self {
            params,
            spots: Vec::new(),
        }
    }

    /// Spots known.
    pub fn len(&self) -> usize {
        self.spots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spots.is_empty()
    }

    /// Dark frame `k`'s blobs.
    pub fn dark(&mut self, k: u64, blobs: &[Blob]) {
        let r2 = self.params.radius_px * self.params.radius_px;
        // Also what a time that started over left ahead of it.
        let keep = self.params.keep_frames;
        self.spots.retain(|s| s.k.abs_diff(k) <= keep);
        for b in blobs {
            let (x, y) = centre(b);
            match self
                .spots
                .iter_mut()
                .find(|s| (s.x - x).powi(2) + (s.y - y).powi(2) <= r2)
            {
                Some(s) => {
                    *s = Spot {
                        x,
                        y,
                        k: s.k.max(k),
                    }
                }
                None => self.spots.push(Spot { x, y, k }),
            }
        }
    }

    /// Which of lit frame `k`'s blobs sit on an ambient spot.
    pub fn mask(&self, k: u64, blobs: &[Blob]) -> Vec<bool> {
        let r2 = self.params.radius_px * self.params.radius_px;
        let keep = self.params.keep_frames;
        blobs
            .iter()
            .map(|b| {
                let (x, y) = centre(b);
                self.spots
                    .iter()
                    .any(|s| s.k.abs_diff(k) <= keep && (s.x - x).powi(2) + (s.y - y).powi(2) <= r2)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(x: f64, y: f64) -> Blob {
        Blob {
            id: 0,
            x: (x * 256.0) as u32,
            y: (y * 256.0) as u32,
            width: 512,
            flux: 1000,
            area: 9,
            peak: 120,
        }
    }

    /// The boards' time starts over: what was learnt before is not kept for as long as it ran.
    #[test]
    fn a_restarted_time_forgets_the_spots() {
        let mut a = Ambient::new(Params::default());
        a.dark(100_000, &[blob(100.0, 50.0)]);
        assert_eq!(a.mask(5, &[blob(100.0, 50.0)]), [false]);
        a.dark(30, &[blob(300.0, 200.0)]);
        assert_eq!(a.len(), 1);
    }

    #[test]
    fn a_dark_frame_spot_masks_lit_blobs_on_it_until_forgotten() {
        let mut a = Ambient::new(Params::default());
        a.dark(30, &[blob(100.0, 50.0)]);
        assert_eq!(a.len(), 1);
        let lit = [blob(100.5, 50.5), blob(300.0, 200.0), blob(103.0, 50.0)];
        assert_eq!(a.mask(31, &lit), [true, false, false]);
        assert_eq!(a.mask(630, &lit), [true, false, false]);
        assert_eq!(a.mask(631, &lit), [false, false, false]);
        // A later dark frame without it drops it.
        a.dark(700, &[]);
        assert!(a.is_empty());
    }
}
