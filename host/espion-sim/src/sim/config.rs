//! The simulation's configuration: one serde struct for the whole run (rig, resolution, scene,
//! optics, faults, PTP, network, seed, duration, blob path), TOML-friendly. Every field has a
//! default, so a scenario file names only what it changes.

use std::fmt;

use espion_calib::camera::{LENS, LENS_F_PX};
use serde::{Deserialize, Serialize};

/// The whole simulation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Seed of every random draw.
    pub seed: u64,
    /// Length of the run, s: frames `0..⌊duration · 120⌋`.
    pub duration_s: f64,
    /// How each board's blobs are made.
    pub blobs: BlobPath,
    pub rig: RigConfig,
    pub scene: SceneConfig,
    pub optics: OpticsConfig,
    pub faults: FaultsConfig,
    pub ptp: PtpConfig,
    pub network: NetworkConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            seed: 1,
            duration_s: 10.0,
            blobs: BlobPath::Analytic,
            rig: RigConfig::default(),
            scene: SceneConfig::default(),
            optics: OpticsConfig::default(),
            faults: FaultsConfig::default(),
            ptp: PtpConfig::default(),
            network: NetworkConfig::default(),
        }
    }
}

/// How a board's blobs are made from what its camera sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobPath {
    /// From the projected spots directly: centres plus Gaussian noise, spots the detector
    /// could not split merged into one. Fast.
    Analytic,
    /// Spots rendered into a RAW8 frame with background and noise, through the board's
    /// detector ([`FrameDetector`](crate::detect::FrameDetector)) and area filter.
    Rendered,
}

/// The sensor window the boards stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// 640 × 400, 2 × 2 binned (the default).
    Binned,
    /// 1280 × 800, the full array.
    Full,
}

impl Resolution {
    /// Width and height of the window.
    pub const fn size(self) -> (u16, u16) {
        match self {
            Self::Binned => (640, 400),
            Self::Full => (1280, 800),
        }
    }

    /// Pixels of the window per full-resolution pixel.
    pub const fn scale(self) -> f64 {
        match self {
            Self::Binned => 0.5,
            Self::Full => 1.0,
        }
    }
}

/// The cameras and their boards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RigConfig {
    pub resolution: Resolution,
    /// Where each camera is and what it looks at; the board order.
    pub cameras: Vec<Placement>,
    /// The nominal lens, at full resolution.
    pub lens: LensConfig,
    /// How far each camera's true calibration is from the nominal one.
    pub spread: SpreadConfig,
    pub accel: AccelConfig,
    /// Cameras knocked out of place during the run.
    pub bumps: Vec<BumpConfig>,
}

impl Default for RigConfig {
    fn default() -> Self {
        Self {
            resolution: Resolution::Binned,
            cameras: default_cameras(),
            lens: LensConfig::default(),
            spread: SpreadConfig::default(),
            accel: AccelConfig::default(),
            bumps: Vec::new(),
        }
    }
}

/// The default rig of a 4 × 4 × 2.5 m room: four cameras high in the corners at
/// (±1.9, ±1.9, 2.4) m aimed at (0, 0, 1.25) m, and one on the floor in the middle at
/// (0, 0, 0.05) m looking straight up.
pub fn default_cameras() -> Vec<Placement> {
    let corner = |x: f64, y: f64| Placement {
        position: [x, y, 2.4],
        target: [0.0, 0.0, 1.25],
    };
    vec![
        corner(1.9, 1.9),
        corner(-1.9, 1.9),
        corner(-1.9, -1.9),
        corner(1.9, -1.9),
        Placement {
            position: [0.0, 0.0, 0.05],
            target: [0.0, 0.0, 2.5],
        },
    ]
}

/// A camera's nominal place: its centre and the point its optical axis goes through, the
/// picture's rows level (x horizontal); a camera looking straight up or down has its x along
/// the world's +x.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// m, world.
    pub position: [f64; 3],
    /// m, world.
    pub target: [f64; 3],
}

/// The nominal lens at 1280 × 800: the cameras' (`espion_calib::camera::LENS`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LensConfig {
    /// Focal length, px.
    pub f_px: f64,
    /// Radial Brown-Conrady coefficients on normalized coordinates.
    pub k1: f64,
    pub k2: f64,
    pub k3: f64,
    pub k4: f64,
}

impl Default for LensConfig {
    fn default() -> Self {
        Self {
            f_px: LENS_F_PX,
            k1: LENS.k1,
            k2: LENS.k2,
            k3: LENS.k3,
            k4: LENS.k4,
        }
    }
}

/// The spread of the true calibrations around the nominal one. Uniform draws within ± each
/// value.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpreadConfig {
    /// Focal length, percent.
    pub focal_pct: f64,
    /// Principal point from the window's centre, px at full resolution.
    pub principal_px: f64,
    /// Added to k1, k2, k3 and k4.
    pub k1: f64,
    pub k2: f64,
    pub k3: f64,
    pub k4: f64,
    /// p1 and p2.
    pub tangential: f64,
    /// The camera's centre from its placement, m per axis.
    pub position_m: f64,
    /// Its orientation from the placement's, degrees per axis.
    pub rotation_deg: f64,
}

impl Default for SpreadConfig {
    fn default() -> Self {
        Self {
            focal_pct: 3.0,
            principal_px: 8.0,
            k1: 0.01,
            k2: 0.02,
            k3: 0.02,
            k4: 0.02,
            tangential: 5e-4,
            position_m: 0.02,
            rotation_deg: 1.0,
        }
    }
}

/// The boards' accelerometers.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccelConfig {
    /// Standard deviation of each mounting angle against the camera's axes, degrees.
    pub misalignment_deg: f64,
    /// Standard deviation of each axis of the low-passed gravity a state reports, µg.
    pub noise_ug: f64,
}

impl Default for AccelConfig {
    fn default() -> Self {
        Self {
            misalignment_deg: 0.5,
            noise_ug: 300.0,
        }
    }
}

/// A camera knocked at `at_s`: its true pose turns by `rotation_deg` about a seeded axis and
/// moves by `translation_mm` in a seeded direction, and its board's bump counter moves.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BumpConfig {
    pub at_s: f64,
    /// Index in [`RigConfig::cameras`].
    pub camera: usize,
    #[serde(default = "default_bump_rotation")]
    pub rotation_deg: f64,
    #[serde(default = "default_bump_translation")]
    pub translation_mm: f64,
}

fn default_bump_rotation() -> f64 {
    1.0
}

fn default_bump_translation() -> f64 {
    5.0
}

/// What the cameras look at.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SceneConfig {
    pub markers: MarkersConfig,
    /// The calibration wand's session; `None`: no wand.
    pub wand: Option<WandConfig>,
    pub occluders: OccludersConfig,
}

/// Free markers: spheres on smooth random paths in a box.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarkersConfig {
    pub count: usize,
    /// Fastest speed a path reaches, m/s.
    pub max_speed_mps: f64,
    /// The box the paths keep to, m.
    pub low: [f64; 3],
    pub high: [f64; 3],
    /// Sphere diameter, m.
    pub diameter_m: f64,
}

impl Default for MarkersConfig {
    fn default() -> Self {
        Self {
            count: 10,
            max_speed_mps: 3.0,
            low: [-1.6, -1.6, 0.2],
            high: [1.6, 1.6, 2.2],
            diameter_m: 0.014,
        }
    }
}

/// The calibration session with the T wand (`espion_calib::Wand::ESPION`): from `start_s` it
/// is waved for `wave_s` over every camera's whole image in turn (a scan from edge to edge,
/// corners included, in every orientation, seen by at least one other camera), laid down on
/// the floor over `place_s`, then held still there for `floor_s`, and stays there.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WandConfig {
    pub start_s: f64,
    pub wave_s: f64,
    pub place_s: f64,
    pub floor_s: f64,
    /// Where it lies on the floor.
    pub floor: FloorPose,
}

impl Default for WandConfig {
    fn default() -> Self {
        Self {
            start_s: 0.0,
            wave_s: 40.0,
            place_s: 2.0,
            floor_s: 4.0,
            floor: FloorPose::default(),
        }
    }
}

/// The wand on the floor: its origin marker above (x, y) and its bar (+x) turned `yaw_deg`
/// from the room's x. The room's centre holds the floor camera, so by default the wand lies
/// beside it, square to the room.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FloorPose {
    pub x: f64,
    pub y: f64,
    pub yaw_deg: f64,
}

impl Default for FloorPose {
    fn default() -> Self {
        Self {
            x: 0.6,
            y: -0.6,
            yaw_deg: 0.0,
        }
    }
}

/// People walking the room: vertical cylinders from the floor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OccludersConfig {
    pub count: usize,
    pub radius_m: f64,
    pub height_m: f64,
    pub max_speed_mps: f64,
}

impl Default for OccludersConfig {
    fn default() -> Self {
        Self {
            count: 0,
            radius_m: 0.2,
            height_m: 1.8,
            max_speed_mps: 1.4,
        }
    }
}

/// The light: exposure, lens blur, the markers' brightness, the sensor's background.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpticsConfig {
    /// Exposure (and LED pulse), µs.
    pub exposure_us: u32,
    /// The sensor's latency from the trigger to the exposure's start (`L`), µs.
    pub trigger_latency_us: u32,
    /// Gaussian σ of the lens blur in 640 × 400 pixels (twice that at full resolution).
    pub blur_px: f64,
    /// A marker's image brightness (8-bit, above the background) 1 m away on the optical
    /// axis; it falls with the square of the distance and with the LED ring's angle.
    pub radiance_1m: f64,
    /// The LED ring's brightness off its axis is `cos^ring_exponent` of the angle.
    pub ring_exponent: f64,
    /// Gaussian σ of the analytic blobs' centres, px per axis.
    pub centre_noise_px: f64,
    /// The background (8-bit) and its noise σ.
    pub background: u8,
    pub background_sigma: f64,
}

impl Default for OpticsConfig {
    fn default() -> Self {
        Self {
            exposure_us: 500,
            trigger_latency_us: 20,
            blur_px: 0.7,
            radiance_1m: 5000.0,
            ring_exponent: 2.0,
            centre_noise_px: 0.05,
            background: 10,
            background_sigma: 1.0,
        }
    }
}

/// The faults, each off by default.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FaultsConfig {
    /// Spots too close for the detector to split come out as one blob (analytic path; the
    /// rendered path's detector does it itself). `false`: an ideal detector.
    pub merge: bool,
    /// Ambient IR spots per camera lit in every frame (lamps, reflections).
    pub ambient_static: usize,
    /// Ambient spots per camera that flicker, each lit in a frame with probability
    /// `flicker_on`.
    pub ambient_flicker: usize,
    pub flicker_on: f64,
    /// Every `dark_every`-th frame (`k % dark_every == dark_every - 1`) the LEDs are off:
    /// ambient spots only, `FrameBlobs::DARK`. 0: none.
    pub dark_every: u64,
    /// Probability a datagram is lost.
    pub loss: f64,
    /// Probability a datagram arrives late, and the range of its extra delay, ms.
    pub late: f64,
    pub late_ms: [f64; 2],
}

impl Default for FaultsConfig {
    fn default() -> Self {
        Self {
            merge: true,
            ambient_static: 0,
            ambient_flicker: 0,
            flicker_on: 0.5,
            dark_every: 0,
            loss: 0.0,
            late: 0.0,
            late_ms: [5.0, 30.0],
        }
    }
}

/// The boards' PTP clocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PtpConfig {
    /// Trigger jitter per frame, ns (σ).
    pub jitter_ns: f64,
    /// Slow wander of a locked board's offset, ns (amplitude).
    pub wander_ns: f64,
    /// σ of a board's rate error in holdover, ppb.
    pub holdover_ppb: f64,
    /// Time without the grandmaster's Announce before the boards elect another, s.
    pub announce_timeout_s: f64,
    /// A board back on the link listens this long before it chooses its master, s.
    pub listen_s: f64,
    /// A board is uncalibrated (not locked) this long while it locks to a new master, s.
    pub relock_s: f64,
    /// Grandmaster failovers.
    pub failovers: Vec<FailoverConfig>,
}

impl Default for PtpConfig {
    fn default() -> Self {
        Self {
            jitter_ns: 10.0,
            wander_ns: 20.0,
            holdover_ppb: 100.0,
            announce_timeout_s: 3.0,
            listen_s: 1.0,
            relock_s: 2.0,
            failovers: Vec::new(),
        }
    }
}

/// The grandmaster's link goes down at `at_s` for `outage_s`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailoverConfig {
    pub at_s: f64,
    #[serde(default = "default_outage")]
    pub outage_s: f64,
}

fn default_outage() -> f64 {
    5.0
}

/// The network between the boards and the host, and the host's clock.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// Range of the boards' base one-way latency, µs (one seeded value per board).
    pub latency_us: [f64; 2],
    /// Mean of the exponential queueing delay added to each datagram, µs.
    pub jitter_us: f64,
    /// Period of the host's polls, which each board answers with its state, ms.
    pub poll_ms: f64,
    /// The host clock's rate error against network time, ppm.
    pub host_ppm: f64,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            latency_us: [80.0, 250.0],
            jitter_us: 20.0,
            poll_ms: 250.0,
            host_ppm: 12.0,
        }
    }
}

/// Why a configuration cannot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "simulation config: {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    /// Reads a scenario's TOML.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|e| ConfigError(e.to_string()))
    }

    /// Frames each board takes over the run.
    pub fn frames(&self) -> u64 {
        (self.duration_s.max(0.0) * super::FRAME_HZ as f64).floor() as u64
    }

    /// Checks what the simulation cannot run with.
    pub fn check(&self) -> Result<(), ConfigError> {
        let bad = |m: String| Err(ConfigError(m));
        let n = self.rig.cameras.len();
        if n == 0 || n > 200 {
            return bad(format!("{n} cameras, expected 1 to 200"));
        }
        if !(self.duration_s.is_finite() && self.duration_s >= 0.0) {
            return bad(format!("duration {} s", self.duration_s));
        }
        for b in &self.rig.bumps {
            if b.camera >= n {
                return bad(format!("bump of camera {} of {n}", b.camera));
            }
        }
        let f = &self.faults;
        for (name, p) in [
            ("loss", f.loss),
            ("late", f.late),
            ("flicker_on", f.flicker_on),
        ] {
            if !(0.0..=1.0).contains(&p) {
                return bad(format!("{name} {p}, expected a probability"));
            }
        }
        if !(f.late_ms[0] >= 0.0 && f.late_ms[0] <= f.late_ms[1]) {
            return bad(format!("late_ms {:?}", f.late_ms));
        }
        let l = self.network.latency_us;
        if !(l[0] >= 0.0 && l[0] <= l[1]) {
            return bad(format!("latency_us {l:?}"));
        }
        if self.network.poll_ms <= 0.0 {
            return bad(format!("poll_ms {}", self.network.poll_ms));
        }
        let o = &self.optics;
        if o.exposure_us == 0 || o.blur_px <= 0.0 || o.radiance_1m <= 0.0 {
            return bad("exposure, blur and radiance must be positive".into());
        }
        let m = &self.scene.markers;
        if (0..3).any(|i| m.low[i] > m.high[i]) {
            return bad(format!("marker box {:?} to {:?}", m.low, m.high));
        }
        let p = &self.ptp;
        if p.announce_timeout_s < 0.0 || p.listen_s < 0.0 || p.relock_s < 0.0 {
            return bad("PTP times must not be negative".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scenario_names_only_what_it_changes() {
        let c = Config::from_toml(
            r#"
            seed = 7
            duration_s = 3.0
            blobs = "rendered"
            [rig]
            resolution = "full"
            bumps = [{ at_s = 1.0, camera = 2 }]
            [scene.wand]
            wave_s = 20.0
            [faults]
            loss = 0.01
            [[ptp.failovers]]
            at_s = 2.0
            "#,
        )
        .unwrap();
        assert_eq!(c.seed, 7);
        assert_eq!(c.blobs, BlobPath::Rendered);
        assert_eq!(c.rig.resolution, Resolution::Full);
        assert_eq!(c.rig.cameras.len(), 5);
        assert_eq!(c.rig.bumps[0].rotation_deg, 1.0);
        assert_eq!(c.scene.wand.unwrap().wave_s, 20.0);
        assert_eq!(c.scene.wand.unwrap().floor_s, 4.0);
        assert_eq!(c.ptp.failovers[0].outage_s, 5.0);
        assert_eq!(c.frames(), 360);
        c.check().unwrap();
        let back = Config::from_toml(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert!(Config::from_toml("sed = 1").is_err());
    }
}
