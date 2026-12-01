//! The faults come at the rates they are configured with: lost and late datagrams, dark
//! frames, static and flickering ambient spots; occluders hide markers; close spots merge.

use espion_proto::cam::{FrameBlobs, Message};
use espion_sim::sim::{
    Config, Kind, Simulation,
    config::{FaultsConfig, MarkersConfig, OccludersConfig, SceneConfig},
    truth::Delivery,
};

/// Within `sigmas` standard errors of a binomial share `p` over `n` draws.
fn near(observed: f64, p: f64, n: f64, sigmas: f64) -> bool {
    (observed - p).abs() <= sigmas * (p * (1.0 - p) / n).sqrt()
}

#[test]
fn datagrams_are_lost_and_late_as_configured() {
    let (loss, late) = (0.05, 0.03);
    let cfg = Config {
        duration_s: 10.0,
        faults: FaultsConfig {
            loss,
            late,
            late_ms: [5.0, 30.0],
            ..FaultsConfig::default()
        },
        ..Config::default()
    };
    let mut sim = Simulation::new(cfg).unwrap();
    let host = sim.host_clock();
    let (mut n, mut lost, mut arrived, mut held) = (0u32, 0u32, 0u32, 0u32);
    let (mut slowest_on_time, mut quickest_late) = (0u64, u64::MAX);
    while let Some(f) = sim.step() {
        for d in &f.datagrams {
            n += 1;
            match d.delivery {
                Delivery::Lost => lost += 1,
                Delivery::Arrived { arrival_ns, late } => {
                    arrived += 1;
                    let delay = arrival_ns - host.host_ns(d.send_ns);
                    if late {
                        held += 1;
                        quickest_late = quickest_late.min(delay);
                        assert!(delay <= 31_000_000, "{delay}");
                    } else {
                        slowest_on_time = slowest_on_time.max(delay);
                    }
                }
                Delivery::LinkDown => panic!("no failover configured"),
            }
        }
    }
    let (lost_share, late_share) = (
        f64::from(lost) / f64::from(n),
        f64::from(held) / f64::from(arrived),
    );
    eprintln!(
        "{n} datagrams: lost {:.2} % (asked {:.0} %), late {:.2} % of the rest (asked {:.0} %); on time within {} µs, late from {} µs",
        100.0 * lost_share,
        100.0 * loss,
        100.0 * late_share,
        100.0 * late,
        slowest_on_time / 1000,
        quickest_late / 1000
    );
    assert!(near(lost_share, loss, f64::from(n), 4.0));
    assert!(near(late_share, late, f64::from(arrived), 4.0));
    // Base latency up to 250 µs plus the exponential queueing (mean 20 µs).
    assert!(slowest_on_time < 1_000_000);
    assert!(quickest_late >= 5_000_000);
}

#[test]
fn dark_frames_and_ambient_spots_come_as_configured() {
    let (statics, flickers, on) = (3usize, 4usize, 0.3);
    let cfg = Config {
        duration_s: 10.0,
        faults: FaultsConfig {
            ambient_static: statics,
            ambient_flicker: flickers,
            flicker_on: on,
            dark_every: 8,
            ..FaultsConfig::default()
        },
        ..Config::default()
    };
    let mut sim = Simulation::new(cfg).unwrap();
    let (mut frames, mut flicker_lit, mut dark_blobs, mut dark_ambient) =
        (0u32, 0usize, 0usize, 0usize);
    while let Some(f) = sim.step() {
        let dark = f.truth.k % 8 == 7;
        for (tb, d) in f.truth.boards.iter().zip(&f.datagrams) {
            assert_eq!(d.kind, Kind::Blobs);
            assert_eq!(tb.dark, dark);
            let Message::Blobs(m) = Message::decode(&d.bytes).unwrap() else {
                panic!("not blobs")
            };
            assert_eq!(m.flags & FrameBlobs::DARK != 0, dark);
            let ambient = usize::from(tb.ambient);
            assert!(ambient >= statics);
            flicker_lit += ambient - statics;
            frames += 1;
            if dark {
                assert!(tb.seen.is_empty());
                assert!(m.blob_count() <= ambient);
                dark_blobs += m.blob_count();
                dark_ambient += ambient;
            }
        }
    }
    let draws = f64::from(frames) * flickers as f64;
    let share = flicker_lit as f64 / draws;
    let found = dark_blobs as f64 / dark_ambient as f64;
    eprintln!(
        "flickering spots lit {:.2} % (asked {:.0} %); dark frames' blobs {:.1} % of their ambient spots",
        100.0 * share,
        100.0 * on,
        100.0 * found
    );
    assert!(near(share, on, draws, 4.0));
    // Ambient spots are bright enough to be found, apart from the odd pair that merges.
    assert!(found > 0.95, "{found}");
}

#[test]
fn occluders_hide_markers_and_close_spots_merge() {
    let scene = |occluders: usize| SceneConfig {
        markers: MarkersConfig {
            count: 30,
            ..MarkersConfig::default()
        },
        occluders: OccludersConfig {
            count: occluders,
            ..OccludersConfig::default()
        },
        ..SceneConfig::default()
    };
    let count = |scene: SceneConfig, merge: bool| {
        let cfg = Config {
            duration_s: 5.0,
            scene,
            faults: FaultsConfig {
                merge,
                ..FaultsConfig::default()
            },
            ..Config::default()
        };
        let mut sim = Simulation::new(cfg).unwrap();
        let (mut seen, mut merged) = (0usize, 0usize);
        while let Some(f) = sim.step() {
            for tb in &f.truth.boards {
                seen += tb.seen.len();
                merged += tb.seen.iter().filter(|s| s.merged).count();
            }
        }
        (seen, merged)
    };
    let (clear, merged) = count(scene(0), true);
    let (hidden, _) = count(scene(3), true);
    let (_, unmerged) = count(scene(0), false);
    eprintln!(
        "sightings: {clear} in a clear room, {hidden} with 3 people ({:.1} % hidden); merged {:.2} % of the sightings",
        100.0 * (1.0 - hidden as f64 / clear as f64),
        100.0 * merged as f64 / clear as f64
    );
    assert!(hidden < clear * 95 / 100);
    assert!(merged > 0);
    assert_eq!(unmerged, 0);
}
