//! How fast the simulation runs (ignored by default; `cargo test -p espion-sim --release
//! --test sim_perf -- --ignored --nocapture`).

use std::time::Instant;

use espion_sim::sim::{
    BlobPath, Config,
    config::{FaultsConfig, MarkersConfig, OccludersConfig, SceneConfig, WandConfig},
    run,
};

fn busy(duration_s: f64, blobs: BlobPath) -> Config {
    Config {
        duration_s,
        blobs,
        scene: SceneConfig {
            markers: MarkersConfig {
                count: 20,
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
            loss: 0.01,
            late: 0.01,
            ..FaultsConfig::default()
        },
        ..Config::default()
    }
}

#[test]
#[ignore = "a measurement"]
fn time_a_minute_of_five_boards() {
    for (blobs, seconds) in [(BlobPath::Analytic, 60.0), (BlobPath::Rendered, 10.0)] {
        let cfg = busy(seconds, blobs);
        let frames = cfg.frames() * cfg.rig.cameras.len() as u64;
        let start = Instant::now();
        let r = run(cfg).unwrap();
        let took = start.elapsed();
        eprintln!(
            "{blobs:?}: {seconds} s of 5 boards ({frames} board frames, {} events) in {:.3} s, {:.1} µs per board frame",
            r.events.len(),
            took.as_secs_f64(),
            took.as_secs_f64() * 1e6 / frames as f64
        );
    }
}
