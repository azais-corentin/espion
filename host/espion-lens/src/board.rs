//! The coded chessboard (PuzzleBoard, Stelldinger 2024) that fills the screen: black and white
//! squares with a dot on the middle of each edge between two of them, a third of the edge wide.
//! The dots are a code: any part of about 7 x 7 corners says where on the board it is.

use calib_targets_puzzleboard::{
    PuzzleBoardSpec, PuzzleBoardSpecError,
    code_maps::{horizontal_edge_bit, vertical_edge_bit},
};
use nalgebra::Vector2;

/// Side of a square, screen pixels.
pub const SQUARE: u32 = 48;

/// The board on a screen (or a page) of `width` x `height` device pixels, its first square at the
/// top left; the last ones may be cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Board {
    pub width: u32,
    pub height: u32,
    pub square: u32,
}

impl Board {
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            square: SQUARE,
        }
    }

    /// The board as the detector knows it, cut squares included.
    pub fn spec(&self) -> Result<PuzzleBoardSpec, PuzzleBoardSpecError> {
        PuzzleBoardSpec::new(
            self.height.div_ceil(self.square),
            self.width.div_ceil(self.square),
            1.0,
        )
    }

    /// Where corner (`column`, `row`) is on the screen: from its middle, in halves of its width
    /// (x to the right, y down).
    pub fn corner(&self, column: i32, row: i32) -> Vector2<f64> {
        self.at_pixels(
            f64::from(column) * f64::from(self.square),
            f64::from(row) * f64::from(self.square),
        )
    }

    /// The columns and rows of the corners on the screen.
    pub fn corners(&self) -> impl Iterator<Item = (i32, i32)> {
        let (c, r) = (
            ((self.width - 1) / self.square) as i32,
            ((self.height - 1) / self.square) as i32,
        );
        (1..=r).flat_map(move |y| (1..=c).map(move |x| (x, y)))
    }

    fn half(&self) -> f64 {
        f64::from(self.width) / 2.0
    }

    fn at_pixels(&self, x: f64, y: f64) -> Vector2<f64> {
        let h = self.half();
        Vector2::new((x - h) / h, (y - f64::from(self.height) / 2.0) / h)
    }

    /// The light (0..=1) of screen point `p` (as [`corner`](Self::corner) gives them); `None`
    /// beside the screen. `soft` is the width of an edge, screen pixels.
    pub fn light(&self, p: Vector2<f64>, soft: f64) -> Option<f64> {
        let h = self.half();
        let (x, y) = (p.x * h + h, p.y * h + f64::from(self.height) / 2.0);
        (x >= 0.0 && y >= 0.0 && x < f64::from(self.width) && y < f64::from(self.height))
            .then(|| self.light_px(x, y, soft))
    }

    fn light_px(&self, x: f64, y: f64, soft: f64) -> f64 {
        let s = f64::from(self.square);
        let (column, row) = ((x / s) as i32, (y / s) as i32);
        let mut v = f64::from((column + row) % 2);
        let mut dot = |cx: f64, cy: f64, bit: u8| {
            let cover = ((s / 6.0 - (x - cx).hypot(y - cy)) / soft + 0.5).clamp(0.0, 1.0);
            v += (f64::from(bit) - v) * cover;
        };
        let (kx, ky) = ((x / s).round(), (y / s).round());
        if kx >= 1.0 {
            let bit = vertical_edge_bit(row, kx as i32 - 1);
            dot(kx * s, (f64::from(row) + 0.5) * s, bit);
        }
        if ky >= 1.0 {
            let bit = horizontal_edge_bit(ky as i32 - 1, column);
            dot((f64::from(column) + 0.5) * s, ky * s, bit);
        }
        v
    }

    /// The board as the screen shows it, 8 bits a pixel, row by row (gamma 2.2).
    pub fn picture(&self) -> Vec<u8> {
        (0..self.height)
            .flat_map(|y| (0..self.width).map(move |x| (x, y)))
            .map(|(x, y)| {
                let v = self.light_px(f64::from(x) + 0.5, f64::from(y) + 0.5, 1.0);
                (v.powf(1.0 / 2.2) * 255.0).round() as u8
            })
            .collect()
    }
}
