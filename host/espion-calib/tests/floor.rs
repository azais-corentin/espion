//! The floor wand found from far away: the printed wand at rest 3 m from three cameras, with
//! twice the usual blob noise; and on a shiny floor, where one camera takes its mirror image for it now
//! and then.

mod common;

use common::{image, look_at, nominal};
use espion_calib::{
    Camera, Mac, Wand,
    ba::BaCamera,
    geom::SplitMix,
    session::{View, WandFrame},
    world::{self, World, WorldOptions},
};
use nalgebra::{Isometry3, Point3, Translation3, UnitQuaternion, Vector2, Vector3};

/// The floor found, and where it is, for the wand at rest for 2 s; `mirror` says in which frames the
/// first camera shows which markers' mirror images in the floor instead.
fn floor(seed: u64, mirror: impl Fn(u64, usize) -> bool) -> (World, Isometry3<f64>) {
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
    let mut rng = SplitMix::new(seed);
    let frames: Vec<WandFrame> = (0..240)
        .map(|k| WandFrame {
            k,
            views: cameras
                .iter()
                .enumerate()
                .map(|(camera, c)| View {
                    camera,
                    pixels: std::array::from_fn(|i| {
                        let mut p = floor * wand.markers[i];
                        if camera == 0 && mirror(k, i) {
                            p.z = -p.z;
                        }
                        image(c, &p).expect("in the picture")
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
    (w, floor)
}

#[test]
fn a_small_wand_at_rest_3_m_away_is_the_floor() {
    for seed in 0..10 {
        let (w, floor) = floor(seed, |_, _| false);
        let off = (w.floor_wand.translation.vector - floor.translation.vector).norm();
        assert!(off < 5e-4, "seed {seed}: {off} m off");
    }
}

#[test]
fn mirror_images_in_the_floor_neither_hide_nor_move_it() {
    for seed in 0..10 {
        // One frame in 15, and 0.23 s without a break.
        let (w, floor) = floor(seed, |k, _| k % 15 == 3 || (100..128).contains(&k));
        let off = (w.floor_wand.translation.vector - floor.translation.vector).norm();
        let tilt = w.floor_wand.rotation.angle_to(&floor.rotation).to_degrees();
        assert!(
            off < 5e-4 && tilt < 0.2,
            "seed {seed}: {off} m, {tilt}° off"
        );
        let (first, last) = w.floor_frames;
        assert!(last - first > 200, "seed {seed}: {first}..{last}");
    }
}

/// A camera near the floor sees each ball and its mirror image: two of each may look like the wand,
/// for as long as it lies there.
#[test]
fn balls_mixed_with_mirror_images_for_most_of_the_rest_do_not_tilt_it() {
    for seed in 0..10 {
        let mixed = |k, marker| k % 5 != 0 && [Wand::LONG, Wand::SIDE].contains(&marker);
        let (w, floor) = floor(seed, mixed);
        let off = (w.floor_wand.translation.vector - floor.translation.vector).norm();
        let tilt = w.floor_wand.rotation.angle_to(&floor.rotation).to_degrees();
        assert!(
            off < 5e-4 && tilt < 0.2,
            "seed {seed}: {off} m, {tilt}° off"
        );
    }
}
