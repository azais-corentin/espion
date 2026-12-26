//! Two markers in one blob: saturated discs that touch have no dip in brightness between them for
//! [`crate::Detector::set_split`] to find, but the shape they make has a waist.
//!
//! [`part`] looks at a bright blob that is not round by its bounding box. Of its pixels at half its
//! peak or more it takes the principal axis, and along it how wide the shape is, in bins of one pixel
//! (each pixel shared between the two bins nearest to it, and the bins taken by two, so that the pixel
//! grid does not show at any angle). It is parted at the waist, where the width is at most `WAIST_NUM / WAIST_DEN` of
//! the widest place on either side, if both parts are about as long as they are wide, as discs are: the
//! halves of one marker behind a finger or a cable are not. Each part's centre is that of its light above the
//! blob's threshold.

use crate::{
    Blob, centroid,
    refine::{Spot, View, sqrt_round},
    spot_sigma,
};

/// Most columns, rows and pixels of a bounding box looked at: it is read three times.
const MAX_SIDE: usize = 96;
const MAX_PIXELS: usize = 4096;
/// Bins along the axis: the diagonal of a box of [`MAX_SIDE`], and one for the last pixels' share.
const BINS: usize = MAX_SIDE * 3 / 2 + 2;
/// A waist is this narrow or narrower, and by a pixel (in 1/32) at least.
const WAIST_NUM: u32 = 5;
const WAIST_DEN: u32 = 6;
const WAIST_LEAST: u32 = 32;
/// Fewest pixels at half the peak of a part: on fewer the pixel grid itself makes waists.
const PART_PIXELS: u32 = 9;
/// Fraction bits of the axis' direction.
const Q: u32 = 10;

/// Whether the bounding box says a shape may be more than one disc: longer than wide by a quarter,
/// or, on a diagonal, much of the box empty (a disc fills 0.79 of its box).
fn not_round(blob: &Blob) -> bool {
    let (w, h) = (u32::from(blob.cols), u32::from(blob.rows));
    4 * w.max(h) >= 5 * w.min(h) || 4 * u32::from(blob.area) < 3 * w * h
}

/// The two spots of a bright `blob` that is two markers side by side.
#[cfg_attr(feature = "ram", unsafe(link_section = ".rwtext"))]
pub(crate) fn part(view: &View, blob: &Blob) -> Option<[Spot; 2]> {
    let (w, h) = (usize::from(blob.cols), usize::from(blob.rows));
    let (left, top) = (usize::from(blob.left), usize::from(blob.top));
    if !not_round(blob)
        || w.max(h) > MAX_SIDE
        || w * h > MAX_PIXELS
        || left + w > view.width
        || top + h > view.rows
    {
        return None;
    }
    let half = blob.background + (view.peak(blob).saturating_sub(blob.background)) / 2;
    let level = blob.level.max(blob.background);
    let half = half.max(level);

    // The shape's moments, and whether another blob's pixels lie in the box.
    let (mut n, mut lit) = (0u32, 0u32);
    let (mut sx, mut sy, mut sxx, mut sxy, mut syy) = (0u32, 0u32, 0u32, 0u32, 0u32);
    for y in 0..h {
        view.pixels(top + y, left, w, |x, v| {
            lit += u32::from(v >= level);
            if v >= half {
                let (x, y) = (x as u32, y as u32);
                n += 1;
                sx += x;
                sy += y;
                sxx += x * x;
                sxy += x * y;
                syy += y * y;
            }
        });
    }
    if lit > u32::from(blob.area) + u32::from(blob.area) / 8 || n < 2 * PART_PIXELS {
        return None;
    }
    // `n^2` times the covariance: below 2^12 * 2^26.
    let cov = |ab: u32, a: u32, b: u32| i64::from(n) * i64::from(ab) - i64::from(a) * i64::from(b);
    let (ux, uy) = axis(cov(sxx, sx, sx), cov(sxy, sx, sy), cov(syy, sy, sy));
    // A pixel's place along the axis, from the box's corner that comes first (`ux >= 0`).
    let first = (-uy).max(0) * (h as i32 - 1);
    let along = |x: usize, y: usize| (ux * x as i32 + uy * y as i32 + first).max(0) as u32;

    // How wide the shape is along the axis: 1/16 px a bin, bin `k` around place `k`.
    let mut wide = [0u16; BINS];
    for y in 0..h {
        view.pixels(top + y, left, w, |x, v| {
            if v >= half {
                let p = along(x, y);
                let share = (p >> (Q - 4) & 15) as u16;
                let k = (p >> Q) as usize;
                if let Some([a, b]) = wide.get_mut(k..k + 2) {
                    *a += 16 - share;
                    *b += share;
                }
            }
        });
    }
    // Over two bins: the grid still showed at 45 degrees.
    for k in 0..BINS - 1 {
        wide[k] += wide[k + 1];
    }
    let cut = waist(&wide)?;

    // The light of each part.
    let mut parts = [Light::default(); 2];
    for y in 0..h {
        view.pixels(top + y, left, w, |x, v| {
            if v >= level {
                let i = usize::from(along(x, y) >= cut);
                if let Some(p) = parts.get_mut(i) {
                    let g = u32::from(v - level) + 1;
                    p.n += 1;
                    p.sum += g;
                    p.x += g * x as u32;
                    p.y += g * y as u32;
                    p.light += u32::from(v - blob.background);
                    p.peak = p.peak.max(v);
                }
            }
        });
    }
    if parts.iter().any(|p| p.n < PART_PIXELS) {
        return None;
    }
    let [a, b] = parts;
    Some([a.spot(blob, level), b.spot(blob, level)])
}

/// Sums over a part: weights as the detector's, 1 at the threshold.
#[derive(Clone, Copy, Default)]
struct Light {
    n: u32,
    sum: u32,
    /// Below `1024 * 96 * 4096`.
    x: u32,
    y: u32,
    light: u32,
    peak: u16,
}

impl Light {
    /// The spot of a part of `blob`, cut at `level`.
    #[cfg_attr(feature = "ram", unsafe(link_section = ".rwtext"))]
    fn spot(&self, blob: &Blob, level: u16) -> Spot {
        let height = u32::from(self.peak.saturating_sub(level));
        Spot {
            x: (u32::from(blob.left) << 8) + centroid(self.x.into(), self.sum),
            y: (u32::from(blob.top) << 8) + centroid(self.y.into(), self.sum),
            width: spot_sigma(self.light, height).saturating_mul(8),
            flux: self.light,
        }
    }
}

/// The direction of the larger spread of a covariance (`xx`, `xy`, `yy`, in any unit), of length 1
/// in Q10, its first component at least 0.
#[cfg_attr(feature = "ram", unsafe(link_section = ".rwtext"))]
fn axis(xx: i64, xy: i64, yy: i64) -> (i32, i32) {
    // Down to 13 bits: the squares below fit 31.
    let most = xx.max(yy).max(xy.abs()).max(1);
    let k = (64 - most.leading_zeros()).saturating_sub(13);
    let (d, b) = (((xx - yy) >> k) as i32, ((2 * xy) >> k) as i32);
    let root = sqrt_round((d * d + b * b) as u32) as i32;
    // An eigenvector, from the row of the matrix that does not cancel.
    let (x, y) = if d >= 0 { (d + root, b) } else { (b, root - d) };
    let (x, y) = if x < 0 { (-x, -y) } else { (x, y) };
    let len = (sqrt_round((x * x + y * y) as u32) as i32).max(1);
    ((x << Q) / len, (y << Q) / len)
}

/// Where along the axis (Q10) the shape has its waist, if it is two discs: `wide[k]` is its width
/// around place `k + 1/2`, in 1/32 px.
#[cfg_attr(feature = "ram", unsafe(link_section = ".rwtext"))]
fn waist(wide: &[u16; BINS]) -> Option<u32> {
    let from = wide.iter().position(|&w| w != 0)?;
    let to = wide.iter().rposition(|&w| w != 0)? + 1;
    // The widest place at or after each bin.
    let mut after = [0u16; BINS];
    let mut most = 0;
    for (a, &w) in after.iter_mut().zip(wide).rev() {
        most = most.max(w);
        *a = most;
    }
    let mut before = 0;
    let mut best = (0, None);
    for (k, (&w, &after)) in wide.iter().zip(&after).enumerate().take(to).skip(from) {
        before = before.max(w);
        let (w, least) = (u32::from(w), u32::from(before.min(after)));
        // Of the places narrow enough, the one farthest below that.
        if let Some(depth) = (WAIST_NUM * least).checked_sub(WAIST_DEN * w)
            && w + WAIST_LEAST <= least
            && depth >= best.0
        {
            let long = |bins: usize, w: u16| 4 * 32 * bins as u32 >= 3 * u32::from(w);
            if long(k - from, before) && long(to - 1 - k, after) {
                best = (depth, Some(((k as u32) << Q) + (1 << (Q - 1))));
            }
        }
    }
    best.1
}
