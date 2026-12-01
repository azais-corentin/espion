//! What a live wand session has gathered so far, per camera: the image cells the wand's
//! markers have visited (a grid, for the viewer's heat map and a coverage figure) and the
//! reprojection error of the frames seen since the last solve.

use nalgebra::Point2;

/// Per-camera coverage of the image and reprojection RMS.
#[derive(Debug, Clone, PartialEq)]
pub struct Coverage {
    cols: usize,
    rows: usize,
    cameras: Vec<CameraCoverage>,
}

#[derive(Debug, Clone, PartialEq)]
struct CameraCoverage {
    width: f64,
    height: f64,
    /// Markers seen per cell, row-major.
    cells: Vec<u32>,
    /// Σ error² and the count of marker errors since the last reset.
    sq: f64,
    n: u64,
}

impl Coverage {
    /// Empty coverage for cameras of image `sizes`, on a `cols × rows` grid.
    pub fn new(sizes: &[(u16, u16)], cols: usize, rows: usize) -> Self {
        Self {
            cols,
            rows,
            cameras: sizes
                .iter()
                .map(|&(w, h)| CameraCoverage {
                    width: f64::from(w),
                    height: f64::from(h),
                    cells: vec![0; cols * rows],
                    sq: 0.0,
                    n: 0,
                })
                .collect(),
        }
    }

    /// A camera of image size `width × height` joins; its index.
    pub fn add_camera(&mut self, width: u16, height: u16) -> usize {
        self.cameras.push(CameraCoverage {
            width: f64::from(width),
            height: f64::from(height),
            cells: vec![0; self.cols * self.rows],
            sq: 0.0,
            n: 0,
        });
        self.cameras.len() - 1
    }

    /// The grid's size, `(cols, rows)`.
    pub fn grid(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    /// Records wand markers camera `cam` saw.
    pub fn add_view(&mut self, cam: usize, pixels: &[Point2<f64>]) {
        let c = &mut self.cameras[cam];
        for p in pixels {
            let x = ((p.x + 0.5) / c.width * self.cols as f64).floor();
            let y = ((p.y + 0.5) / c.height * self.rows as f64).floor();
            if x >= 0.0 && y >= 0.0 && (x as usize) < self.cols && (y as usize) < self.rows {
                c.cells[y as usize * self.cols + x as usize] += 1;
            }
        }
    }

    /// Records reprojection errors (pixels) of camera `cam`.
    pub fn add_errors(&mut self, cam: usize, errors: &[f64]) {
        let c = &mut self.cameras[cam];
        c.sq += errors.iter().map(|e| e * e).sum::<f64>();
        c.n += errors.len() as u64;
    }

    /// Forgets the reprojection errors (after a new solve).
    pub fn reset_errors(&mut self) {
        for c in &mut self.cameras {
            c.sq = 0.0;
            c.n = 0;
        }
    }

    /// Markers seen per cell of camera `cam`, row-major (`cols × rows`).
    pub fn cells(&self, cam: usize) -> &[u32] {
        &self.cameras[cam].cells
    }

    /// Fraction of camera `cam`'s cells the wand has visited.
    pub fn fraction(&self, cam: usize) -> f64 {
        let c = &self.cameras[cam].cells;
        c.iter().filter(|&&n| n > 0).count() as f64 / c.len() as f64
    }

    /// RMS of camera `cam`'s reprojection errors since the last reset; `None` without any.
    pub fn rms(&self, cam: usize) -> Option<f64> {
        let c = &self.cameras[cam];
        (c.n > 0).then(|| (c.sq / c.n as f64).sqrt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_fill_their_cells_and_errors_their_rms() {
        let mut c = Coverage::new(&[(640, 400)], 4, 2);
        c.add_view(0, &[Point2::new(0.0, 0.0), Point2::new(639.0, 399.0)]);
        c.add_view(0, &[Point2::new(10.0, 10.0), Point2::new(-5.0, 10.0)]);
        assert_eq!(c.cells(0), &[2, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(c.fraction(0), 0.25);
        assert_eq!(c.rms(0), None);
        c.add_errors(0, &[0.3, 0.4]);
        assert!((c.rms(0).unwrap() - (0.125f64).sqrt()).abs() < 1e-12);
    }
}
