//! The rendered path (spots drawn into frames, the board's detector on them) against the
//! true projections and the analytic path.

use espion_proto::cam::Message;
use espion_sim::sim::{
    BlobPath, Config, Simulation,
    config::{FaultsConfig, MarkersConfig, OpticsConfig, SceneConfig},
};

/// Centre errors of the lone (unmerged) marker blobs, px: those whose measure window (4
/// widths each side) the frame's edge clips, those with another marker's light inside it
/// (two touching spots the detector split, each measured with some of the other's light),
/// and the rest; and how many sightings had a blob at all.
#[derive(Default)]
struct Errors {
    interior: Vec<f64>,
    edge: Vec<f64>,
    crowded: Vec<f64>,
    detected: usize,
    sightings: usize,
    widths: f64,
}

fn errors(blobs: BlobPath, noise: f64) -> Errors {
    let cfg = Config {
        duration_s: 2.0,
        blobs,
        scene: SceneConfig {
            markers: MarkersConfig {
                count: 10,
                ..MarkersConfig::default()
            },
            ..SceneConfig::default()
        },
        optics: OpticsConfig {
            centre_noise_px: noise,
            ..OpticsConfig::default()
        },
        faults: FaultsConfig {
            ambient_static: 2,
            ..FaultsConfig::default()
        },
        ..Config::default()
    };
    let mut sim = Simulation::new(cfg).unwrap();
    let (w, h) = (
        f64::from(sim.camera().width),
        f64::from(sim.camera().height),
    );
    let mut e = Errors::default();
    while let Some(f) = sim.step() {
        for (tb, d) in f.truth.boards.iter().zip(&f.datagrams) {
            let Message::Blobs(m) = Message::decode(&d.bytes).unwrap() else {
                panic!("not blobs")
            };
            let blobs: Vec<_> = m.blobs().collect();
            for s in &tb.seen {
                e.sightings += 1;
                let Some(i) = s.blob else { continue };
                e.detected += 1;
                if s.merged {
                    continue;
                }
                let b = blobs[usize::from(i)];
                let d = (f64::from(b.x_px()) - s.pixel[0]).hypot(f64::from(b.y_px()) - s.pixel[1]);
                let margin = 4.0 * f64::from(b.width_px()) + 1.0;
                let [x, y] = s.pixel;
                let crowded = tb.seen.iter().any(|o| {
                    o.marker != s.marker && (o.pixel[0] - x).hypot(o.pixel[1] - y) < margin + 1.0
                });
                if x < margin || y < margin || x > w - 1.0 - margin || y > h - 1.0 - margin {
                    e.edge.push(d);
                } else if crowded {
                    e.crowded.push(d);
                } else {
                    e.interior.push(d);
                }
                e.widths += f64::from(b.width_px());
            }
        }
    }
    e.interior.sort_by(f64::total_cmp);
    e.edge.sort_by(f64::total_cmp);
    e.crowded.sort_by(f64::total_cmp);
    e
}

fn rms(v: &[f64]) -> f64 {
    (v.iter().map(|d| d * d).sum::<f64>() / v.len() as f64).sqrt()
}

fn quantile(v: &[f64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v[((v.len() - 1) as f64 * q) as usize]
}

#[test]
fn rendered_blobs_land_on_the_true_projections() {
    let rendered = errors(BlobPath::Rendered, 0.05);
    let analytic = errors(BlobPath::Analytic, 0.05);
    for (name, e) in [("rendered", &rendered), ("analytic", &analytic)] {
        let n = e.interior.len() + e.edge.len() + e.crowded.len();
        eprintln!(
            "{name}: {} of {} sightings in a blob ({:.1} %), mean width {:.2} px; \
             {} lone isolated blobs: RMS {:.3} px, median {:.3}, p99 {:.3}, max {:.3}; \
             {} near an edge: RMS {:.3} px, max {:.3}; {} touching another: RMS {:.3} px, max {:.3}",
            e.detected,
            e.sightings,
            100.0 * e.detected as f64 / e.sightings as f64,
            e.widths / n as f64,
            e.interior.len(),
            rms(&e.interior),
            quantile(&e.interior, 0.5),
            quantile(&e.interior, 0.99),
            quantile(&e.interior, 1.0),
            e.edge.len(),
            rms(&e.edge),
            quantile(&e.edge, 1.0),
            e.crowded.len(),
            rms(&e.crowded),
            quantile(&e.crowded, 1.0),
        );
    }
    assert!(rendered.interior.len() > 1000);
    let r = rms(&rendered.interior);
    assert!(r < 0.05, "rendered RMS {r} px");
    // A handful go further (the report's max); the bound is on all but the worst 1 %.
    let p99 = quantile(&rendered.interior, 0.99);
    assert!(p99 < 0.1, "rendered p99 {p99} px");
    // The detector finds about the sightings the analytic path does.
    let ratio = rendered.detected as f64 / analytic.detected as f64;
    assert!((0.98..=1.02).contains(&ratio), "{ratio}");
}
