//! Calibration end to end against the simulation: a wand session through the pipeline into
//! [`Calibrator`] from an uncalibrated start, then a run of free markers (same seed, same rig)
//! tracked with the solved rig and with the true one, scored against the truth. And the online
//! upkeep: a camera knocked during tracking is flagged.

use std::collections::HashMap;

use espion_calib::{Camera, Rig, Wand, drift::Status, geom::fit_rigid};
use espion_server::{
    calibrate::{CalibrateOptions, Calibrator, Upkeep, UpkeepOptions},
    pipeline::{Config, Pipeline, TrackedFrame},
    score::{Score, Scorer, truth_markers},
};
use espion_sim::sim::{
    self, Simulation,
    config::{BumpConfig, WandConfig},
    truth::{Truth, TruthFrame},
};
use nalgebra::{Isometry3, Point3, Vector3};

const SEED: u64 = 21;

/// Runs `cfg`'s datagrams through `pipeline`, each closed frame to `on_frame`; the truth.
fn drive(
    cfg: sim::Config,
    pipeline: &mut Pipeline,
    mut on_frame: impl FnMut(&mut Pipeline, &TrackedFrame),
) -> Truth {
    let mut events = Simulation::new(cfg)
        .expect("a valid scenario")
        .into_events();
    let mut out = Vec::new();
    for e in events.by_ref() {
        pipeline.receive(e.arrival_ns, e.source, &e.bytes, &mut out);
        for f in out.drain(..) {
            on_frame(pipeline, &f);
        }
    }
    while let Some(d) = pipeline.deadline() {
        pipeline.poll(d, &mut out);
        for f in out.drain(..) {
            on_frame(pipeline, &f);
        }
    }
    events.into_truth()
}

/// The free markers' run: 20 s, the default 10 markers, no wand.
fn markers_run() -> sim::Config {
    sim::Config {
        seed: SEED,
        duration_s: 20.0,
        ..sim::Config::default()
    }
}

/// Tracks the markers' run with `rig`; the score (from the second second on).
fn track(rig: Rig) -> Score {
    let mut pipeline = Pipeline::new(Config::default(), rig);
    let mut frames: Vec<(u64, Vec<espion_server::track3d::Marker>)> = Vec::new();
    let truth = drive(markers_run(), &mut pipeline, |_, f| {
        frames.push((f.set.k, f.markers.clone()))
    });
    let truth: HashMap<u64, TruthFrame> = truth.frames.into_iter().map(|f| (f.k, f)).collect();
    let mut scorer = Scorer::default();
    for (k, markers) in frames.iter().filter(|(k, _)| *k >= 120) {
        scorer.frame(&truth_markers(&truth[k]), markers);
    }
    scorer.score().clone()
}

/// `rig` moved by `t` (each camera's pose `t * pose`).
fn moved(rig: &Rig, t: &Isometry3<f64>) -> Rig {
    Rig {
        cameras: rig
            .cameras
            .iter()
            .map(|c| Camera {
                pose: t * c.pose,
                ..*c
            })
            .collect(),
    }
}

#[test]
fn a_wand_session_through_the_pipeline_calibrates_the_rig_for_tracking() {
    // The wand session from an uncalibrated pipeline.
    let mut wand = sim::Config {
        seed: SEED,
        duration_s: 66.0,
        ..sim::Config::default()
    };
    wand.scene.markers.count = 0;
    wand.scene.wand = Some(WandConfig {
        wave_s: 60.0,
        ..WandConfig::default()
    });
    let mut cal = Calibrator::new(CalibrateOptions::default());
    let mut pipeline = Pipeline::new(Config::default(), Rig::default());
    let mut ready_at = None;
    let wand_truth = drive(wand, &mut pipeline, |p, f| {
        cal.frame(p, f);
        if ready_at.is_none() && cal.progress().ready() {
            ready_at = Some(f.set.k);
        }
    });
    let progress = cal.progress();
    for c in &progress.cameras {
        eprintln!(
            "{}: wand in {} of {} frames, coverage {:.0} %, still {:.1} s",
            c.mac,
            c.stats.found,
            c.stats.frames,
            100.0 * c.coverage,
            c.still_s
        );
    }
    eprintln!("ready at frame {ready_at:?} (the wand lies still from frame 7440)");
    assert!(progress.ready(), "{progress:?}");
    let t0 = std::time::Instant::now();
    let solution = cal.solve().expect("solves");
    let r = &solution.report;
    eprintln!(
        "solved in {:.2} s: {} frames, rms {:.4} px, warnings {:?}",
        t0.elapsed().as_secs_f64(),
        r.frames,
        r.ba.rms_px,
        r.warnings
    );
    assert!(r.warnings.is_empty());

    // The truth's world is the room; the solution's is the floor wand's (lowered by the
    // sphere's radius).
    let floor: Isometry3<f64> = wand_truth.wand_floor.expect("a wand").into();
    let room_from_wand = Isometry3::from_parts(
        (floor.translation.vector - Vector3::z() * Wand::ESPION.diameter / 2.0).into(),
        floor.rotation,
    );
    let true_rig = wand_truth.rig_at(0.0);
    let solved = moved(&solution.rig, &room_from_wand);
    let centres = |r: &Rig, macs: &[espion_calib::Mac]| -> Vec<Point3<f64>> {
        macs.iter()
            .map(|m| r.camera(*m).expect("a camera").centre())
            .collect()
    };
    let macs: Vec<_> = true_rig.cameras.iter().map(|c| c.mac).collect();
    let align = fit_rigid(&centres(&solved, &macs), &centres(&true_rig, &macs)).expect("five");
    let aligned = moved(&solved, &align);
    let world_err = |r: &Rig| {
        true_rig
            .cameras
            .iter()
            .map(|t| (r.camera(t.mac).expect("a camera").centre() - t.centre()).norm())
            .fold(0.0, f64::max)
    };
    eprintln!(
        "worst camera position: {:.3} mm in the world frame, {:.3} mm after the best rigid \
         alignment ({:.3} mm, {:.4}° of world-frame error)",
        world_err(&solved) * 1000.0,
        world_err(&aligned) * 1000.0,
        align.translation.vector.norm() * 1000.0,
        align.rotation.angle().to_degrees()
    );

    // Tracking the markers' run.
    let truth_score = track(true_rig.clone());
    let solved_score = track(solved);
    let aligned_score = track(aligned);
    for (name, s) in [
        ("true rig", &truth_score),
        ("solved rig, world frame", &solved_score),
        ("solved rig, aligned", &aligned_score),
    ] {
        eprintln!("{name}: {}", s.summary());
    }
    let ratio = solved_score.rms() / truth_score.rms();
    let aligned_ratio = aligned_score.rms() / truth_score.rms();
    eprintln!(
        "RMS against the true rig's: ×{ratio:.3} in the world frame, ×{aligned_ratio:.3} \
         aligned"
    );
    assert!(aligned_ratio <= 1.1, "{aligned_ratio}");
    // Besides the calibration, the noise of the wand's 4 s at rest: 0.002 to 0.008° of tilt, ×1.03 to
    // ×1.26 over different parts of it.
    assert!(ratio <= 1.3, "{ratio}");
    for s in [&solved_score, &aligned_score] {
        assert!(
            s.miss_rate() <= truth_score.miss_rate() + 0.002,
            "{}",
            s.summary()
        );
        assert!(s.ghosts <= truth_score.ghosts + 2, "{}", s.summary());
        assert!(
            s.id_switches <= truth_score.id_switches + 1,
            "{}",
            s.summary()
        );
    }
}

#[test]
fn a_camera_knocked_while_tracking_is_flagged_and_refined_back() {
    // Camera 2 turns by 0.2° and moves 2 mm at 6 s, its bump counter moving.
    let mut cfg = markers_run();
    cfg.rig.bumps = vec![BumpConfig {
        at_s: 6.0,
        camera: 2,
        rotation_deg: 0.2,
        translation_mm: 2.0,
    }];
    let rig0 = Simulation::new(cfg.clone())
        .expect("a valid scenario")
        .truth(Vec::new())
        .rig_at(0.0);
    let mut pipeline = Pipeline::new(Config::default(), rig0.clone());
    let mut upkeep = Upkeep::new(rig0.clone(), UpkeepOptions::default());
    let mut flagged_at = None;
    let mut first_flag = None;
    let truth = drive(cfg, &mut pipeline, |p, f| {
        upkeep.frame(p, f);
        let status = upkeep.status();
        if flagged_at.is_none() && status[2].status != Status::Ok {
            flagged_at = Some(f.set.k);
        }
        if first_flag.is_none() && status.iter().any(|s| s.status != Status::Ok) {
            first_flag = Some(f.set.k);
        }
    });
    let status = upkeep.status();
    eprintln!("flagged at frame {flagged_at:?} (the knock at frame 720): {status:?}");
    // Nothing flagged before the knock; camera 2 flagged as bumped. The points the knocked
    // camera skews may raise the others' errors past their limits too: the bump says which.
    assert!(first_flag.is_some_and(|k| k >= 720), "{first_flag:?}");
    assert_eq!(status[2].status, Status::Bumped);
    let knocked = flagged_at.expect("flagged");
    assert!((720..760).contains(&knocked), "{knocked}");

    // The refinement on the last points (all after the knock) puts camera 2 back.
    let (refined, report) = upkeep.refine().expect("refines");
    let after = truth.rig_at(20.0);
    let err = |r: &Rig, c: usize| {
        let (g, t) = (&r.cameras[c], &after.cameras[c]);
        (
            (g.centre() - t.centre()).norm() * 1000.0,
            g.pose.rotation.angle_to(&t.pose.rotation).to_degrees(),
        )
    };
    eprintln!(
        "refinement: rms {:.3} → {:.3} px, {} points; camera 2 from {:.2?} (mm, °) to {:.2?}; \
         moved {:.2?} mm, turned {:.3?}°",
        report.rms_before,
        report.rms_after,
        report.points,
        err(&rig0, 2),
        err(&refined, 2),
        report
            .moved_m
            .iter()
            .map(|m| m * 1000.0)
            .collect::<Vec<_>>(),
        report.turned_deg
    );
    let (p0, r0) = err(&rig0, 2);
    let (p1, r1) = err(&refined, 2);
    assert!(r1 < r0 / 4.0 && p1 < p0, "{r0} → {r1}, {p0} → {p1}");
    assert!(report.rms_after < report.rms_before);
}

#[test]
fn the_wand_lying_on_the_floor_is_refused_as_refinement_data() {
    // The viewer's case: after a knock, the only tracked markers are the wand's four, still
    // on the floor. Refining on them swung the cameras by 53 mm; it must be refused.
    let mut cfg = sim::Config {
        seed: SEED,
        duration_s: 8.0,
        ..sim::Config::default()
    };
    cfg.scene.markers.count = 0;
    cfg.scene.wand = Some(WandConfig {
        wave_s: 0.0,
        place_s: 0.0,
        ..WandConfig::default()
    });
    cfg.rig.bumps = vec![BumpConfig {
        at_s: 2.0,
        camera: 3,
        rotation_deg: 1.0,
        translation_mm: 5.0,
    }];
    let rig0 = Simulation::new(cfg.clone())
        .expect("a valid scenario")
        .truth(Vec::new())
        .rig_at(0.0);
    let mut pipeline = Pipeline::new(Config::default(), rig0.clone());
    let mut upkeep = Upkeep::new(rig0.clone(), UpkeepOptions::default());
    drive(cfg, &mut pipeline, |p, f| upkeep.frame(p, f));
    assert_eq!(upkeep.status()[3].status, Status::Bumped);
    let e = upkeep.refine().expect_err("refused");
    eprintln!("refused: {e}");
    // The upkeep's count of places told so before the refinement was asked for.
    let (places, needed) = upkeep.positions();
    assert!(places < 10 && needed == 30, "{places} of {needed}");
    assert!(
        matches!(e, espion_calib::refine::RefineError::TooFewPositions { found, .. } if found < 10),
        "{e}"
    );
    assert_eq!(upkeep.rig(), &rig0);
}

#[test]
fn the_wand_waved_again_after_the_calibration_gives_the_upkeep_its_places() {
    // The viewer's simulation after a calibration: the wand lies on the floor, the only
    // markers; at 1 s it is picked up and waved again (the viewer's "restart wand").
    let mut cfg = sim::Config {
        seed: SEED,
        duration_s: 7.0,
        ..sim::Config::default()
    };
    cfg.scene.markers.count = 0;
    // Its session (40 s of waving, 2 s laying it down) ended before the run.
    cfg.scene.wand = Some(WandConfig {
        start_s: -50.0,
        ..WandConfig::default()
    });
    let restart_k = 120;
    let rig = Simulation::new(cfg.clone())
        .expect("a valid scenario")
        .truth(Vec::new())
        .rig_at(0.0);
    let mut events = Simulation::new(cfg)
        .expect("a valid scenario")
        .into_events();
    let mut pipeline = Pipeline::new(Config::default(), rig.clone());
    let mut upkeep = Upkeep::new(rig, UpkeepOptions::default());
    let mut restarted = false;
    let mut out = Vec::new();
    let mut on_floor = None;
    while let Some(e) = events.next() {
        if !restarted && events.sim().next_k() >= restart_k {
            on_floor = Some(upkeep.positions().0);
            assert!(events.sim_mut().restart_wand(1.0));
            restarted = true;
        }
        pipeline.receive(e.arrival_ns, e.source, &e.bytes, &mut out);
        for f in out.drain(..) {
            upkeep.frame(&pipeline, &f);
        }
    }
    let (places, needed) = upkeep.positions();
    eprintln!("places: {on_floor:?} on the floor, {places} of {needed} after 6 s of waving");
    assert!(on_floor.is_some_and(|n| n < 10), "{on_floor:?}");
    assert!(places >= needed, "{places} of {needed}");
}

#[test]
fn the_floor_found_stays_found_when_the_wand_is_waved_again() {
    // The wand waved for 40 s, laid down and left still; at 46 s picked up and waved again.
    let mut cfg = sim::Config {
        seed: SEED,
        duration_s: 52.0,
        ..sim::Config::default()
    };
    cfg.scene.markers.count = 0;
    cfg.scene.wand = Some(WandConfig::default());
    let restart_k = 46 * 120;
    let mut events = Simulation::new(cfg)
        .expect("a valid scenario")
        .into_events();
    let mut pipeline = Pipeline::new(Config::default(), Rig::default());
    let mut cal = Calibrator::new(CalibrateOptions::default());
    let (mut restarted, mut floor_at) = (false, None);
    let mut out = Vec::new();
    let mut feed = |pipeline: &Pipeline, out: &mut Vec<TrackedFrame>| {
        for f in out.drain(..) {
            cal.frame(pipeline, &f);
            if floor_at.is_none() && cal.progress().floor {
                floor_at = Some(f.set.k);
            }
        }
    };
    while let Some(e) = events.next() {
        if !restarted && events.sim().next_k() >= restart_k {
            assert!(events.sim_mut().restart_wand(46.0));
            restarted = true;
        }
        pipeline.receive(e.arrival_ns, e.source, &e.bytes, &mut out);
        feed(&pipeline, &mut out);
    }
    while let Some(d) = pipeline.deadline() {
        pipeline.poll(d, &mut out);
        feed(&pipeline, &mut out);
    }
    let progress = cal.progress();
    eprintln!("floor found at frame {floor_at:?}, the wand picked up at {restart_k}");
    assert!(floor_at.is_some_and(|k| k < restart_k), "{floor_at:?}");
    // Waved again: still in no camera now, the floor kept.
    assert!(
        progress
            .cameras
            .iter()
            .all(|c| c.still_s < progress.need_still_s),
        "{progress:?}"
    );
    assert!(progress.floor);
    assert_eq!((progress.need_still_s, progress.need_coverage), (1.5, 0.6));
    // The solve finds the spell on the floor among the session's frames.
    let solution = cal.solve().expect("solves");
    assert!(solution.world.is_ok(), "{:?}", solution.report.warnings);
    assert!(
        solution.report.warnings.is_empty(),
        "{:?}",
        solution.report.warnings
    );
}
