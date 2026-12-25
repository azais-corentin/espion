//! What the board's blob IDs bring to the wand search: the same synthetic session (stray
//! blobs in half the camera frames) searched with and without them, the labels checked
//! against the true projections.

mod common;

use common::{SynthOptions, generate, image, nominal, rig};
use espion_calib::{
    Intrinsics, Wand,
    wand2d::{Gates, Reject, WandFinder},
};

#[derive(Debug, Default)]
struct Tally {
    /// Camera frames with all four markers imaged.
    visible: u64,
    found: u64,
    /// Found with a wrong label on some marker.
    mislabelled: u64,
    ambiguous: u64,
    by_ids: u64,
}

fn tally(use_ids: bool, focal_factor: f64) -> Tally {
    let truth = rig(3);
    let synth = generate(
        &truth,
        &SynthOptions {
            seed: 3,
            stray: 0.5,
            wave_s: 60.0,
            over_floor_s: 0.0,
            corner_s: 0.0,
            ..SynthOptions::default()
        },
    );
    let mut t = Tally::default();
    for (c, cam) in truth.iter().enumerate() {
        let start = Intrinsics {
            fx: nominal().fx * focal_factor,
            fy: nominal().fy * focal_factor,
            ..nominal()
        };
        let finder = WandFinder::new(Wand::ESPION, start, Gates::default());
        let mut finder = if use_ids {
            finder
        } else {
            finder.without_ids()
        };
        for ((_, per_cam), pose) in synth.frames.iter().zip(&synth.wand_poses) {
            let want: Vec<_> = Wand::ESPION
                .markers
                .iter()
                .map(|m| image(cam, &(pose * m)))
                .collect();
            let all = want.iter().all(Option::is_some);
            t.visible += u64::from(all);
            match finder.find(&per_cam[c]) {
                Ok(f) => {
                    t.found += 1;
                    t.by_ids += u64::from(f.by_ids);
                    let right = f
                        .pixels
                        .iter()
                        .zip(&want)
                        .all(|(p, w)| w.is_some_and(|w| (p - w).norm() < 1.0));
                    t.mislabelled += u64::from(!right);
                }
                Err(Reject::Ambiguous) => t.ambiguous += 1,
                Err(_) => {}
            }
        }
    }
    t
}

#[test]
fn ids_keep_frames_a_stray_blob_would_make_ambiguous() {
    let with = tally(true, 1.0);
    let without = tally(false, 1.0);
    eprintln!("with IDs: {with:?}");
    eprintln!("without IDs: {without:?}");
    assert!(with.found >= without.found);
    assert!(with.ambiguous < without.ambiguous);
    // The frames they add are labelled right.
    assert!(with.found - with.mislabelled > without.found - without.mislabelled);
    // Wrong labels are rare either way: the bundle adjustment's outlier rejection takes them.
    assert!((with.mislabelled as f64) < 0.01 * with.found as f64);
}

#[test]
fn a_nominal_focal_length_20_percent_off_keeps_the_wand() {
    let right = tally(true, 1.0);
    for factor in [1.2, 1.0 / 1.2] {
        let off = tally(true, factor);
        eprintln!("focal ×{factor:.3}: {off:?}");
        assert!(off.found as f64 > 0.97 * right.found as f64);
        assert!((off.mislabelled as f64) < 0.01 * off.found as f64);
    }
}
