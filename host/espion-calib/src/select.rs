//! Frame selection for the bundle adjustment: at most K frames, spread over each camera's
//! image grid and over the wand's orientations, so that a session spent mostly in the middle
//! of the room doesn't drown the corners of the images (which fix the distortion).
//!
//! Greedy, on a diminishing-returns score: a frame is worth, for each of its views, the
//! novelty of the image cells its four markers fall in (`1 / (1 + times already covered)`)
//! plus the novelty of the wand's look in that camera (the bar's direction, which side the
//! off-axis marker is on, and the bar's length in octaves). Gains only fall as frames are
//! taken, so the lazy greedy search re-scores only the frame on top of the heap.

use std::collections::BinaryHeap;

use crate::session::WandFrame;

/// The selection's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectOptions {
    /// Most frames kept.
    pub max_frames: usize,
    /// Image grid per camera.
    pub cols: usize,
    pub rows: usize,
    /// Bins of the bar's direction in the image (over 360°).
    pub angle_bins: usize,
    /// Fewest views a frame needs to be considered.
    pub min_views: usize,
}

impl Default for SelectOptions {
    fn default() -> Self {
        Self {
            max_frames: 2500,
            cols: 8,
            rows: 5,
            angle_bins: 8,
            min_views: 2,
        }
    }
}

/// Bins of the bar's length: octaves from 16 px.
const LENGTH_BINS: usize = 4;

/// The frames to keep (indices into `frames`, ascending). `sizes` gives each camera's image
/// size.
pub fn select(frames: &[WandFrame], sizes: &[(u16, u16)], opts: &SelectOptions) -> Vec<usize> {
    let cells = opts.cols * opts.rows;
    let looks = opts.angle_bins * 2 * LENGTH_BINS;
    let mut cell_count = vec![0u32; sizes.len() * cells];
    let mut look_count = vec![0u32; sizes.len() * looks];
    let keys = |f: &WandFrame, out: &mut Vec<(usize, [usize; 4], usize)>| {
        out.clear();
        for v in &f.views {
            let (w, h) = sizes[v.camera];
            let cell = v.pixels.map(|p| {
                let cx = ((p.x + 0.5) / f64::from(w) * opts.cols as f64).floor();
                let cy = ((p.y + 0.5) / f64::from(h) * opts.rows as f64).floor();
                let cx = (cx.max(0.0) as usize).min(opts.cols - 1);
                let cy = (cy.max(0.0) as usize).min(opts.rows - 1);
                v.camera * cells + cy * opts.cols + cx
            });
            let bar = v.pixels[2] - v.pixels[0];
            let arm = v.pixels[3] - v.pixels[1];
            let angle = bar.y.atan2(bar.x).rem_euclid(std::f64::consts::TAU);
            let a = ((angle / std::f64::consts::TAU * opts.angle_bins as f64) as usize)
                .min(opts.angle_bins - 1);
            let side = usize::from(bar.x * arm.y - bar.y * arm.x > 0.0);
            let len = ((bar.norm() / 16.0).max(1.0).log2() as usize).min(LENGTH_BINS - 1);
            let look = v.camera * looks + (a * 2 + side) * LENGTH_BINS + len;
            out.push((v.camera, cell, look));
        }
    };
    let mut scratch = Vec::new();
    let gain = |f: &WandFrame,
                scratch: &mut Vec<(usize, [usize; 4], usize)>,
                cell_count: &[u32],
                look_count: &[u32]| {
        keys(f, scratch);
        scratch
            .iter()
            .map(|(_, cell, look)| {
                cell.iter()
                    .map(|&c| 0.25 / (1.0 + f64::from(cell_count[c])))
                    .sum::<f64>()
                    + 1.0 / (1.0 + f64::from(look_count[*look]))
            })
            .sum::<f64>()
    };

    // Max-heap on the gain's bits (positive floats order as their bits); ties go to the
    // earlier frame.
    let mut heap: BinaryHeap<(u64, std::cmp::Reverse<usize>)> = frames
        .iter()
        .enumerate()
        .filter(|(_, f)| f.views.len() >= opts.min_views)
        .map(|(i, f)| {
            let g = gain(f, &mut scratch, &cell_count, &look_count);
            (g.to_bits(), std::cmp::Reverse(i))
        })
        .collect();
    let mut chosen = Vec::with_capacity(opts.max_frames.min(heap.len()));
    while chosen.len() < opts.max_frames {
        let Some((bits, std::cmp::Reverse(i))) = heap.pop() else {
            break;
        };
        let g = gain(&frames[i], &mut scratch, &cell_count, &look_count);
        if g.to_bits() < bits {
            // Stale: worth less now than when it was scored; put it back with its new gain.
            heap.push((g.to_bits(), std::cmp::Reverse(i)));
            continue;
        }
        for &(_, cell, look) in scratch.iter() {
            for c in cell {
                cell_count[c] += 1;
            }
            look_count[look] += 1;
        }
        chosen.push(i);
    }
    chosen.sort_unstable();
    chosen
}

#[cfg(test)]
mod tests {
    use nalgebra::Point2;

    use super::*;
    use crate::session::View;

    fn frame(k: u64, x: f64) -> WandFrame {
        let v = |camera| View {
            camera,
            pixels: [
                Point2::new(x - 25.0, 100.0),
                Point2::new(x, 100.0),
                Point2::new(x + 15.0, 100.0),
                Point2::new(x, 130.0),
            ],
        };
        WandFrame {
            k,
            views: vec![v(0), v(1)],
        }
    }

    #[test]
    fn repeated_frames_lose_to_new_ground() {
        // 100 frames at the same spot, then one in each of two other places.
        let mut frames: Vec<_> = (0..100).map(|k| frame(k, 60.0)).collect();
        frames.push(frame(100, 300.0));
        frames.push(frame(101, 560.0));
        let opts = SelectOptions {
            max_frames: 3,
            ..SelectOptions::default()
        };
        let got = select(&frames, &[(640, 400), (640, 400)], &opts);
        assert_eq!(got, vec![0, 100, 101]);
    }
}
