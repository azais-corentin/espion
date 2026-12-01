//! The fake camera: the board engine of `espion_sim::board` (the whole camera stream, every
//! check, JPEG, detection and the link model) seeing poc-viewer's scenes.
//!
//! The scenes are [`Sensor`]s. [`MarkerScene`] is synthetic and deterministic from the settings
//! and the frame number ([`render`]): [`MARKERS`] soft spots on a dark, noisy background, each
//! on its own Lissajous path with sub-pixel centres ([`marker_centres`]), their brightness
//! proportional to exposure x gain ([`marker_amplitudes`]), and the frame number in dark
//! digits top left (repeats and drops show as the number, with some display gain). With a
//! simulated screen ([`FakeConfig::screen`]) the scene is what the screen target's page shows
//! instead, as the camera sees it through the screen's model (`screen_target::sim`). The
//! board's test patterns replace either.

use std::{
    io,
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::Instant,
};

use espion_proto::cam::{CameraSettings, DetectSettings, Encoding, StreamSettings};
use espion_sim::board::{self, Board, BoardConfig, Canvas, Capture, LinkConfig, Sensor};

use crate::screen_target::sim::SimScreen;

/// How the fake camera runs.
#[derive(Debug, Clone)]
pub struct FakeConfig {
    /// Address to listen on (port 0: any free port).
    pub bind: SocketAddr,
    /// Line-rate limit in Mbit/s, Ethernet bytes on the wire; `None`: as fast as it can.
    pub mbps: Option<f64>,
    /// Fraction of datagrams (all kinds) lost, 0..=1.
    pub loss: f64,
    /// Seed of the loss pattern.
    pub seed: u64,
    /// Camera settings at start (must pass `board::camera::validate`).
    pub camera: CameraSettings,
    /// Stream settings at start.
    pub stream: StreamSettings,
    /// Detection settings at start (checked against the camera's format).
    pub detect: DetectSettings,
    /// A simulated screen in front of the camera: with the test pattern off, the scene
    /// (else [`MarkerScene`]).
    pub screen: Option<Arc<SimScreen>>,
}

impl Default for FakeConfig {
    fn default() -> Self {
        let b = BoardConfig::default();
        Self {
            bind: b.bind,
            mbps: b.link.mbps,
            loss: b.link.loss,
            seed: b.link.seed,
            camera: b.camera,
            stream: b.stream,
            detect: b.detect,
            screen: None,
        }
    }
}

/// A running fake camera; stops when dropped.
#[derive(Debug)]
pub struct FakeCamera(Board);

impl FakeCamera {
    /// Binds and starts the board engine on its own threads, seeing the configured scene.
    pub fn spawn(cfg: FakeConfig) -> io::Result<Self> {
        let sensor: Arc<dyn Sensor> = match cfg.screen {
            Some(s) => s,
            None => Arc::new(MarkerScene),
        };
        let board = BoardConfig {
            bind: cfg.bind,
            link: LinkConfig {
                mbps: cfg.mbps,
                loss: cfg.loss,
                late: None,
                seed: cfg.seed,
            },
            camera: cfg.camera,
            stream: cfg.stream,
            detect: cfg.detect,
        };
        Board::spawn(board, sensor).map(Self)
    }

    /// The address the fake listens on.
    pub fn addr(&self) -> SocketAddr {
        self.0.addr()
    }
}

/// The simulated screen as the camera films it.
impl Sensor for SimScreen {
    fn render(&self, c: &CameraSettings, encoding: Encoding, capture: &Capture, out: &mut Vec<u8>) {
        SimScreen::render(self, c, encoding, capture.number, capture.at, out);
    }
}

/// The markers scene ([`marker_centres`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkerScene;

impl Sensor for MarkerScene {
    fn render(&self, c: &CameraSettings, encoding: Encoding, capture: &Capture, out: &mut Vec<u8>) {
        let lb = encoding
            .line_bytes(c.width)
            .expect("render makes raw encodings") as usize;
        out.resize(lb * usize::from(c.height), 0);
        render_markers(c, encoding, capture.number, out);
    }
}

/// Frame `number` of the fake without a simulated screen for these settings, in the raw
/// `encoding`, into `out` (resized to the frame length): the board's test pattern, or with the
/// test pattern off the markers scene. Deterministic: the tests compare received frames with
/// it bit for bit.
///
/// # Panics
///
/// For [`Encoding::Jpeg`]: render RAW8 and `board::encode_jpeg` it.
pub fn render(c: &CameraSettings, encoding: Encoding, number: u32, out: &mut Vec<u8>) {
    let capture = Capture {
        number,
        at: Instant::now(),
        sync: None,
        dark: false,
    };
    board::render(&MarkerScene, c, encoding, &capture, out);
}

/// Soft spots of the markers scene.
pub const MARKERS: usize = 3;

/// Standard deviation of a spot, pixels.
pub const MARKER_SIGMA: f64 = 1.5;

/// Brightness of the brightest spot above the background, 10-bit units per exposure line at
/// a gain of 1x: a spot's peak is proportional to exposure x gain ([`marker_amplitudes`]).
pub const MARKER_BRIGHTNESS: f64 = 30.0;

/// Each spot's brightness against the brightest.
const MARKER_LEVELS: [f64; MARKERS] = [1.0, 0.85, 0.7];

/// Each spot's Lissajous path: x and y frequencies (times [`MARKER_RATE`]) and x phase.
const MARKER_PATHS: [(f64, f64, f64); MARKERS] = [
    (2.0, 3.0, std::f64::consts::FRAC_PI_4),
    (3.0, 4.0, std::f64::consts::PI / 5.0),
    (1.0, 1.0, std::f64::consts::FRAC_PI_2),
];

/// Base angular rate of the paths, radians per frame: at 640x400 every spot moves more than
/// half a pixel from one frame to the next (a blob matched to the wrong frame shows).
const MARKER_RATE: f64 = 0.015;

/// Background level, 10-bit.
const BACKGROUND: u16 = 40;

/// Half-width of the background's uniform noise, 10-bit.
const NOISE: u16 = 4;

/// Pixels of the noise sequence each row is a slice of; a multiple of 4.
const NOISE_LEN: usize = 8192;

/// The true centre of each spot in frame `number`, pixels, pixel centres at integer
/// coordinates (the detector's convention). Each spot keeps to its third of the frame's width
/// (x within 0.12 width of the third's centre, y within 0.28 height of 0.55 height), so the
/// spots never touch each other or the frame number.
pub fn marker_centres(c: &CameraSettings, number: u32) -> [(f64, f64); MARKERS] {
    let (w, h) = (f64::from(c.width), f64::from(c.height));
    let t = f64::from(number) * MARKER_RATE;
    std::array::from_fn(|i| {
        let (fx, fy, phase) = MARKER_PATHS[i];
        let cx = w * (2 * i + 1) as f64 / 6.0;
        (
            cx + 0.12 * w * (fx * t + phase).sin(),
            0.55 * h + 0.28 * h * (fy * t).sin(),
        )
    })
}

/// Each spot's peak above the background in these settings, 10-bit (before clipping at 1023).
pub fn marker_amplitudes(c: &CameraSettings) -> [f64; MARKERS] {
    let brightness =
        f64::from(c.exposure_lines) * f64::from(c.gain_sixteenths) / 16.0 * MARKER_BRIGHTNESS;
    MARKER_LEVELS.map(|l| l * brightness)
}

/// The background noise: one sequence of 10-bit values, also as RAW8 and as packed RAW10.
struct Noise {
    v10: Vec<u16>,
    raw8: Vec<u8>,
    raw10: Vec<u8>,
}

impl Noise {
    fn new() -> Self {
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let v10: Vec<u16> = (0..NOISE_LEN)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                BACKGROUND - NOISE + ((s >> 32) % u64::from(2 * NOISE + 1)) as u16
            })
            .collect();
        let mut raw8 = vec![0; NOISE_LEN];
        let mut raw10 = vec![0; NOISE_LEN / 4 * 5];
        board::encode_line(Encoding::Raw8, &v10, &mut raw8);
        board::encode_line(Encoding::Raw10, &v10, &mut raw10);
        Self { v10, raw8, raw10 }
    }
}

static NOISE_TABLE: LazyLock<Noise> = LazyLock::new(Noise::new);

/// Where row `y` of frame `number` starts in the noise sequence: a multiple of 4 (whole RAW10
/// groups) with `width` pixels after it.
fn noise_offset(y: usize, number: u32, width: usize) -> usize {
    // splitmix64
    let mut z = ((y as u64) << 32 | u64::from(number)).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let slots = (NOISE_LEN.saturating_sub(width) / 4).max(1) as u64;
    (z % slots) as usize * 4
}

/// The markers scene: each row a slice of the noise sequence (copied as encoded), the frame
/// number in dark digits, then the spots added to the noise, clipped at full scale.
fn render_markers(c: &CameraSettings, encoding: Encoding, number: u32, out: &mut [u8]) {
    let (w, h) = (c.width as usize, c.height as usize);
    let lb = out.len() / h.max(1);
    let n = &*NOISE_TABLE;
    for (y, row) in out.chunks_exact_mut(lb).enumerate() {
        let at = noise_offset(y, number, w);
        match encoding {
            Encoding::Raw8 => row.copy_from_slice(&n.raw8[at..at + lb]),
            Encoding::Raw10 => row.copy_from_slice(&n.raw10[at / 4 * 5..][..lb]),
            Encoding::Jpeg => unreachable!("render makes raw encodings"),
        }
    }
    let mut canvas = Canvas::new(encoding, c.width, c.height, out);
    canvas.number(number, false);
    let two_var = 2.0 * MARKER_SIGMA * MARKER_SIGMA;
    for ((cx, cy), a) in marker_centres(c, number)
        .into_iter()
        .zip(marker_amplitudes(c))
    {
        // Out to where the spot adds less than half a level.
        let reach = (two_var * (2.0 * a).max(1.0).ln()).sqrt().ceil() + 1.0;
        let span = |centre: f64, size: usize| {
            let lo = (centre - reach).max(0.0) as usize;
            let hi = ((centre + reach).max(0.0) as usize).min(size.saturating_sub(1));
            lo..=hi
        };
        for y in span(cy, h) {
            let at = noise_offset(y, number, w);
            for x in span(cx, w) {
                let r2 = (x as f64 - cx).powi(2) + (y as f64 - cy).powi(2);
                let v = f64::from(n.v10[at + x]) + a * (-r2 / two_var).exp();
                canvas.fill(x, y, 1, 1, v.round().min(1023.0) as u16);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use espion_proto::cam::{Format, Readout, TestPattern};
    use espion_sim::board::default_camera;

    use super::*;

    /// Unpacks CSI-2 RAW10 into 10-bit values.
    fn unpack(raw: &[u8]) -> Vec<u16> {
        raw.as_chunks::<5>()
            .0
            .iter()
            .flat_map(|g| (0..4).map(move |i| (g[i] as u16) << 2 | (g[4] as u16 >> (2 * i)) & 3))
            .collect()
    }

    #[test]
    fn raw8_is_the_high_bits_of_raw10() {
        let c = CameraSettings {
            format: Format::Raw10,
            width: 640,
            height: 400,
            readout: Readout::Binned,
            ..default_camera()
        };
        for pattern in [
            TestPattern::Off,
            TestPattern::Bars,
            TestPattern::RollingBars,
            TestPattern::GreySquares,
            TestPattern::BlackWhiteSquares,
            TestPattern::Random,
        ] {
            let c = CameraSettings {
                test_pattern: pattern,
                ..c
            };
            let (mut r8, mut r10) = (Vec::new(), Vec::new());
            render(&c, Encoding::Raw8, 1234, &mut r8);
            render(&c, Encoding::Raw10, 1234, &mut r10);
            assert_eq!(r8.len(), 640 * 400);
            assert_eq!(r10.len(), 640 * 400 * 5 / 4);
            let high: Vec<u8> = unpack(&r10).iter().map(|v| (v >> 2) as u8).collect();
            assert_eq!(high, r8, "{pattern:?}");
        }
    }

    #[test]
    fn frames_differ_and_exposure_shows() {
        let c = default_camera();
        let (mut a, mut b) = (Vec::new(), Vec::new());
        render(&c, Encoding::Raw8, 1, &mut a);
        render(&c, Encoding::Raw8, 2, &mut b);
        assert_ne!(a, b);
        let dim = CameraSettings {
            exposure_lines: 5,
            ..c
        };
        render(&dim, Encoding::Raw8, 1, &mut b);
        let sum = |f: &[u8]| f.iter().map(|&v| u64::from(v)).sum::<u64>();
        assert!(sum(&b) < sum(&a));
    }

    /// The 10-bit pixel `(x, y)` of a RAW10 frame `width` wide.
    fn pixel10(raw: &[u8], width: usize, x: usize, y: usize) -> u16 {
        unpack(&raw[y * width / 4 * 5..][..width / 4 * 5])[x]
    }

    #[test]
    fn spots_peak_at_their_centres_in_proportion_to_exposure_and_gain() {
        let c = CameraSettings {
            format: Format::Raw10,
            exposure_lines: 10,
            gain_sixteenths: 32,
            ..default_camera()
        };
        let mut raw = Vec::new();
        for number in [0, 77, 1000] {
            render(&c, Encoding::Raw10, number, &mut raw);
            for ((cx, cy), a) in marker_centres(&c, number)
                .into_iter()
                .zip(marker_amplitudes(&c))
            {
                let (x, y) = (cx.round() as usize, cy.round() as usize);
                let v = f64::from(pixel10(&raw, 1280, x, y));
                let r2 = (x as f64 - cx).powi(2) + (y as f64 - cy).powi(2);
                let want = a * (-r2 / (2.0 * MARKER_SIGMA * MARKER_SIGMA)).exp();
                assert!(
                    (v - f64::from(BACKGROUND) - want).abs() <= f64::from(NOISE) + 1.0,
                    "frame {number}: {v} at ({x}, {y}), spot {want:.1}"
                );
            }
        }
        assert_eq!(marker_amplitudes(&c)[0], 600.0);
        // Clipped at full scale.
        let bright = CameraSettings {
            exposure_lines: 200,
            ..c
        };
        render(&bright, Encoding::Raw10, 5, &mut raw);
        let (cx, cy) = marker_centres(&bright, 5)[0];
        let v = pixel10(&raw, 1280, cx.round() as usize, cy.round() as usize);
        assert_eq!(v, 1023);
    }

    #[test]
    fn spots_keep_apart_and_move_more_than_half_a_pixel_per_frame() {
        let c = CameraSettings {
            width: 640,
            height: 400,
            readout: Readout::Binned,
            ..default_camera()
        };
        let mut slowest = f64::MAX;
        let mut closest = f64::MAX;
        let mut prev = marker_centres(&c, 0);
        for n in 1..5000 {
            let now = marker_centres(&c, n);
            for (i, &(x, y)) in now.iter().enumerate() {
                assert!((0.0..640.0).contains(&x) && (100.0..400.0).contains(&y));
                slowest = slowest.min((x - prev[i].0).hypot(y - prev[i].1));
                for &(ox, oy) in &now[i + 1..] {
                    closest = closest.min((x - ox).hypot(y - oy));
                }
            }
            prev = now;
        }
        assert!(slowest > 0.5, "{slowest} px per frame");
        assert!(closest > 30.0, "{closest} px apart");
    }
}
