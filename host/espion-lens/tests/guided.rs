//! A simulated hand that does what the hints say, and hands that don't.

use espion_lens::{
    board::Board,
    progress::{Hint, Place},
    session::{Outcome, Session},
    sim::{self, Hold, Random},
};
use nalgebra::Vector2;

const BOARD: Board = Board::new(1920, 1080);
/// Frames per second looked at, and the exposure.
const RATE: u64 = 15;
const EXPOSURE_US: f64 = 1000.0;

const REST: Hold = Hold {
    at: Vector2::new(0.0, 0.0),
    distance: 1.25,
    tilt: 5.0,
    side: 200.0,
    turn: 0.0,
};

/// Where someone who follows `hint` holds the camera.
fn followed(hint: Hint, now: Hold) -> Hold {
    let from = |p: Place| match p {
        Place::Right => 0.0,
        Place::BottomRight => 45.0,
        Place::Bottom => 90.0,
        Place::BottomLeft => 135.0,
        Place::Left => 180.0,
        Place::TopLeft => 225.0,
        Place::Top => 270.0,
        Place::TopRight => 315.0,
        Place::Middle => panic!("no side"),
    };
    match hint {
        Hint::Straight => Hold { tilt: 0.0, ..now },
        Hint::From(p) => Hold {
            tilt: 33.0,
            side: from(p),
            ..now
        },
        Hint::Turn => Hold {
            turn: now.turn + 30.0,
            tilt: 10.0,
            ..now
        },
        // Closer and straight: the board then fills the picture.
        Hint::Fill(_) => Hold {
            distance: 0.9,
            tilt: 5.0,
            ..now
        },
        _ => now,
    }
}

/// `a` moved towards `b` as far as a slow hand gets between two frames.
fn towards(a: Hold, b: Hold) -> Hold {
    let polar = |h: &Hold| {
        let s = h.side.to_radians();
        Vector2::new(s.cos(), s.sin()) * h.tilt
    };
    let near = |a: f64, b: f64, most: f64| a + (b - a).clamp(-most, most);
    let (p, q) = (polar(&a), polar(&b));
    let step = (q - p).norm().max(1e-9);
    let tilt = p + (q - p) * (1.2 / step).min(1.0);
    Hold {
        at: a.at + (b.at - a.at) * 0.1,
        distance: near(a.distance, b.distance, 0.02),
        tilt: tilt.norm(),
        side: tilt.y.atan2(tilt.x).to_degrees(),
        turn: near(a.turn, b.turn, 1.5),
    }
}

/// A session of at most `seconds`: `hand` says where to go. How long it took if it finished, and
/// the hints given.
fn session(
    seconds: u64,
    mut hand: impl FnMut(Hint, Hold) -> Hold,
) -> (Option<u64>, Vec<Hint>, Session) {
    let (truth, screen) = (sim::lens(), sim::screen());
    let mut s = Session::new(BOARD, 1280, 800);
    let mut r = Random(3);
    let (mut hold, mut hints, mut bar) = (REST, Vec::new(), 0.0);
    // Told to keep moving, a hand goes somewhere else every two seconds.
    let mut elsewhere = REST;
    for i in 0..seconds * RATE {
        // A hand is never quite still.
        let t = i as f64 / RATE as f64;
        let shaken = Hold {
            at: hold.at + Vector2::new(0.08 * (1.1 * t).sin(), 0.05 * (0.7 * t).cos()),
            ..hold
        };
        let c = sim::corners(&BOARD, &truth, &screen, &shaken.pose(), 0.15, &mut r);
        s.frame(1 + i * 1_000_000 / RATE, EXPOSURE_US, c);
        if i % RATE == 0
            && let Some(w) = s.work()
        {
            s.take(w.solve().expect("a lens"));
        }
        assert!(s.progress().bar() >= bar, "the bar went back");
        bar = s.progress().bar();
        let hint = s.hint();
        if hints.last() != Some(&hint) {
            hints.push(hint);
        }
        if s.progress().done() {
            return (Some(i / RATE), hints, s);
        }
        if i % (2 * RATE) == 0 {
            elsewhere = Hold {
                at: Vector2::new(r.unit() - 0.5, 0.5 * (r.unit() - 0.5)),
                distance: 0.9 + 0.8 * r.unit(),
                tilt: 35.0 * r.unit(),
                side: 360.0 * r.unit(),
                turn: hold.turn,
            };
        }
        hold = towards(
            hold,
            match hint {
                Hint::KeepMoving => elsewhere,
                h => hand(h, hold),
            },
        );
    }
    (None, hints, s)
}

fn check(o: &Outcome) {
    let apart = o.lens.apart(&sim::lens()).expect("covers");
    println!("{} terms, errors {:.3?}, {apart:?}", o.terms, o.errors);
    assert_eq!(o.terms, 4);
    assert!(apart.median < 0.1 && apart.corner < 0.5, "{apart:?}");
    let three = o.three_terms.expect("covers");
    assert!(three.corner > 2.0, "{three:?}");
}

#[test]
fn a_hand_that_follows_the_hints_gets_the_lens_within_two_minutes() {
    let (took, hints, s) = session(120, followed);
    println!("took {took:?} s, {:?} frames, hints {hints:?}", s.frames());
    assert!(took.is_some(), "not done: {:?}", s.progress().parts());
    check(&s.all().finish().expect("a lens"));
}

#[test]
fn hints_hold_for_a_camera_on_its_side() {
    let mut first = true;
    let (took, hints, s) = session(150, |hint, now| {
        if std::mem::take(&mut first) {
            return Hold { turn: 90.0, ..now };
        }
        let go = followed(hint, now);
        Hold {
            turn: go.turn.max(now.turn + 1.0).min(90.0 + 75.0),
            ..go
        }
    });
    println!("took {took:?} s, hints {hints:?}");
    assert!(took.is_some(), "not done: {:?}", s.progress().parts());
}

#[test]
fn a_part_of_the_picture_never_shown_the_board_keeps_it_from_ending() {
    // Too far away for the board to reach the picture's corners.
    let (took, hints, s) = session(90, |hint, now| Hold {
        distance: 2.6,
        at: Vector2::zeros(),
        ..followed(hint, now)
    });
    println!("parts {:?}, hints {hints:?}", s.progress().parts());
    assert_eq!(took, None);
    assert!(matches!(hints.last(), Some(Hint::Fill(p)) if *p != Place::Middle));
}

#[test]
fn a_side_never_looked_from_keeps_it_from_ending_and_is_asked_for() {
    let (took, hints, _) = session(90, |hint, now| match hint {
        Hint::From(Place::Left) => Hold { tilt: 5.0, ..now },
        h => followed(h, now),
    });
    assert_eq!(took, None);
    assert_eq!(hints.last(), Some(&Hint::From(Place::Left)));
}

#[test]
fn a_fast_movement_is_told_off_and_its_frames_are_not_kept() {
    let (truth, screen) = (sim::lens(), sim::screen());
    let mut s = Session::new(BOARD, 1280, 800);
    let mut r = Random(4);
    for i in 0..20u64 {
        // 0.1 of the screen's half width a frame: over 1000 px/s.
        let hold = Hold {
            at: Vector2::new(-1.0 + 0.1 * i as f64, 0.0),
            ..REST
        };
        let c = sim::corners(&BOARD, &truth, &screen, &hold.pose(), 0.1, &mut r);
        s.frame(1 + i * 1_000_000 / RATE, EXPOSURE_US, c);
    }
    assert_eq!((s.hint(), s.frames()), (Hint::Slower, (0, 0)));
    // One frame without the board says nothing, a second without it does.
    let last = 1 + 19 * 1_000_000 / RATE;
    assert_eq!(s.frame(last + 100_000, EXPOSURE_US, Vec::new()).view, None);
    assert_ne!(s.hint(), Hint::ShowBoard);
    s.frame(last + 1_200_000, EXPOSURE_US, Vec::new());
    assert_eq!(s.hint(), Hint::ShowBoard);
}
