//! The wand calibration from no prior on a synthetic 5-camera rig (`common`): the recovered
//! rig against the truth, starting from nominal intrinsics whose focal length is 20 % off
//! (both ways), with blob noise σ 0.05 px; the world frame from gravity and the floor wand;
//! triangulation with the recovered rig against the true one.

mod common;

use common::{SynthOptions, generate, nominal, rig, rig_errors, session};
use espion_calib::{
    Camera, Intrinsics,
    ba::BaCamera,
    geom::{SplitMix, fit_rigid, triangulate_rays},
    session::{SolveOptions, SolveWarning},
    world::{self, UpSource, WorldOptions},
};
use nalgebra::{Isometry3, Point3, Vector2, Vector3};

/// The plan's tolerances. Distortion: over 99 % of the window; its outermost corner pixels, which the
/// wand's markers can't reach whole, are extrapolated and held to twice the tolerance.
const FOCAL: f64 = 1e-3;
const PRINCIPAL_PX: f64 = 0.5;
const DISTORTION_PX: f64 = 0.1;
const POSITION_M: f64 = 0.002;
const ORIENTATION_DEG: f64 = 0.05;
const SCALE: f64 = 1e-3;

/// Where a solved world frame sits in the true one: its origin's error (m), the angle
/// between the two ups and between the two headings (degrees).
fn frame_error(world_from_rig_cameras: &[Camera], truth: &[Camera]) -> (f64, f64, f64) {
    let got: Vec<Point3<f64>> = world_from_rig_cameras.iter().map(Camera::centre).collect();
    let want: Vec<Point3<f64>> = truth.iter().map(Camera::centre).collect();
    let t = fit_rigid(&got, &want).expect("five cameras");
    let up = (t.rotation * Vector3::z())
        .angle(&Vector3::z())
        .to_degrees();
    let x = t.rotation * Vector3::x();
    let heading = x.y.atan2(x.x).abs().to_degrees();
    (t.translation.vector.norm(), up, heading)
}

/// RMS 3D error (m) of markers triangulated from noisy pixels (σ 0.05 px) with rig `cams`,
/// against their true positions mapped into that rig's frame by `to_rig`.
fn triangulation_rms(truth: &[Camera], cams: &[Camera], to_rig: &Isometry3<f64>) -> f64 {
    let mut rng = SplitMix::new(99);
    let mut sum = 0.0;
    let mut n = 0;
    for _ in 0..2000 {
        let p = Point3::new(
            3.0 * rng.uniform() - 1.5,
            3.0 * rng.uniform() - 1.5,
            0.3 + 1.8 * rng.uniform(),
        );
        let rays: Vec<_> = truth
            .iter()
            .zip(cams)
            .filter_map(|(t, c)| {
                let q = common::image(t, &p)?;
                let noisy = q + Vector2::new(rng.normal(), rng.normal()) * 0.05;
                c.ray(noisy).map(|(o, d)| (o, d.into_inner()))
            })
            .collect();
        // Three views or more: two nearly opposite cameras pin a point badly along their line.
        if rays.len() < 3 {
            continue;
        }
        let got = triangulate_rays(rays).expect("rays cross");
        sum += (got - to_rig * p).norm_squared();
        n += 1;
    }
    (sum / n as f64).sqrt()
}

fn run(focal_factor: f64, seed: u64) {
    let truth = rig(seed);
    let synth = generate(
        &truth,
        &SynthOptions {
            seed,
            ..SynthOptions::default()
        },
    );
    let start = Intrinsics {
        fx: nominal().fx * focal_factor,
        fy: nominal().fy * focal_factor,
        ..nominal()
    };
    let mut s = session(&synth, start, true);
    let t0 = std::time::Instant::now();
    let sol = s.solve(&SolveOptions::default()).expect("solves");
    eprintln!("solve: {:.2} s", t0.elapsed().as_secs_f64());
    let r = &sol.report;
    eprintln!(
        "frames {} selected {} focal sweep {:?} kept ×{} outliers {} σ {:.4} px rms {:.4} px {:?} \
         iterations {}",
        r.frames,
        r.selected,
        r.sweep,
        r.focal_scale,
        r.outliers,
        r.sigma_px,
        r.ba.rms_px,
        r.ba.camera_rms_px,
        r.ba.iterations
    );
    // The live figures: coverage, and the reprojection RMS of frames closed after the solve.
    for (k, _) in synth.frames.iter().take(600) {
        s.close_frame(*k);
    }
    for c in 0..truth.len() {
        let rms = s.coverage().rms(c).expect("frames with the wand");
        eprintln!(
            "camera {c}: coverage {:.0} % of {:?} cells, live rms {rms:.4} px",
            100.0 * s.coverage().fraction(c),
            s.coverage().grid()
        );
        assert!(rms < 0.1);
    }
    let got: Vec<Camera> = truth
        .iter()
        .map(|t| *sol.rig.camera(t.mac).expect("every camera"))
        .collect();
    let (cols, rows) = s.coverage().grid();
    let (errors, scale) = rig_errors(&got, &truth, |i| (s.coverage().cells(i), cols, rows));
    for (i, e) in errors.iter().enumerate() {
        eprintln!(
            "camera {i}: fx {:.4} % fy {:.4} % principal {:.3} px distortion {:.3} px over \
             99 % of the window, at worst {:.3} px (whole mapping {:.3} px) position {:.3} mm \
             orientation {:.4}°",
            e.fx * 100.0,
            e.fy * 100.0,
            e.pp,
            e.distortion_99,
            e.distortion,
            e.mapping,
            e.position * 1000.0,
            e.orientation
        );
    }
    eprintln!("scale {:.4} %", scale * 100.0);
    for e in &errors {
        assert!(e.fx < FOCAL && e.fy < FOCAL, "{e:?}");
        assert!(e.pp < PRINCIPAL_PX, "{e:?}");
        assert!(e.distortion_99 < DISTORTION_PX, "{e:?}");
        assert!(e.distortion < 2.0 * DISTORTION_PX, "{e:?}");
        assert!(e.position < POSITION_M, "{e:?}");
        assert!(e.orientation < ORIENTATION_DEG, "{e:?}");
    }
    assert!(scale < SCALE);

    // World frame: up from the floor wand's plane (the default), checked against gravity (5
    // boards, accelerometers misaligned by σ 0.5°); then up from gravity.
    let w = sol.world.expect("the floor wand found");
    assert_eq!(w.up, UpSource::Floor);
    assert!(!w.flipped);
    assert!(sol.report.warnings.is_empty(), "{:?}", sol.report.warnings);
    // The true world: the floor wand's frame lowered by the sphere's radius.
    let lowered = Isometry3::from_parts(
        (synth.floor.translation.vector - Vector3::z() * espion_calib::Wand::ESPION.diameter / 2.0)
            .into(),
        synth.floor.rotation,
    );
    let truth_world: Vec<Camera> = truth
        .iter()
        .map(|c| Camera {
            pose: lowered.inverse() * c.pose,
            ..*c
        })
        .collect();
    let (origin, up, heading) = frame_error(&got, &truth_world);
    eprintln!(
        "world from the floor: origin {:.3} mm up {:.4}° heading {:.4}°; gravity against the \
         floor {:.3}°, spread {:.3}°",
        origin * 1000.0,
        up,
        heading,
        w.disagreement_deg.unwrap_or(f64::NAN),
        w.gravity_spread_deg.unwrap_or(f64::NAN)
    );
    assert!(origin < POSITION_M && up < 0.05 && heading < 0.05);
    let rig_cams: Vec<BaCamera> = got
        .iter()
        .map(|c| BaCamera {
            intrinsics: c.intrinsics,
            camera_from_rig: (w.world_from_rig.inverse() * c.pose).inverse(),
        })
        .collect();
    let gravity: Vec<_> = synth.gravity.iter().map(|g| Some(*g)).collect();
    let by_gravity = world::locate(
        &rig_cams,
        &gravity,
        &s.frames(),
        &espion_calib::Wand::ESPION,
        &WorldOptions {
            up_from_gravity: true,
            ..WorldOptions::default()
        },
    )
    .expect("the floor wand found");
    assert_eq!(by_gravity.up, UpSource::Gravity(5));
    let on_gravity: Vec<Camera> = got
        .iter()
        .zip(&rig_cams)
        .map(|(c, r)| Camera {
            pose: by_gravity.world_from_rig * r.camera_from_rig.inverse(),
            ..*c
        })
        .collect();
    let (origin, up, heading) = frame_error(&on_gravity, &truth_world);
    eprintln!(
        "world from gravity: origin {:.3} mm up {:.3}° heading {:.4}°",
        origin * 1000.0,
        up,
        heading
    );
    assert!(origin < POSITION_M && up < 0.5 && heading < 0.05);

    // Triangulation with the recovered rig against the true one (rig-relative: the recovered
    // rig mapped onto the truth by its best rigid alignment).
    let align = fit_rigid(
        &truth.iter().map(Camera::centre).collect::<Vec<_>>(),
        &got.iter().map(Camera::centre).collect::<Vec<_>>(),
    )
    .expect("five cameras");
    let true_rms = triangulation_rms(&truth, &truth, &Isometry3::identity());
    let got_rms = triangulation_rms(&truth, &got, &align);
    eprintln!(
        "triangulation RMS: {:.4} mm true rig, {:.4} mm recovered (+{:.1} %)",
        true_rms * 1000.0,
        got_rms * 1000.0,
        (got_rms / true_rms - 1.0) * 100.0
    );
    assert!(got_rms <= 1.1 * true_rms);
}

#[test]
fn recovers_the_rig_from_a_focal_length_20_percent_long() {
    run(1.2, 7);
}

#[test]
fn recovers_the_rig_from_a_focal_length_20_percent_short() {
    run(1.0 / 1.2, 11);
}

/// Accelerometers mounted the wrong way round put the world upside down: said, not passed over.
#[test]
fn a_world_upside_down_is_told() {
    let synth = generate(&rig(7), &SynthOptions::default());
    let mut s = session(&synth, nominal(), true);
    for (c, g) in synth.gravity.iter().enumerate() {
        s.set_gravity(c, Some(-g));
    }
    let sol = s.solve(&SolveOptions::default()).expect("solves");
    let warnings = sol.report.warnings;
    assert!(
        warnings.contains(&SolveWarning::CamerasBelow),
        "{warnings:?}"
    );
    assert!(warnings.contains(&SolveWarning::UpsideDown), "{warnings:?}");
}
