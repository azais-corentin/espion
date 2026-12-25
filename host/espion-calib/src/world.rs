//! The world frame of a solved rig: up from the plane of the wand lying on the floor, checked
//! against the cameras' gravity vectors (each rotated into the rig by its camera's solved
//! orientation, then averaged), which also tell which side of the plane is up; the origin at
//! the floor wand's [`Wand::ORIGIN`] marker lowered by the sphere's radius; +x towards
//! [`Wand::SHORT`], +y towards [`Wand::SIDE`] (away from it if the wand lies upside down), +z
//! up. The floor sets up to about 0.01°; gravity only as well as the accelerometers are
//! mounted (0.1–0.2° for σ 0.5°), so it is the check, and the disagreement is reported: more
//! than a degree means a misread accelerometer or a floor that is not level.
//!
//! The floor wand is found as the wand held still for at least a second (its markers within
//! a few millimetres); of several such spells, the lowest along gravity (the last one
//! without gravity). Its pose is fitted to every view of that spell with the rig held.

use nalgebra::{
    Isometry3, Matrix3, Point3, Rotation3, Translation3, UnitQuaternion, Vector2, Vector3,
};

use crate::{
    ba::{self, BaCamera, BaOptions, BaView, Fixed},
    init::wand_pose,
    session::WandFrame,
    wand::Wand,
};

/// The world frame's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldOptions {
    /// Frames per second of `k` (`T(k)`).
    pub frame_rate: f64,
    /// Shortest stillness that counts as lying on the floor, seconds.
    pub still_seconds: f64,
    /// Largest movement of any marker during the stillness, metres.
    /// Above the noise of one frame's wand pose: with 0.1 px of blob noise the markers of a wand
    /// at rest 3 m away are up to 4 mm off.
    pub still_m: f64,
    /// Longest gap between frames of the wand within one spell, seconds.
    pub max_gap_s: f64,
    /// Take up from the cameras' mean gravity instead of the floor wand's normal (the floor's
    /// tilt against it is still reported).
    pub up_from_gravity: bool,
}

impl Default for WorldOptions {
    fn default() -> Self {
        Self {
            frame_rate: 120.0,
            still_seconds: 1.0,
            still_m: 0.005,
            max_gap_s: 0.25,
            up_from_gravity: false,
        }
    }
}

/// Where up came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpSource {
    /// The mean of this many cameras' gravity ([`WorldOptions::up_from_gravity`]).
    Gravity(usize),
    /// The floor wand's normal (the default).
    Floor,
}

/// The world frame found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct World {
    pub world_from_rig: Isometry3<f64>,
    pub up: UpSource,
    /// Angle between gravity's up and the floor wand's normal, degrees (`None` without
    /// gravity).
    pub disagreement_deg: Option<f64>,
    /// Largest angle between one camera's gravity and their mean, degrees.
    pub gravity_spread_deg: Option<f64>,
    /// First and last frame of the floor spell.
    pub floor_frames: (u64, u64),
    /// The floor wand's pose, rig from wand.
    pub floor_wand: Isometry3<f64>,
    /// The floor wand lies upside down (its normal points against gravity): +y is then away
    /// from SIDE.
    pub flipped: bool,
}

/// Why there is no world frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldError {
    /// The wand never lay still for long enough.
    NoFloor,
}

impl std::fmt::Display for WorldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the wand never lay still on the floor for long enough")
    }
}

impl std::error::Error for WorldError {}

/// The world frame of the rig `cameras` (rig frame) from each camera's `gravity` (camera
/// axes, pointing down) and the session's `frames`.
pub fn locate(
    cameras: &[BaCamera],
    gravity: &[Option<Vector3<f64>>],
    frames: &[WandFrame],
    wand: &Wand,
    opts: &WorldOptions,
) -> Result<World, WorldError> {
    // Gravity's down in the rig.
    let downs: Vec<Vector3<f64>> = cameras
        .iter()
        .zip(gravity)
        .filter_map(|(c, g)| {
            let g = (*g)?;
            (g.norm() > 0.0).then(|| (c.camera_from_rig.rotation.inverse() * g).normalize())
        })
        .collect();
    let up_g = (!downs.is_empty()).then(|| -downs.iter().sum::<Vector3<f64>>().normalize());
    let spread = up_g.map(|u| {
        downs
            .iter()
            .map(|d| (-d).angle(&u).to_degrees())
            .fold(0.0, f64::max)
    });

    // Every frame's wand, from the solved rig.
    let poses: Vec<Isometry3<f64>> = cameras.iter().map(|c| c.camera_from_rig).collect();
    let mut track: Vec<(usize, [Point3<f64>; 4])> = Vec::new();
    for (i, f) in frames.iter().enumerate() {
        let normalized: Vec<Option<[Vector2<f64>; 4]>> = f
            .views
            .iter()
            .map(|v| {
                let k = &cameras[v.camera].intrinsics;
                let mut out = [Vector2::zeros(); 4];
                for (o, p) in out.iter_mut().zip(v.pixels) {
                    *o = k.normalized(p)?;
                }
                Some(out)
            })
            .collect();
        if let Some(p) = wand_pose(f, &normalized, &poses, wand, 0.01) {
            track.push((i, wand.markers.map(|m| p * m)));
        }
    }

    // Spells of stillness.
    let max_gap = (opts.max_gap_s * opts.frame_rate).ceil() as u64;
    let min_len = (opts.still_seconds * opts.frame_rate).ceil() as u64;
    let mut best: Option<(usize, usize, f64)> = None;
    let mut i = 0;
    while i < track.len() {
        let reference = track[i].1;
        let mut j = i + 1;
        while j < track.len()
            && frames[track[j].0].k - frames[track[j - 1].0].k <= max_gap
            && track[j]
                .1
                .iter()
                .zip(&reference)
                .all(|(a, b)| (a - b).norm() <= opts.still_m)
        {
            j += 1;
        }
        let (k0, k1) = (frames[track[i].0].k, frames[track[j - 1].0].k);
        if k1 - k0 >= min_len {
            // Lower is better with gravity; later is better without.
            let score = match up_g {
                Some(u) => -reference[1].coords.dot(&u),
                None => k1 as f64,
            };
            if best.is_none_or(|b| score > b.2) {
                best = Some((i, j, score));
            }
        }
        i = j;
    }
    let (i, j, _) = best.ok_or(WorldError::NoFloor)?;

    // The floor wand fitted to every view of the spell.
    let mut views = Vec::new();
    let mut mean = [Vector3::zeros(); 4];
    for (fi, pts) in &track[i..j] {
        for (m, p) in mean.iter_mut().zip(pts) {
            *m += p.coords;
        }
        views.extend(frames[*fi].views.iter().map(|v| BaView {
            frame: 0,
            camera: v.camera,
            pixels: v.pixels,
            active: true,
        }));
    }
    let n = (j - i) as f64;
    let mean = mean.map(|m| Point3::from(m / n));
    let start = crate::geom::fit_rigid(&wand.markers, &mean).ok_or(WorldError::NoFloor)?;
    let mut held = cameras.to_vec();
    let mut floor = [start];
    ba::adjust(
        &mut held,
        &mut floor,
        &views,
        wand,
        &BaOptions {
            fixed: Fixed::ALL,
            hold_poses: true,
            huber_px: 1.0,
            max_iterations: 20,
            ..BaOptions::default()
        },
    );
    let floor_wand = floor[0];

    let normal = floor_wand.rotation * Vector3::z();
    let flipped = up_g.is_some_and(|u| normal.dot(&u) < 0.0);
    let floor_up = if flipped { -normal } else { normal };
    let (up, source) = match up_g {
        Some(u) if opts.up_from_gravity => (u, UpSource::Gravity(downs.len())),
        _ => (floor_up, UpSource::Floor),
    };
    let disagreement_deg = up_g.map(|u| floor_up.angle(&u).to_degrees());
    let bar = floor_wand.rotation * Vector3::x();
    let ex = (bar - up * bar.dot(&up)).normalize();
    let ey = up.cross(&ex);
    let origin = floor_wand * wand.markers[Wand::ORIGIN] - up * (wand.diameter / 2.0);
    let r = Matrix3::from_rows(&[ex.transpose(), ey.transpose(), up.transpose()]);
    let rot = UnitQuaternion::from_rotation_matrix(&Rotation3::from_matrix_unchecked(r));
    let world_from_rig = Isometry3::from_parts(Translation3::from(-(rot * origin.coords)), rot);
    Ok(World {
        world_from_rig,
        up: source,
        disagreement_deg,
        gravity_spread_deg: spread,
        floor_frames: (frames[track[i].0].k, frames[track[j - 1].0].k),
        floor_wand,
        flipped,
    })
}
