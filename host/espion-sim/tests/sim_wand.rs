//! The wand's session: waved, every camera sees it over most of its image; then on the floor,
//! still, long enough for the world frame.

use espion_calib::Wand;
use espion_sim::sim::{
    Config, Simulation,
    config::{MarkersConfig, SceneConfig, WandConfig},
    scene::{MarkerId, WandPhase},
};

/// Cells across and down each camera's image for the coverage.
const GRID: (usize, usize) = (16, 10);

/// Each camera's coverage (share of the grid's cells a kept wand marker visited) and share of
/// the waving frames with the whole wand kept, over the default session of `seed`; checks
/// the floor's stillness on the way.
fn coverage(seed: u64) -> Vec<(f64, f64)> {
    let wand = WandConfig::default();
    let cfg = Config {
        seed,
        duration_s: wand.start_s + wand.wave_s + wand.place_s + wand.floor_s,
        scene: SceneConfig {
            markers: MarkersConfig {
                count: 0,
                ..MarkersConfig::default()
            },
            wand: Some(wand),
            ..SceneConfig::default()
        },
        ..Config::default()
    };
    let mut sim = Simulation::new(cfg).unwrap();
    let (w, h) = (
        f64::from(sim.camera().width),
        f64::from(sim.camera().height),
    );
    let n = sim.rig().cameras.len();
    let mut cells = vec![vec![false; GRID.0 * GRID.1]; n];
    // Frames where a camera has all four wand markers as four blobs, none within 2 px of the
    // window's edge (what the calibration keeps); only those count for the coverage.
    let mut whole = vec![0u32; n];
    let mut waving = 0u32;
    let mut floor_frames = 0u32;
    let mut floor_first: Option<Vec<[f64; 3]>> = None;
    while let Some(f) = sim.step() {
        let t = &f.truth;
        match t.wand {
            Some(WandPhase::Wave) => {
                waving += 1;
                for (b, board) in t.boards.iter().enumerate() {
                    assert!(
                        board
                            .seen
                            .iter()
                            .all(|s| matches!(s.marker, MarkerId::Wand(_)))
                    );
                    let kept = |s: &&espion_sim::sim::truth::Seen| {
                        let [x, y] = s.pixel;
                        s.blob.is_some()
                            && !s.merged
                            && x >= 2.0
                            && y >= 2.0
                            && x <= w - 3.0
                            && y <= h - 3.0
                    };
                    if board.seen.iter().filter(kept).count() < 4 {
                        continue;
                    }
                    whole[b] += 1;
                    for s in &board.seen {
                        let cx = ((s.pixel[0] + 0.5) / w * GRID.0 as f64) as usize;
                        let cy = ((s.pixel[1] + 0.5) / h * GRID.1 as f64) as usize;
                        cells[b][cy.min(GRID.1 - 1) * GRID.0 + cx.min(GRID.0 - 1)] = true;
                    }
                }
            }
            Some(WandPhase::Floor) => {
                floor_frames += 1;
                let p: Vec<[f64; 3]> = t.markers.iter().map(|m| m.position).collect();
                assert_eq!(p.len(), 4);
                match &floor_first {
                    None => floor_first = Some(p),
                    Some(first) => assert_eq!(first, &p, "the wand moved on the floor"),
                }
            }
            _ => {}
        }
    }
    let floor = floor_first.unwrap();
    for p in &floor {
        assert!((p[2] - Wand::ESPION.diameter / 2.0).abs() < 1e-12);
    }
    // Still on the floor for at least the 2 s the world frame needs.
    assert!(
        f64::from(floor_frames) / 120.0 >= 2.0,
        "{floor_frames} frames"
    );
    (0..n)
        .map(|b| {
            let covered = cells[b].iter().filter(|&&c| c).count() as f64 / cells[b].len() as f64;
            (covered, f64::from(whole[b]) / f64::from(waving))
        })
        .collect()
}

/// The default 40 s of waving fills every camera's image, edges and corners included.
#[test]
fn every_camera_sees_the_waved_wand_over_its_whole_image() {
    let mut low = Vec::new();
    for seed in 1..=8 {
        for (b, (covered, share)) in coverage(seed).into_iter().enumerate() {
            eprintln!(
                "seed {seed}, camera {b}: coverage {:.1} % of {}x{} cells, the whole wand kept in {:.1} % of the waving frames",
                100.0 * covered,
                GRID.0,
                GRID.1,
                100.0 * share
            );
            if covered < 0.95 || share < 0.2 {
                low.push((seed, b));
            }
        }
    }
    assert!(
        low.is_empty(),
        "(seed, camera) {low:?} saw too little of the wand"
    );
}
