//! The rendered blob path: a frame's spots drawn into a RAW8 frame over a noisy background
//! (as poc-viewer's fake camera draws its markers: each row a slice of one noise sequence),
//! then through the board's detection ([`FrameDetector`]: threshold, split by peaks, refine)
//! with its automatic threshold following the background, as on the board. The live boards
//! draw the pictures they stream the same way ([`Picture`]).

use espion_proto::cam::{Blob, CameraSettings, DetectSettings};
use espion_vision::auto;

use super::{
    noise::{self, key, tag},
    optics::{Detected, Spot, pixel_weights},
};
use crate::detect::{self, FrameDetector};

/// Pixels of the noise sequence the rows are slices of.
const NOISE_LEN: usize = 8192;

/// One board's picture: a background level with Gaussian noise (one seeded sequence, each
/// row a seeded slice of it), and spots added on top.
#[derive(Debug, Clone)]
pub struct Picture {
    noise: Vec<u8>,
    seed: u64,
}

impl Picture {
    /// A background of `level` ± Gaussian noise of σ `sigma` (8-bit), drawn from `seed`.
    pub fn new(level: u8, sigma: f64, seed: u64) -> Self {
        Self {
            noise: (0..NOISE_LEN as u64)
                .map(|i| {
                    let v = f64::from(level) + sigma * noise::gauss(key(seed, &[tag::PIXELS, i]));
                    v.round().clamp(0.0, 255.0) as u8
                })
                .collect(),
            seed,
        }
    }

    /// Draws frame `k` of board `board`, RAW8, `width` pixels a row, into `frame` (its length
    /// sets the rows): the background, then each spot added, clipped at 255. The spots'
    /// centres and widths are in a window `scale` times smaller (pixel centres at integer
    /// coordinates: `x' = (x + 0.5) · scale − 0.5`); their light is the same. `wx`, `wy`:
    /// scratch.
    #[expect(clippy::too_many_arguments, reason = "one frame's whole context")]
    pub fn draw(
        &self,
        board: usize,
        k: u64,
        spots: &[Spot],
        scale: f64,
        width: usize,
        frame: &mut [u8],
        wx: &mut Vec<f64>,
        wy: &mut Vec<f64>,
    ) {
        let w = width.min(NOISE_LEN);
        if w == 0 {
            return;
        }
        let h = frame.len() / w;
        let slots = (NOISE_LEN - w) as u64 + 1;
        for (y, row) in frame.chunks_exact_mut(w).enumerate() {
            let at = (key(self.seed, &[tag::PIXELS, board as u64, k, y as u64]) % slots) as usize;
            row.copy_from_slice(&self.noise[at..at + w]);
        }
        for s in spots {
            let (sx, sy) = ((s.x + 0.5) * scale - 0.5, (s.y + 0.5) * scale - 0.5);
            let sigma = s.sigma * scale;
            let reach = (s.reach() * scale).min(64.0) + 1.0;
            let x0 = ((sx - reach).floor() as i32).max(0);
            let x1 = ((sx + reach).ceil() as i32).min(w as i32 - 1);
            let y0 = ((sy - reach).floor() as i32).max(0);
            let y1 = ((sy + reach).ceil() as i32).min(h as i32 - 1);
            if x0 > x1 || y0 > y1 {
                continue;
            }
            let (sw, sh) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
            wx.resize(sw, 0.0);
            wy.resize(sh, 0.0);
            pixel_weights(sx, sigma, x0, &mut wx[..sw]);
            pixel_weights(sy, sigma, y0, &mut wy[..sh]);
            for (j, wy) in wy[..sh].iter().enumerate() {
                let row = (y0 as usize + j) * w + x0 as usize;
                let fy = s.flux * wy;
                for (p, wx) in frame[row..row + sw].iter_mut().zip(&wx[..sw]) {
                    *p = (f64::from(*p) + fy * wx).round().min(255.0) as u8;
                }
            }
        }
    }
}

/// One board's frame, detector and threshold.
pub struct Renderer {
    camera: CameraSettings,
    picture: Picture,
    frame: Vec<u8>,
    detector: FrameDetector,
    found: Vec<Blob>,
    wx: Vec<f64>,
    wy: Vec<f64>,
    /// The threshold the next frame is detected with, and the last background's median.
    threshold: u8,
    median: u8,
}

impl Renderer {
    /// A board's renderer for frames of `camera`'s size, background `level` ± Gaussian noise of
    /// σ `sigma`, its noise drawn from `seed`; the threshold starts at `threshold`.
    pub fn new(camera: CameraSettings, level: u8, sigma: f64, threshold: u8, seed: u64) -> Self {
        let n = usize::from(camera.width) * usize::from(camera.height);
        Self {
            camera,
            picture: Picture::new(level, sigma, seed),
            frame: vec![0; n],
            detector: FrameDetector::default(),
            found: Vec::new(),
            wx: Vec::new(),
            wy: Vec::new(),
            threshold,
            median: level,
        }
    }

    /// The last frame rendered.
    pub fn frame(&self) -> &[u8] {
        &self.frame
    }

    /// The threshold the next frame is detected with.
    pub fn threshold(&self) -> u8 {
        self.threshold
    }

    /// The last frame's background median.
    pub fn median(&self) -> u8 {
        self.median
    }

    /// Draws frame `k` of board `board` ([`Picture::draw`]).
    pub fn render(&mut self, board: usize, k: u64, spots: &[Spot]) {
        self.picture.draw(
            board,
            k,
            spots,
            1.0,
            usize::from(self.camera.width),
            &mut self.frame,
            &mut self.wx,
            &mut self.wy,
        );
    }

    /// Detects the last frame rendered as the board does: the blobs at the threshold in use,
    /// split above the last background, measured, then the area filter of `settings`, into
    /// `blobs` (cleared, ID 0, in the detector's order); then the next threshold from this
    /// frame's background.
    pub fn detect(&mut self, settings: &DetectSettings, blobs: &mut Vec<Blob>) -> Detected {
        let c = &self.camera;
        let split = detect::split(c.format, self.median, settings.area_bounds().0);
        let f = self
            .detector
            .find(&self.frame, c, u16::from(self.threshold), split);
        self.detector.measure(&self.frame, c, &mut self.found);
        blobs.clear();
        blobs.extend(self.found.iter().filter(|b| settings.keeps(b.area)));
        if let Some(bg) = f.background {
            self.median = bg.median;
            if settings.auto_threshold {
                self.threshold = auto::threshold_raw8(bg);
            }
        }
        if !settings.auto_threshold {
            self.threshold = settings.threshold.min(255) as u8;
        }
        Detected {
            found: f.blobs,
            filtered: self.found.len() - blobs.len(),
        }
    }
}
