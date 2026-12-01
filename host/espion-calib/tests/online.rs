//! Online upkeep of a calibrated rig with ordinary tracked markers: the extrinsics-only
//! refinement recovers moved cameras without moving the rig's gauge, and the drift monitor
//! flags a camera that moved (by its reprojection error) or was bumped (by its counter).

mod common;

use common::{image, rig};
use espion_calib::{
    Camera,
    drift::{Drift, DriftOptions, Status},
    geom::{SplitMix, fit_similarity, triangulate_rays},
    refine::{RefineOptions, Sighting, refine},
};
use nalgebra::{Isometry3, Point2, Point3, Translation3, UnitQuaternion, Vector2, Vector3};

fn random_point(rng: &mut SplitMix) -> Point3<f64> {
    Point3::new(
        3.0 * rng.uniform() - 1.5,
        3.0 * rng.uniform() - 1.5,
        0.3 + 1.8 * rng.uniform(),
    )
}

/// The noisy pixels (σ 0.05 px) of `p` in each camera of `actual` that images it.
fn sights(actual: &[Camera], p: &Point3<f64>, rng: &mut SplitMix) -> Vec<(usize, Point2<f64>)> {
    actual
        .iter()
        .enumerate()
        .filter_map(|(c, cam)| {
            image(cam, p).map(|q| (c, q + Vector2::new(rng.normal(), rng.normal()) * 0.05))
        })
        .collect()
}

/// `cam` turned by `deg` about `axis` (camera frame) and moved by `shift` (world, metres).
fn moved(cam: &Camera, axis: Vector3<f64>, deg: f64, shift: Vector3<f64>) -> Camera {
    let turn = UnitQuaternion::from_scaled_axis(axis.normalize() * deg.to_radians());
    Camera {
        pose: Isometry3::from_parts(
            Translation3::from(cam.pose.translation.vector + shift),
            cam.pose.rotation * turn,
        ),
        ..*cam
    }
}

/// Worst position (m) and orientation (degrees) error of `got` against `truth` after the
/// best similarity alignment (the refinement holds the scale it was given), and that
/// alignment's scale error (relative).
fn worst(got: &[Camera], truth: &[Camera]) -> (f64, f64, f64) {
    let (a, s) = fit_similarity(
        &got.iter().map(Camera::centre).collect::<Vec<_>>(),
        &truth.iter().map(Camera::centre).collect::<Vec<_>>(),
    )
    .expect("five cameras");
    let (p, r) = got.iter().zip(truth).fold((0.0, 0.0), |(p, r), (g, t)| {
        let centre = a * Point3::from(g.pose.translation.vector * s);
        (
            f64::max(p, (centre.coords - t.pose.translation.vector).norm()),
            f64::max(
                r,
                (a.rotation * g.pose.rotation)
                    .angle_to(&t.pose.rotation)
                    .to_degrees(),
            ),
        )
    });
    (p, r, s - 1.0)
}

fn mean_centre(cams: &[Camera]) -> Vector3<f64> {
    cams.iter()
        .map(|c| c.pose.translation.vector)
        .sum::<Vector3<f64>>()
        / cams.len() as f64
}

fn spread(cams: &[Camera]) -> f64 {
    let m = mean_centre(cams);
    cams.iter()
        .map(|c| (c.pose.translation.vector - m).norm_squared())
        .sum::<f64>()
        .sqrt()
}

#[test]
fn refinement_recovers_moved_cameras_and_holds_the_gauge() {
    let truth = rig(5);
    let mut calib = truth.clone();
    calib[2] = moved(
        &truth[2],
        Vector3::new(0.3, 1.0, 0.2),
        0.1,
        Vector3::new(0.003, 0.0, -0.001),
    );
    calib[4] = moved(
        &truth[4],
        Vector3::new(1.0, 0.0, 0.0),
        0.05,
        Vector3::new(0.0, 0.002, 0.0),
    );
    let (p0, r0, s0) = worst(&calib, &truth);
    let (centre, size) = (mean_centre(&calib), spread(&calib));
    let mut rng = SplitMix::new(17);
    for round in 0..3 {
        // One batch of tracked markers: 2000 points, each seen by two cameras or more.
        let mut sightings = Vec::new();
        let mut point = 0;
        while point < 2000 {
            let s = sights(&truth, &random_point(&mut rng), &mut rng);
            if s.len() >= 2 {
                sightings.extend(s.into_iter().map(|(camera, pixel)| Sighting {
                    point,
                    camera,
                    pixel,
                }));
                point += 1;
            }
        }
        let report = refine(&mut calib, &sightings, &RefineOptions::default()).expect("refines");
        let (p, r, sc) = worst(&calib, &truth);
        eprintln!(
            "round {round}: rms {:.4} → {:.4} px; worst camera {:.3} mm {:.4}° (from {:.3} mm \
             {:.4}°), scale held at {:.2e} (given {:.2e}); gauge moved {:.2e} m, spread {:.2e}",
            report.rms_before,
            report.rms_after,
            p * 1000.0,
            r,
            p0 * 1000.0,
            r0,
            sc,
            s0,
            (mean_centre(&calib) - centre).norm(),
            spread(&calib) / size - 1.0
        );
        assert!(p < 0.0003 && r < 0.005);
        assert!((mean_centre(&calib) - centre).norm() < 1e-9);
        assert!((spread(&calib) / size - 1.0).abs() < 1e-9);
    }
}

/// Feeds the drift monitor the leave-one-out reprojection errors of tracked markers: five per
/// frame, imaged by the `actual` rig and triangulated with the calibration `calib`; keeps
/// their sightings. Returns the frame (from 0) at which camera `watch` is flagged, if within
/// `frames` (`None` for `watch` also: run them all).
fn track(
    drift: &mut Drift,
    calib: &[Camera],
    actual: &[Camera],
    watch: Option<usize>,
    frames: usize,
    rng: &mut SplitMix,
    sightings: &mut Vec<Sighting>,
) -> Option<usize> {
    for frame in 0..frames {
        for _ in 0..5 {
            let s = sights(actual, &random_point(rng), rng);
            if s.len() < 3 {
                continue;
            }
            let point = sightings.last().map_or(0, |l| l.point + 1);
            sightings.extend(s.iter().map(|&(camera, pixel)| Sighting {
                point,
                camera,
                pixel,
            }));
            for &(c, q) in &s {
                let Some(x) =
                    triangulate_rays(s.iter().filter(|o| o.0 != c).filter_map(|&(o, p)| {
                        calib[o].ray(p).map(|(origin, d)| (origin, d.into_inner()))
                    }))
                else {
                    continue;
                };
                if let Some(back) = calib[c].project(&x) {
                    drift.observe(c, (back - q).norm());
                }
            }
        }
        if watch.is_some_and(|c| drift.status(c) != Status::Ok) {
            return Some(frame);
        }
    }
    None
}

/// Every camera's reprojection RMS with a right calibration, the baseline.
fn baselines(truth: &[Camera], rng: &mut SplitMix) -> Vec<f64> {
    let mut sum = vec![(0.0, 0usize); truth.len()];
    for _ in 0..2000 {
        let s = sights(truth, &random_point(rng), rng);
        if s.len() < 3 {
            continue;
        }
        for &(c, q) in &s {
            let x =
                triangulate_rays(s.iter().filter(|o| o.0 != c).filter_map(|&(o, p)| {
                    truth[o].ray(p).map(|(origin, d)| (origin, d.into_inner()))
                }))
                .expect("rays cross");
            let e = (truth[c].project(&x).expect("in front") - q).norm();
            sum[c].0 += e * e;
            sum[c].1 += 1;
        }
    }
    sum.iter().map(|&(s, n)| (s / n as f64).sqrt()).collect()
}

#[test]
fn drift_flags_a_moved_camera_by_its_error_and_a_bumped_one_at_once() {
    let truth = rig(5);
    let mut rng = SplitMix::new(23);
    let base = baselines(&truth, &mut rng);
    eprintln!("baselines {base:.4?} px");

    // Unmoved: ten seconds at 120 Hz without a flag.
    let mut drift = Drift::new(&base, DriftOptions::default());
    track(
        &mut drift,
        &truth,
        &truth,
        None,
        1200,
        &mut rng,
        &mut Vec::new(),
    );
    for c in 0..truth.len() {
        assert_eq!(drift.status(c), Status::Ok, "camera {c}");
    }

    // Camera 2 turned by a small angle without a bump: it is flagged by its error, and stands
    // out by its ratio (the points it skews raise the others' errors too, less); the
    // refinement on the same markers says it is the one that turned, and by how much.
    for deg in [0.05, 0.02] {
        let mut drift = Drift::new(&base, DriftOptions::default());
        let mut actual = truth.clone();
        actual[2] = moved(
            &truth[2],
            Vector3::new(1.0, 0.5, 0.0),
            deg,
            Vector3::zeros(),
        );
        let mut seen = Vec::new();
        let at = track(
            &mut drift,
            &truth,
            &actual,
            Some(2),
            1200,
            &mut rng,
            &mut seen,
        )
        .expect("flagged");
        let flagged: Vec<usize> = (0..truth.len())
            .filter(|&c| drift.status(c) != Status::Ok)
            .collect();
        // Another second of markers, for the refinement.
        track(&mut drift, &truth, &actual, None, 120, &mut rng, &mut seen);
        let ratios: Vec<f64> = (0..truth.len()).map(|c| drift.ratio(c)).collect();
        let mut fixed = truth.clone();
        let report = refine(&mut fixed, &seen, &RefineOptions::default()).expect("refines");
        eprintln!(
            "turned {deg}°: flagged after {at} frames ({:.3} s at 120 Hz), cameras \
             {flagged:?} then; ratios {ratios:.2?}; refinement turned the cameras by {:.4?}°",
            at as f64 / 120.0,
            report.turned_deg
        );
        assert!(at < 120, "within a second");
        let top = |v: &[f64]| (0..v.len()).max_by(|&a, &b| v[a].total_cmp(&v[b]));
        assert_eq!(top(&ratios), Some(2));
        assert_eq!(top(&report.turned_deg), Some(2));
    }

    // A bump: flagged on the counter's change, before any error.
    let mut drift = Drift::new(&base, DriftOptions::default());
    assert_eq!(drift.bumps(1, 7), Status::Ok);
    assert_eq!(drift.bumps(1, 8), Status::Bumped);
    assert_eq!(drift.status(0), Status::Ok);
}
