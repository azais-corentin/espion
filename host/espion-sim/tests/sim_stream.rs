//! The datagram stream: the same seed gives the same bytes; every datagram decodes as the
//! camera stream's and says what the truth says; the events come in arrival order from the
//! boards' addresses.

use std::collections::HashMap;

use espion_proto::cam::{FRAME_BLOBS_MAX, FrameBlobs, Message, Reply};
use espion_sim::sim::{
    Config, board_addr,
    config::{BumpConfig, FaultsConfig, MarkersConfig, OccludersConfig, SceneConfig, WandConfig},
    run,
    truth::{Delivery, read_truth, write_truth},
};

fn scenario(seed: u64) -> Config {
    let mut cfg = Config {
        seed,
        duration_s: 3.0,
        scene: SceneConfig {
            markers: MarkersConfig {
                count: 12,
                ..MarkersConfig::default()
            },
            wand: Some(WandConfig::default()),
            occluders: OccludersConfig {
                count: 2,
                ..OccludersConfig::default()
            },
        },
        faults: FaultsConfig {
            ambient_static: 2,
            ambient_flicker: 2,
            dark_every: 10,
            loss: 0.02,
            late: 0.02,
            ..FaultsConfig::default()
        },
        ..Config::default()
    };
    cfg.rig.bumps.push(BumpConfig {
        at_s: 1.5,
        camera: 2,
        rotation_deg: 1.0,
        translation_mm: 5.0,
    });
    cfg
}

#[test]
fn the_same_seed_gives_the_same_datagrams() {
    let a = run(scenario(11)).unwrap();
    let b = run(scenario(11)).unwrap();
    assert_eq!(a.events, b.events);
    assert_eq!(a.truth, b.truth);
    let c = run(scenario(12)).unwrap();
    assert_ne!(a.events, c.events);
}

#[test]
fn every_datagram_decodes_and_agrees_with_the_truth() {
    let r = run(scenario(5)).unwrap();
    let truth = &r.truth;
    assert_eq!(truth.frames.len(), 360);
    let boards: HashMap<_, _> = (0..truth.rig.len()).map(|b| (board_addr(b), b)).collect();
    let mut last_arrival = 0;
    let mut frame_offset: HashMap<usize, i64> = HashMap::new();
    let mut last_seq: HashMap<usize, u32> = HashMap::new();
    let (mut blobs_seen, mut states_seen) = (0, 0);
    for e in &r.events {
        assert!(e.arrival_ns >= last_arrival, "events out of arrival order");
        last_arrival = e.arrival_ns;
        let b = boards[&e.source];
        match Message::decode(&e.bytes).unwrap() {
            Message::Blobs(f) => {
                blobs_seen += 1;
                let sync = f.sync.expect("every simulated frame is on the timeline");
                let t = &truth.frames[sync.k as usize];
                let tb = &t.boards[b];
                assert_eq!(sync.capture_ns, t.capture_ns);
                assert_eq!(sync.locked, tb.locked);
                assert_eq!(f.flags & FrameBlobs::DARK != 0, tb.dark);
                assert_eq!(f.blob_count(), usize::from(tb.blobs));
                assert!(f.blob_count() <= FRAME_BLOBS_MAX);
                assert!(
                    matches!(tb.delivery, Delivery::Arrived { arrival_ns, .. } if arrival_ns == e.arrival_ns)
                );
                // The board's frame counter runs with k.
                let off = i64::from(f.frame) - sync.k as i64;
                assert_eq!(*frame_offset.entry(b).or_insert(off), off);
                let mut ids: Vec<u32> = f.blobs().map(|bl| bl.id).collect();
                assert!(ids.iter().all(|&id| id != 0));
                ids.sort_unstable();
                ids.dedup();
                assert_eq!(ids.len(), f.blob_count());
                if tb.dark {
                    assert!(tb.seen.is_empty());
                }
                // Every marker blob of the truth is in the datagram.
                for s in tb.seen.iter().filter(|s| s.blob.is_some()) {
                    let bl = f.blobs().nth(usize::from(s.blob.unwrap())).unwrap();
                    // A centre in the window's first half pixel goes on the wire as 0.
                    let [x, y] = s.pixel.map(|v| v.max(0.0));
                    let d = (f64::from(bl.x_px()) - x).hypot(f64::from(bl.y_px()) - y);
                    assert!(s.merged || d < 0.3, "blob {d} px from its marker");
                }
            }
            Message::Response(resp) => {
                states_seen += 1;
                let Reply::State(s) = resp.reply else {
                    panic!("an error answer")
                };
                assert_eq!(s.mac, truth.rig[b].mac.0);
                let seq = last_seq.entry(b).or_insert(0);
                assert!(resp.seq != *seq);
                *seq = resp.seq;
                let imu = s.imu.expect("simulated boards have an accelerometer");
                let g = imu
                    .gravity_ug
                    .map(|v| f64::from(v).powi(2))
                    .iter()
                    .sum::<f64>()
                    .sqrt();
                assert!((g - 1e6).abs() < 5_000.0, "gravity {g} µg");
                let t_s = truth.host.true_ns(e.arrival_ns) * 1e-9;
                if b == 2 && t_s > 1.6 {
                    assert_eq!(imu.bumps, 1);
                } else if t_s < 1.4 {
                    assert_eq!(imu.bumps, 0);
                }
                assert!(s.ptp.is_some());
                assert_eq!((s.camera.width, s.camera.height), (640, 400));
            }
            m => panic!("unexpected {m:?}"),
        }
    }
    // 3 s of 5 boards at 120 Hz less the losses; a state every 250 ms from each.
    assert!(blobs_seen > 1700 && blobs_seen < 1800, "{blobs_seen}");
    assert!((55..=60).contains(&states_seen), "{states_seen}");
    // The bump moved camera 2 by 1°.
    let before = truth.rig_at(0.0).cameras[2].pose;
    let after = truth.rig_at(2.0).cameras[2].pose;
    let turned = before.rotation.angle_to(&after.rotation).to_degrees();
    assert!((turned - 1.0).abs() < 1e-9);
}

#[test]
fn the_truth_round_trips_through_its_sidecar_file() {
    let truth = run(scenario(3)).unwrap().truth;
    let mut file = Vec::new();
    write_truth(&mut file, &truth).unwrap();
    let back = read_truth(file.as_slice()).unwrap();
    assert_eq!(back, truth);
    assert_eq!(back.bumps.len(), 1);
    // A file cut short (a run that stopped) still reads, with the whole frames it holds.
    let partial = read_truth(&file[..file.len() / 2]).unwrap();
    assert!(!partial.frames.is_empty() && partial.frames.len() < truth.frames.len());
    assert_eq!(partial.frames[..], truth.frames[..partial.frames.len()]);
    assert!(partial.bumps.is_empty());
    assert!(read_truth(&b"ESTRUTH\0\x02\0\0\0"[..]).is_err());
    // Each frame's markers with the cameras that saw them.
    let f = &truth.frames[100];
    let s: Vec<_> = f.sightings().collect();
    assert_eq!(s.len(), f.markers.len());
    for m in &s {
        let by_hand = f
            .boards
            .iter()
            .filter(|b| b.seen.iter().any(|x| x.marker == m.id && x.blob.is_some()))
            .count();
        assert_eq!(usize::from(m.cameras), by_hand);
    }
    assert!(s.iter().any(|m| m.cameras >= 2));
}
