//! The simulated cameras project as the closed form of a pinhole with radial distortion says,
//! and the analytic blobs land on the projections within their noise.

use espion_calib::camera::{LENS, LENS_F_PX};
use espion_proto::cam::Message;
use espion_sim::sim::{
    Config, Simulation,
    config::{MarkersConfig, SceneConfig, SpreadConfig},
};
use nalgebra::Point3;

/// The floor camera with no perturbation: at (0, 0, 0.05) looking straight up, its x along
/// the world's x and its y along the world's y, f = `LENS_F_PX` / 2, the principal point at the
/// window's centre, the radial terms the nominal lens's.
fn floor_pixel(p: [f64; 3]) -> [f64; 2] {
    let (x, y) = (p[0] / (p[2] - 0.05), p[1] / (p[2] - 0.05));
    let r2 = x * x + y * y;
    let radial =
        1.0 + LENS.k1 * r2 + LENS.k2 * r2.powi(2) + LENS.k3 * r2.powi(3) + LENS.k4 * r2.powi(4);
    let f = LENS_F_PX / 2.0;
    [f * x * radial + 319.5, f * y * radial + 199.5]
}

#[test]
fn the_floor_camera_projects_as_the_closed_form() {
    let cfg = Config {
        duration_s: 2.0,
        rig: espion_sim::sim::config::RigConfig {
            spread: SpreadConfig {
                focal_pct: 0.0,
                principal_px: 0.0,
                k1: 0.0,
                k2: 0.0,
                k3: 0.0,
                k4: 0.0,
                tangential: 0.0,
                position_m: 0.0,
                rotation_deg: 0.0,
            },
            ..Default::default()
        },
        scene: SceneConfig {
            markers: MarkersConfig {
                count: 6,
                ..MarkersConfig::default()
            },
            ..SceneConfig::default()
        },
        ..Config::default()
    };
    let mut sim = Simulation::new(cfg).unwrap();
    let mut scene_markers = Vec::new();
    let (mut checked, mut worst_blob) = (0, 0.0f64);
    while let Some(f) = sim.step() {
        let floor = &f.truth.boards[4];
        sim.scene()
            .markers(floor.exposure_ns * 1e-9, &mut scene_markers);
        let blobs: Vec<_> = match Message::decode(&f.datagrams[4].bytes).unwrap() {
            Message::Blobs(b) => b.blobs().collect(),
            m => panic!("{m:?}"),
        };
        for s in &floor.seen {
            let p = scene_markers.iter().find(|m| m.0 == s.marker).unwrap().1;
            let want = floor_pixel([p.x, p.y, p.z]);
            assert!(
                (s.pixel[0] - want[0]).abs() < 1e-6 && (s.pixel[1] - want[1]).abs() < 1e-6,
                "{:?} vs {want:?}",
                s.pixel
            );
            checked += 1;
            if let (Some(i), false) = (s.blob, s.merged) {
                let b = blobs[usize::from(i)];
                let e = ((f64::from(b.x_px()) - want[0]).powi(2)
                    + (f64::from(b.y_px()) - want[1]).powi(2))
                .sqrt();
                worst_blob = worst_blob.max(e);
            }
        }
    }
    assert!(checked > 100, "only {checked} sightings");
    // σ 0.05 px per axis plus the 1/256 px rounding: 6σ.
    assert!(
        worst_blob < 0.3,
        "worst blob {worst_blob} px from its projection"
    );
    // And the camera centre itself: a point straight above it lands on the principal point.
    let cam = sim.rig().cameras[4].camera;
    let c = cam.project(&Point3::new(0.0, 0.0, 2.0)).unwrap();
    assert!((c.x - 319.5).abs() < 1e-9 && (c.y - 199.5).abs() < 1e-9);
}
