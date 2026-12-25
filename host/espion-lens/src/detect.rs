//! The board's corners in one frame, with where they are on the screen. The only user of the
//! `calib-targets-puzzleboard` crate's detector.

use calib_targets_puzzleboard::{
    GrayImageView, PuzzleBoardDetector, PuzzleBoardParams, PuzzleBoardSearchMode,
    PuzzleBoardSpecError,
};
use chess_corners::ImageRefiner;
use nalgebra::Vector2;

use crate::board::Board;

/// One corner of the board seen in a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corner {
    /// Its column and row on the board.
    pub id: (i32, i32),
    /// Where it is in the frame, pixels (pixel centres at integer coordinates).
    pub pixel: Vector2<f64>,
}

/// Around a corner this many pixels are looked at for its light.
const AROUND: usize = 6;
/// At or above it a pixel may be cut off: its edge is not where it seems.
const SATURATED: u8 = 250;
/// Least difference between the light and dark squares at a corner.
const CONTRAST: u8 = 10;

pub struct Detector {
    detector: PuzzleBoardDetector,
}

impl Detector {
    pub fn new(board: &Board) -> Result<Self, PuzzleBoardSpecError> {
        let mut p = PuzzleBoardParams::for_board(board.spec()?);
        p.decode.search_mode = PuzzleBoardSearchMode::FixedBoard;
        p.chess = p.chess.with_refiner(ImageRefiner::saddle_point());
        Ok(Self {
            detector: PuzzleBoardDetector::new(p)?,
        })
    }

    /// The corners in a frame of `width` x `height` pixels, 8 bits each; none when the board is
    /// not seen well enough to know which part of it it is. Corners too dark or cut off by the
    /// sensor's limit are left out.
    pub fn corners(&self, pixels: &[u8], width: usize, height: usize) -> Vec<Corner> {
        let view = GrayImageView {
            width,
            height,
            data: pixels,
        };
        let Ok(found) = self.detector.detect(&view) else {
            return Vec::new();
        };
        found
            .corners
            .iter()
            .map(|c| Corner {
                id: (c.grid.u, c.grid.v),
                pixel: Vector2::new(f64::from(c.position.x), f64::from(c.position.y)),
            })
            .filter(|c| {
                let (lo, hi) = light(pixels, width, height, c.pixel);
                hi < SATURATED && hi - lo >= CONTRAST
            })
            .collect()
    }
}

/// The darkest and brightest pixel around `p`.
fn light(pixels: &[u8], width: usize, height: usize, p: Vector2<f64>) -> (u8, u8) {
    let near = |v: f64, size: usize| {
        let v = v.round().clamp(0.0, size as f64 - 1.0) as usize;
        v.saturating_sub(AROUND)..(v + AROUND + 1).min(size)
    };
    let columns = near(p.x, width);
    near(p.y, height)
        .flat_map(|y| &pixels[y * width + columns.start..y * width + columns.end])
        .fold((u8::MAX, 0), |(lo, hi), &v| (lo.min(v), hi.max(v)))
}
