//! The wand calibration against espion-sim: the simulated boards' datagrams (their
//! `FrameBlobs` and `State`s, as the host receives them) decoded into a [`Session`], solved
//! from no prior with the nominal lens or its focal length 20 % off, and compared with the
//! simulation's true rig in its world frame (the floor wand's).

mod common;

use std::{collections::HashMap, net::SocketAddr};

use common::{CameraError, rig_errors};
use espion_calib::{
    Camera, Distortion, Intrinsics, Mac, Wand,
    session::{CameraSetup, Session, SolveOptions, Spot},
};
use espion_proto::cam::{FrameBlobs, Message, Reply, SUBPIXEL};
use espion_sim::sim::{self, Simulation, config::WandConfig, truth::Truth};
use nalgebra::{Isometry3, Point2, Vector3};

/// The plan's tolerances. Distortion: where the wand went (the coverage cells it visited);
/// the rest of the window is extrapolated and reported.
const FOCAL: f64 = 1e-3;
const PRINCIPAL_PX: f64 = 0.5;
const DISTORTION_PX: f64 = 0.1;
const POSITION_M: f64 = 0.002;
const ORIENTATION_DEG: f64 = 0.05;
const SCALE: f64 = 1e-3;

/// The measured lens at 640 × 400 binned, its focal length times `factor`.
fn nominal(factor: f64) -> Intrinsics {
    let full = Intrinsics {
        distortion: Distortion {
            k1: 0.093,
            k2: -0.18,
            ..Distortion::default()
        },
        ..Intrinsics::pinhole(1280, 800, 979.0 * factor)
    };
    full.binned()
}

/// The wand session's scenario: `wave_s` of waving, 2 s placing, 4 s still on the floor; no
/// free markers.
fn scenario(seed: u64, wave_s: f64) -> sim::Config {
    let mut cfg = sim::Config {
        seed,
        duration_s: wave_s + 6.0,
        ..sim::Config::default()
    };
    cfg.scene.markers.count = 0;
    cfg.scene.wand = Some(WandConfig {
        wave_s,
        ..WandConfig::default()
    });
    cfg
}

/// Runs the simulation and feeds its datagrams into a session started from `start`; the
/// session and the truth. Unlocked frames are left out; dark frames teach the session the
/// ambient spots.
fn session(cfg: sim::Config, start: Intrinsics) -> (Session, Truth) {
    let mut events = Simulation::new(cfg)
        .expect("a valid scenario")
        .into_events();
    let mut s = Session::new(Vec::new(), Wand::ESPION, 16, 10);
    let mut cams: HashMap<SocketAddr, usize> = HashMap::new();
    let mut spots = Vec::new();
    let sub = f64::from(SUBPIXEL);
    for e in events.by_ref() {
        match Message::decode(&e.bytes) {
            Ok(Message::Response(r)) => {
                let Reply::State(st) = r.reply else { continue };
                let gravity = st.imu.map(|i| Vector3::from(i.gravity_ug.map(f64::from)));
                match cams.get(&e.source) {
                    Some(&c) => s.set_gravity(c, gravity),
                    None => {
                        let c = s.add_camera(CameraSetup {
                            mac: Mac(st.mac),
                            nominal: start,
                            gravity,
                        });
                        cams.insert(e.source, c);
                    }
                }
            }
            Ok(Message::Blobs(f)) => {
                let (Some(&c), Some(sync)) = (cams.get(&e.source), f.sync) else {
                    continue;
                };
                if !sync.locked {
                    continue;
                }
                spots.clear();
                spots.extend(f.blobs().map(|b| Spot {
                    centre: Point2::new(f64::from(b.x) / sub, f64::from(b.y) / sub),
                    width: f64::from(b.width) / sub,
                    id: b.id,
                }));
                if f.flags & FrameBlobs::DARK != 0 {
                    s.add_dark(c, &spots);
                } else {
                    let _ = s.add(c, sync.k, &spots);
                }
            }
            _ => {}
        }
    }
    (s, events.into_truth())
}

/// What a run measured: per camera the errors, the world-frame position and orientation
/// errors (no alignment), and the scale error.
struct Measured {
    cameras: Vec<CameraError>,
    world_position_m: f64,
    world_orientation_deg: f64,
    scale: f64,
}

fn run(cfg: sim::Config, factor: f64, label: &str) -> Measured {
    let (mut s, truth) = session(cfg, nominal(factor));
    let t0 = std::time::Instant::now();
    let sol = s.solve(&SolveOptions::default()).expect("solves");
    let r = &sol.report;
    eprintln!(
        "{label}: solve {:.2} s: {} frames, {} selected, sweep {:.2?} kept ×{}, {} outliers, \
         σ {:.4} px, rms {:.4} px {:.4?}, warnings {:?}",
        t0.elapsed().as_secs_f64(),
        r.frames,
        r.selected,
        r.sweep,
        r.focal_scale,
        r.outliers,
        r.sigma_px,
        r.ba.rms_px,
        r.ba.camera_rms_px,
        r.warnings
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let world = sol.world.as_ref().expect("the floor wand found");
    // The true rig in the wand's world frame: the floor pose lowered by the sphere's radius.
    let floor: Isometry3<f64> = truth.wand_floor.expect("a wand").into();
    let lowered = Isometry3::from_parts(
        (floor.translation.vector - Vector3::z() * Wand::ESPION.diameter / 2.0).into(),
        floor.rotation,
    );
    let want: Vec<Camera> = truth
        .rig_at(0.0)
        .cameras
        .iter()
        .map(|c| Camera {
            pose: lowered.inverse() * c.pose,
            ..*c
        })
        .collect();
    let index: Vec<usize> = want
        .iter()
        .map(|t| {
            s.cameras()
                .iter()
                .position(|c| c.mac == t.mac)
                .expect("every board in the session")
        })
        .collect();
    let got: Vec<Camera> = want
        .iter()
        .map(|t| *sol.rig.camera(t.mac).expect("every camera solved"))
        .collect();
    let (cols, rows) = s.coverage().grid();
    let (cameras, scale) = rig_errors(&got, &want, |i| (s.coverage().cells(index[i]), cols, rows));
    let mut m = Measured {
        cameras,
        world_position_m: 0.0,
        world_orientation_deg: 0.0,
        scale,
    };
    for (i, ((e, g), t)) in m.cameras.iter().zip(&got).zip(&want).enumerate() {
        let st = s.stats(index[i]);
        let p = (g.pose.translation.vector - t.pose.translation.vector).norm();
        let o = g.pose.rotation.angle_to(&t.pose.rotation).to_degrees();
        m.world_position_m = m.world_position_m.max(p);
        m.world_orientation_deg = m.world_orientation_deg.max(o);
        eprintln!(
            "{label}: camera {i}: wand in {} of {} frames ({} by IDs, {} ambiguous, {} at the \
             edge), coverage {:.0} %; f {:.4} %/{:.4} %, principal {:.3} px, distortion \
             {:.3} px where the wand went ({:.3} px over the window), position {:.3} mm \
             ({:.3} mm in the world frame), orientation {:.4}° ({:.4}°)",
            st.found,
            st.frames,
            st.by_ids,
            st.ambiguous,
            st.edge,
            100.0 * s.coverage().fraction(index[i]),
            e.fx * 100.0,
            e.fy * 100.0,
            e.pp,
            e.distortion_visited,
            e.distortion,
            e.position * 1000.0,
            p * 1000.0,
            e.orientation,
            o
        );
    }
    eprintln!(
        "{label}: worst in the world frame {:.3} mm, {:.4}°; scale {:.4} %; gravity against \
         the floor {:.3}°",
        m.world_position_m * 1000.0,
        m.world_orientation_deg,
        m.scale * 100.0,
        world.disagreement_deg.unwrap_or(f64::NAN),
    );
    for e in &m.cameras {
        assert!(e.fx < FOCAL && e.fy < FOCAL, "{e:?}");
        assert!(e.pp < PRINCIPAL_PX, "{e:?}");
        assert!(e.distortion_visited < DISTORTION_PX, "{e:?}");
        assert!(e.position < POSITION_M, "{e:?}");
        assert!(e.orientation < ORIENTATION_DEG, "{e:?}");
    }
    assert!(m.world_position_m < POSITION_M);
    assert!(m.world_orientation_deg < ORIENTATION_DEG);
    assert!(m.scale < SCALE);
    m
}

/// 100 s of waving: the images covered to 84–98 %, and every tolerance met over the whole
/// window too.
#[test]
fn the_wand_session_calibrates_the_simulated_rig_from_a_focal_length_20_percent_long() {
    let m = run(scenario(3, 100.0), 1.2, "100 s, f ×1.2");
    assert!(m.cameras.iter().all(|e| e.distortion < DISTORTION_PX));
}

/// Ambient spots (static and flickering), dark frames, lost and late datagrams.
#[test]
fn faults_and_a_focal_length_20_percent_short_still_calibrate_it() {
    let mut cfg = scenario(4, 100.0);
    cfg.faults.ambient_static = 2;
    cfg.faults.ambient_flicker = 2;
    cfg.faults.dark_every = 30;
    cfg.faults.loss = 0.02;
    cfg.faults.late = 0.02;
    let m = run(cfg, 1.0 / 1.2, "100 s, f ÷1.2, faults");
    assert!(m.cameras.iter().all(|e| e.distortion < DISTORTION_PX));
}

/// The plan's 46 s session (40 s waving): every tolerance where the wand went; the window's
/// corners it did not reach are extrapolated (reported, not held to 0.1 px).
#[test]
fn a_short_session_meets_the_tolerances_where_the_wand_went() {
    run(scenario(5, 40.0), 1.0, "40 s, nominal f");
}
