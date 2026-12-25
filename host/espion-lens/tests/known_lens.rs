//! A lens that is known, measured from simulated frames.

use espion_lens::{
    board::Board,
    detect::{Corner, Detector},
    lens::Lens,
    sim::{self, Camera, Hold, Random},
    solve::{self, Screen, Sight},
};
use nalgebra::Vector2;

const BOARD: Board = Board::new(1920, 1080);

fn sights(corners: &[Corner]) -> Vec<Sight> {
    corners
        .iter()
        .map(|c| Sight {
            screen: BOARD.corner(c.id.0, c.id.1),
            pixel: c.pixel,
        })
        .collect()
}

/// Where a hand holds the camera over a minute: looking from every side, near and far, turned.
fn holds(n: usize) -> Vec<Hold> {
    let mut r = Random(7);
    (0..n)
        .map(|i| Hold {
            at: Vector2::new(r.unit() - 0.5, 0.5 * (r.unit() - 0.5)),
            distance: 1.0 + 0.7 * r.unit(),
            tilt: 45.0 * r.unit().sqrt(),
            side: 360.0 * i as f64 * 0.381_966,
            turn: if i % 4 == 0 {
                90.0
            } else {
                30.0 * (r.unit() - 0.5)
            },
        })
        .collect()
}

#[test]
fn a_lens_comes_back_from_noisy_corners_and_needs_its_fourth_term() {
    let (truth, screen) = (sim::lens(), sim::screen());
    let mut r = Random(1);
    let frames: Vec<Vec<Sight>> = holds(75)
        .iter()
        .map(|h| {
            sights(&sim::corners(
                &BOARD,
                &truth,
                &screen,
                &h.pose(),
                0.15,
                &mut r,
            ))
        })
        .collect();
    let (fitted, left) = frames.split_at(60);
    let start = Lens::pinhole(1280, 800, 979.0);
    let error = |terms: usize| {
        let f = solve::fit(fitted, &start, &Screen::default(), None, terms).expect("a fit");
        let e = solve::error_on(&f.lens, &f.screen, left).expect("poses");
        let apart = f.lens.apart(&truth).expect("covers");
        println!(
            "{terms} terms: f {:.2}, {apart:?}, error {e:.3}, rms {:.3}",
            f.lens.fx, f.rms
        );
        (apart, e)
    };
    let ((three, e3), (four, e4)) = (error(3), error(4));
    assert!(
        four.median < 0.05 && four.p95 < 0.1 && four.corner < 0.3,
        "{four:?}"
    );
    // Corners noisy by 0.15 px each way: 0.21 px is all that may be left.
    assert!(e4 < 0.22, "{e4}");
    assert!(
        e3 > 1.1 * e4 && three.median > 2.0 * four.median,
        "{e3} {three:?}"
    );
}

#[test]
fn a_lens_comes_back_from_pictures_with_dark_corners() {
    let (truth, screen) = (sim::lens(), sim::screen());
    let camera = Camera::new(BOARD, &truth, screen, 0.15);
    let detector = Detector::new(&BOARD).expect("a detector");
    let mut r = Random(2);
    let mut frames = Vec::new();
    let mut off = Vec::new();
    for h in holds(24) {
        let pose = h.pose();
        let picture = camera.picture(&pose, 200.0, 1.0, &mut r);
        let seen = detector.corners(&picture, 1280, 800);
        assert!(seen.len() > 60, "{h:?}: {} corners", seen.len());
        frames.push(sights(&seen));
        off.extend(seen.iter().map(|c| {
            let at = BOARD.corner(c.id.0, c.id.1);
            (solve::project(&truth, &screen, &pose, at).expect("in front") - c.pixel).norm()
        }));
    }
    off.sort_by(f64::total_cmp);
    println!(
        "corners off: median {:.3}, 99 % {:.3}",
        off[off.len() / 2],
        off[off.len() * 99 / 100]
    );
    assert!(off[off.len() / 2] < 0.1, "{}", off[off.len() / 2]);
    let start = Lens::pinhole(1280, 800, 979.0);
    let f = solve::fit(&frames, &start, &Screen::default(), None, 4).expect("a fit");
    let apart = f.lens.apart(&truth).expect("covers");
    println!(
        "f {:.2} {:.2}, centre {:.2} {:.2}, {apart:?}, rms {:.3}",
        f.lens.fx, f.lens.fy, f.lens.cx, f.lens.cy, f.rms
    );
    assert!(apart.median < 0.1 && apart.corner < 0.5, "{apart:?}");
}
