//! The truth's `Seen::blob` is the index of the marker's blob in that board's `FrameBlobs` as
//! decoded (`FrameBlobs::blobs()` order), on both blob paths, with every fault that adds,
//! merges or drops blobs. The analytic path's lone blobs are within 0.5 px of the true
//! projection; the rendered path's are the detector's, so only their index is checked there.

use espion_proto::cam::{FRAME_BLOBS_MAX, Message};
use espion_sim::sim::{
    BlobPath, Config, Simulation,
    config::{FaultsConfig, MarkersConfig, OccludersConfig, SceneConfig, WandConfig},
};

fn check(blobs_path: BlobPath, markers: usize) -> (usize, usize, f64) {
    let cfg = Config {
        duration_s: 3.0,
        blobs: blobs_path,
        scene: SceneConfig {
            markers: MarkersConfig {
                count: markers,
                ..MarkersConfig::default()
            },
            wand: Some(WandConfig::default()),
            occluders: OccludersConfig {
                count: 2,
                ..OccludersConfig::default()
            },
        },
        faults: FaultsConfig {
            ambient_static: 3,
            ambient_flicker: 3,
            dark_every: 10,
            loss: 0.05,
            late: 0.05,
            ..FaultsConfig::default()
        },
        ..Config::default()
    };
    let mut sim = Simulation::new(cfg).unwrap();
    let (mut checked, mut capped, mut worst) = (0, 0, 0.0f64);
    while let Some(f) = sim.step() {
        // The first datagrams of a frame are its boards' `FrameBlobs`, in board order.
        for (b, tb) in f.truth.boards.iter().enumerate() {
            let d = &f.datagrams[b];
            assert_eq!(d.board, b);
            let Message::Blobs(m) = Message::decode(&d.bytes).unwrap() else {
                panic!("board {b}'s first datagram is not its blobs")
            };
            let blobs: Vec<_> = m.blobs().collect();
            capped += usize::from(blobs.len() == FRAME_BLOBS_MAX);
            for s in &tb.seen {
                let Some(i) = s.blob else { continue };
                let bl = blobs[usize::from(i)];
                // A centre in the window's first half pixel (−0.5..0) goes on the wire as 0.
                let [x, y] = s.pixel.map(|v| v.max(0.0));
                let e = (f64::from(bl.x_px()) - x).hypot(f64::from(bl.y_px()) - y);
                if s.merged {
                    continue;
                }
                if blobs_path == BlobPath::Analytic {
                    assert!(
                        e < 0.5,
                        "k {} board {b} {:?}: blob {i} is {e} px away",
                        f.truth.k,
                        s.marker
                    );
                } else {
                    // The detector's own errors (a clipped window at the edge, a touching
                    // neighbour's light) can be larger; the index is still the nearest blob's.
                    let nearest = blobs
                        .iter()
                        .map(|o| (f64::from(o.x_px()) - x).hypot(f64::from(o.y_px()) - y))
                        .fold(f64::INFINITY, f64::min);
                    assert_eq!(e, nearest, "k {} board {b} {:?}", f.truth.k, s.marker);
                }
                worst = worst.max(e);
                checked += 1;
            }
        }
    }
    (checked, capped, worst)
}

#[test]
fn seen_blobs_index_the_decoded_blobs() {
    for (path, markers) in [
        (BlobPath::Analytic, 20),
        (BlobPath::Analytic, 80),
        (BlobPath::Rendered, 20),
    ] {
        let (checked, capped, worst) = check(path, markers);
        eprintln!(
            "{path:?}, {markers} markers: {checked} lone sightings, worst {worst:.3} px; {capped} frames at the 63-blob limit"
        );
        assert!(checked > 5_000, "{checked}");
        if markers == 80 {
            assert!(capped > 0, "the 63-blob limit was never reached");
        }
    }
}
