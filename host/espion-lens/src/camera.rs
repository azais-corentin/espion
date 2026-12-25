//! The cameras: found on the network, set up for the measurement, their pictures decoded, and
//! their own settings put back whatever ends it.

use std::{
    io,
    net::SocketAddr,
    time::{Duration, Instant},
};

use espion_proto::cam::{
    CameraSettings, Encoding, Format, Readout, State, StreamSettings, TestPattern,
};
use espion_server::{
    client::{Client, Command},
    jpeg,
};

/// The window measured: the whole sensor.
pub const WIDTH: u16 = 1280;
pub const HEIGHT: u16 = 800;
/// Pictures per second of a camera that is looked at only to see whether it shows the board, and
/// of the one measured.
const SEARCH_FPS: u16 = 4;
const MEASURE_FPS: u16 = 30;
/// Exposure, sensor lines: about 1 ms, so a slow hand doesn't blur the picture.
const LINES: u16 = 110;
/// Analog gains the sensor has, sixteenths.
const GAINS: (f64, f64) = (16.0, 248.0);
/// How bright the brightest part of the picture (all but 3 %) should be.
const BRIGHT: f64 = 185.0;
/// Every other time at most this much brighter, for the picture's dark edges; not at all when they
/// need less than the second.
const BRIGHTER: (f64, f64) = (4.0, 1.6);
const SWITCH: Duration = Duration::from_millis(500);
/// How long a camera has to take its settings back.
const RESTORE: Duration = Duration::from_secs(2);

/// A picture, 8 bits a pixel.
#[derive(Debug)]
pub struct Picture<'a> {
    /// When it was taken, the camera's clock.
    pub at_us: u64,
    pub exposure_us: f64,
    pub pixels: &'a [u8],
}

/// The exposure: alternately for the bright middle and for the dark edges.
#[derive(Debug)]
struct Light {
    /// Lines x gain that suits the brightest part.
    amount: f64,
    /// How much brighter the dark edges need it, and whether it is their turn.
    edges: f64,
    brighter: bool,
    next: Instant,
}

impl Light {
    fn new() -> Self {
        Self {
            amount: f64::from(LINES) * 64.0,
            edges: 1.0,
            brighter: false,
            next: Instant::now(),
        }
    }

    fn settings(&self) -> CameraSettings {
        let amount = self.amount * if self.brighter { self.edges } else { 1.0 };
        let gain = (amount / f64::from(LINES)).clamp(GAINS.0, GAINS.1);
        // What the gain can't give, up to twice the time; what it can't take away, less.
        let lines = (amount / gain).clamp(10.0, 2.0 * f64::from(LINES));
        CameraSettings {
            format: Format::Raw8,
            width: WIDTH,
            height: HEIGHT,
            readout: Readout::Crop,
            origin: None,
            rate_mhz: 60_000,
            tolerance_mhz: 1000,
            exposure_lines: lines as u16,
            gain_sixteenths: gain as u8,
            test_pattern: TestPattern::Off,
            auto_exposure: false,
        }
    }

    /// The settings to change to, after a picture taken with the present ones.
    fn after(&mut self, pixels: &[u8]) -> Option<CameraSettings> {
        let now = Instant::now();
        if now < self.next {
            return None;
        }
        self.next = now + SWITCH;
        if !self.brighter {
            let level = f64::from(level(pixels));
            let change = if level >= 250.0 {
                0.5
            } else {
                BRIGHT / level.max(20.0)
            };
            self.amount = (self.amount * change.clamp(0.5, 2.0))
                .clamp(10.0 * GAINS.0, 2.0 * f64::from(LINES) * GAINS.1);
            self.edges = (BRIGHT / f64::from(edges(pixels).max(1))).min(BRIGHTER.0);
        }
        self.brighter = !self.brighter && self.edges >= BRIGHTER.1;
        Some(self.settings())
    }
}

/// The level all but 3 % of the pixels stay under.
fn level(pixels: &[u8]) -> u8 {
    let mut counts = [0usize; 256];
    for &p in pixels.iter().step_by(37) {
        counts[usize::from(p)] += 1;
    }
    let mut above = pixels.len().div_ceil(37) * 3 / 100;
    for (v, &n) in counts.iter().enumerate().rev() {
        if n > above {
            return v as u8;
        }
        above -= n;
    }
    0
}

/// How bright the board's white is in the darkest tenth of the picture: the picture in 16 x 10
/// cells, the brightest pixel of each.
fn edges(pixels: &[u8]) -> u8 {
    const CELL: usize = 80;
    let (w, h) = (usize::from(WIDTH), usize::from(HEIGHT));
    if pixels.len() != w * h {
        return 0;
    }
    let mut cells = vec![0u8; (w / CELL) * (h / CELL)];
    for y in (0..h).step_by(3) {
        for x in (0..w).step_by(3) {
            let c = &mut cells[y / CELL * (w / CELL) + x / CELL];
            *c = (*c).max(pixels[y * w + x]);
        }
    }
    cells.sort_unstable();
    cells[cells.len() / 10]
}

/// One camera. Dropped, it gets the settings back it had.
pub struct Camera {
    client: Client,
    /// Its state when it first answered: what it is given back.
    before: Option<State>,
    light: Light,
    pixels: Vec<u8>,
}

impl Camera {
    pub fn connect(at: SocketAddr) -> io::Result<Self> {
        Ok(Self {
            client: Client::connect(at, || {})?,
            before: None,
            light: Light::new(),
            pixels: Vec::new(),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.client.camera()
    }

    /// Its MAC address, once it answered.
    pub fn mac(&self) -> Option<[u8; 6]> {
        self.before.as_ref().map(|s| s.mac)
    }

    /// Whether it still answers.
    pub fn connected(&self) -> bool {
        self.client.stats().connected(Instant::now())
    }

    /// Why it refused its settings, if it did.
    pub fn refusal(&self) -> Option<String> {
        let refusal = self.client.stats().refusal?;
        Some(format!("{:?}", refusal.error))
    }

    /// Full rate for the measurement.
    pub fn measure(&self) {
        self.client.send(Command::SetStream(stream(MEASURE_FPS)));
    }

    /// Its next picture, waiting at most `wait`.
    pub fn picture(&mut self, wait: Duration) -> Option<Picture<'_>> {
        if self.before.is_none() {
            let state = self.client.stats().state?;
            self.before = Some(state);
            self.client.send(Command::SetCamera(self.light.settings()));
            self.client.send(Command::SetStream(stream(SEARCH_FPS)));
        }
        let frame = self.client.wait_frame(wait)?;
        let whole = frame.encoding == Encoding::Jpeg
            && (frame.width, frame.height) == (WIDTH, HEIGHT)
            && jpeg::decode(&frame.data, WIDTH, HEIGHT, &mut self.pixels).is_ok();
        let at_us = frame.timestamp_us;
        self.client.recycle(frame.data);
        if !whole {
            return None;
        }
        let state = self.client.stats().state?;
        if let Some(c) = self.light.after(&self.pixels) {
            self.client.send(Command::SetCamera(c));
        }
        let lines = f64::from(state.camera.exposure_lines);
        Some(Picture {
            at_us,
            exposure_us: lines * state.mode.line_ns as f64 / 1e3,
            pixels: &self.pixels,
        })
    }
}

fn stream(max_fps: u16) -> StreamSettings {
    StreamSettings {
        enabled: true,
        encoding: Encoding::Jpeg,
        max_fps,
        jpeg_quality: 90,
        auto_quality: true,
        max_kbps: 0,
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let Some(before) = &self.before else {
            return;
        };
        self.client.send(Command::SetCamera(before.camera));
        self.client.send(Command::SetStream(before.stream));
        // Its state says when it did: an answer alone may be to an earlier request.
        let back = self.client.wait_until(RESTORE, |s| {
            !s.pending
                && s.state
                    .as_ref()
                    .is_some_and(|s| s.camera == before.camera && s.stream == before.stream)
        });
        if back.is_none() {
            eprintln!(
                "camera {} did not confirm that it has its own settings back; restart it",
                short(before.mac)
            );
        }
    }
}

/// The last two bytes of a MAC address, as the boards are called.
pub fn short(mac: [u8; 6]) -> String {
    format!("{:02x}:{:02x}", mac[4], mac[5])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_leaves_out_the_brightest_part() {
        let mut p = vec![100u8; 100_000];
        p[..2000].fill(255);
        assert_eq!(level(&p), 100);
        p[..5000].fill(255);
        assert_eq!(level(&p), 255);
    }

    /// The picture of a scene whose edges get `edge` of the light in its middle.
    fn scene(c: &CameraSettings, edge: f64) -> Vec<u8> {
        let v = 0.02 * f64::from(c.exposure_lines) * f64::from(c.gain_sixteenths);
        (0..usize::from(HEIGHT))
            .flat_map(|y| (0..usize::from(WIDTH)).map(move |x| (x, y)))
            .map(|(x, _)| (v * if x < 200 { edge } else { 1.0 }).min(255.0) as u8)
            .collect()
    }

    /// The light in the middle over the last pictures of a second of them.
    fn settled(edge: f64) -> Vec<f64> {
        let mut l = Light::new();
        let mut seen = Vec::new();
        for _ in 0..20 {
            l.next = Instant::now();
            let c = l.settings();
            assert!((16..=248).contains(&c.gain_sixteenths) && c.exposure_lines <= 220);
            seen.push(0.02 * f64::from(c.exposure_lines) * f64::from(c.gain_sixteenths));
            l.after(&scene(&c, edge));
        }
        seen.split_off(16)
    }

    #[test]
    fn light_suits_the_middle_and_every_other_time_the_dark_edges() {
        let near = |v: f64, want: f64| (v / want - 1.0).abs() < 0.15;
        let even = settled(0.8);
        assert!(even.iter().all(|&v| near(v, 185.0)), "{even:?}");
        let mut dark = settled(0.4);
        dark.sort_by(f64::total_cmp);
        assert!(near(dark[0], 185.0) && near(dark[1], 185.0), "{dark:?}");
        assert!(
            near(dark[2], 185.0 / 0.4) && near(dark[3], 185.0 / 0.4),
            "{dark:?}"
        );
    }
}
