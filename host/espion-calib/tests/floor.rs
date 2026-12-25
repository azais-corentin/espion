//! The floor wand found from far away: the printed wand at rest 3 m from three cameras, with
//! twice the usual blob noise.

mod common;

use common::{image, look_at, nominal};
use espion_calib::{
    Camera, Mac, Wand,
    ba::BaCamera,
    geom::SplitMix,
    session::{View, WandFrame},
    world::{self, WorldOptions},
};
use nalgebra::{Isometry3, Point3, Translation3, UnitQuaternion, Vector2, Vector3};

#[test]
fn a_small_wand_at_rest_3_m_away_is_the_floor() {
    let wand = Wand::parse(include_str!("../../../hardware/wand/wand-24cm.toml")).unwrap();
    let cameras: Vec<Camera> = [-1.0f64, 0.0, 1.0]
        .iter()
        .map(|a| Camera {
            mac: Mac::default(),
            intrinsics: nominal(),
            pose: look_at(
                Point3::new(2.2 * a.cos(), 2.2 * a.sin(), 2.0),
                Point3::origin(),
                0.0,
            ),
        })
        .collect();
    let floor = Isometry3::from_parts(
        Translation3::new(0.1, -0.1, wand.diameter / 2.0),
        UnitQuaternion::from_axis_angle(&Vector3::z_axis(), 0.5),
    );
    for seed in 0..10 {
        let mut rng = SplitMix::new(seed);
        let frames: Vec<WandFrame> = (0..240)
            .map(|k| WandFrame {
                k,
                views: cameras
                    .iter()
                    .enumerate()
                    .map(|(camera, c)| View {
                        camera,
                        pixels: wand.markers.map(|m| {
                            image(c, &(floor * m)).expect("in the picture")
                                + Vector2::new(rng.normal(), rng.normal()) * 0.1
                        }),
                    })
                    .collect(),
            })
            .collect();
        let rig: Vec<BaCamera> = cameras
            .iter()
            .map(|c| BaCamera {
                intrinsics: c.intrinsics,
                camera_from_rig: c.pose.inverse(),
            })
            .collect();
        let gravity: Vec<_> = cameras
            .iter()
            .map(|c| Some(c.pose.rotation.inverse() * -Vector3::z()))
            .collect();
        let w = world::locate(&rig, &gravity, &frames, &wand, &WorldOptions::default())
            .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        let off = (w.floor_wand.translation.vector - floor.translation.vector).norm();
        assert!(off < 5e-4, "seed {seed}: {off} m off");
    }
}
