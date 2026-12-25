//! How far a measurement is, and the one thing to do next.

use std::f64::consts::{PI, TAU};

use nalgebra::Vector2;

use crate::{
    keep::{CELLS, Kept, View, cell},
    lens::{Apart, Lens},
};

/// Frames that must show the board in a cell of the picture.
const PER_CELL: u16 = 3;
/// A tilt that counts, and the most of a straight view, radians.
const TILT: f64 = 25.0 / 180.0 * PI;
const STRAIGHT: f64 = 12.0 / 180.0 * PI;
/// Sides the screen must be tilted to in the picture.
pub const SIDES: usize = 8;
/// Turn about the camera's own axis, radians.
const TURN: f64 = 60.0 / 180.0 * PI;
/// The turns seen are counted in steps of 5°.
const TURN_STEPS: usize = 72;
/// Lenses fitted to two halves of the frames may differ by this: over most of the picture, and
/// in its corners, pixels.
const STABLE: f64 = 0.1;
const STABLE_CORNER: f64 = 0.5;

/// Where, seen by someone in front of the screen (or looking at the picture); the sides in the
/// order of their direction, from the right on downwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    TopLeft,
    Top,
    TopRight,
    Middle,
}

impl Place {
    /// The place in direction `angle` (0 to the right, a quarter turn down).
    fn towards(angle: f64) -> Self {
        const AROUND: [Place; SIDES] = [
            Place::Right,
            Place::BottomRight,
            Place::Bottom,
            Place::BottomLeft,
            Place::Left,
            Place::TopLeft,
            Place::Top,
            Place::TopRight,
        ];
        AROUND[sector(angle)]
    }

    /// The middle of the place's direction.
    fn angle(self) -> f64 {
        self as usize as f64 / SIDES as f64 * TAU
    }
}

/// The eighth of a turn `angle` is in, the first centred on 0.
fn sector(angle: f64) -> usize {
    (angle.rem_euclid(TAU) / TAU * SIDES as f64).round() as usize % SIDES
}

/// The one thing to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    /// The board is not in the picture.
    ShowBoard,
    /// The movement blurs the picture.
    Slower,
    /// Look straight at the screen.
    Straight,
    /// Look at the screen from this side of it.
    From(Place),
    /// Turn the camera about its own axis.
    Turn,
    /// Bring the board into this part of the picture.
    Fill(Place),
    /// Nothing in particular is missing, only more frames: other places, angles and distances.
    KeepMoving,
    Done,
}

/// The four parts, each 0..=1.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Parts {
    pub picture: f64,
    pub tilt: f64,
    pub turn: f64,
    pub stable: f64,
}

impl Parts {
    fn full(&self) -> bool {
        self.picture.min(self.tilt).min(self.turn).min(self.stable) >= 1.0
    }

    /// Full only when every part is.
    fn mean(&self) -> f64 {
        (self.picture + self.tilt + self.turn + self.stable) / 4.0
    }

    fn max(&self, o: &Self) -> Self {
        Self {
            picture: self.picture.max(o.picture),
            tilt: self.tilt.max(o.tilt),
            turn: self.turn.max(o.turn),
            stable: o.stable,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Progress {
    /// Per cell of the picture, the frames that show the board there.
    cells: Vec<u16>,
    /// Per side of the picture, the largest tilt to it, as a share of [`TILT`].
    sides: [f64; SIDES],
    straight: bool,
    turns: [bool; TURN_STEPS],
    parts: Parts,
    /// The bar only grows.
    bar: f64,
    /// The side asked for, and as which side of the screen: both stay until it is reached.
    aim: Option<(usize, Place)>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            cells: vec![0; CELLS.0 * CELLS.1],
            sides: [0.0; SIDES],
            straight: false,
            turns: [false; TURN_STEPS],
            parts: Parts::default(),
            bar: 0.0,
            aim: None,
        }
    }
}

impl Progress {
    /// Counts the frames kept anew.
    pub fn kept(&mut self, kept: &Kept, lens: &Lens) {
        self.cells.fill(0);
        for f in &kept.fitted {
            let mut seen = [false; CELLS.0 * CELLS.1];
            for s in &f.sights {
                seen[cell(lens, s.pixel)] = true;
            }
            for (n, s) in self.cells.iter_mut().zip(seen) {
                *n += u16::from(s);
            }
            let (v, tilt) = (&f.view, f.view.tilt());
            self.straight |= tilt < STRAIGHT;
            let side = &mut self.sides[sector(v.normal.y.atan2(v.normal.x))];
            *side = side.max((tilt / TILT).min(1.0));
            self.turns[(v.turn.rem_euclid(TAU) / TAU * TURN_STEPS as f64) as usize % TURN_STEPS] =
                true;
        }
        let full = self.cells.iter().map(|&n| n.min(PER_CELL)).sum::<u16>();
        let now = Parts {
            picture: f64::from(full) / f64::from(PER_CELL * self.cells.len() as u16),
            tilt: (self.sides.iter().sum::<f64>() + f64::from(u8::from(self.straight)))
                / (SIDES + 1) as f64,
            turn: (self.turned() / TURN).min(1.0),
            stable: self.parts.stable,
        };
        self.parts = self.parts.max(&now);
        self.bar = self.bar.max(self.parts.mean());
    }

    /// The turn covered: a full one less the widest gap.
    fn turned(&self) -> f64 {
        let seen: Vec<usize> = (0..TURN_STEPS).filter(|&i| self.turns[i]).collect();
        let Some(first) = seen.first() else {
            return 0.0;
        };
        let gap = seen
            .iter()
            .zip(seen.iter().skip(1).chain([&(first + TURN_STEPS)]))
            .map(|(a, b)| b - a)
            .max()
            .unwrap_or(TURN_STEPS);
        (TURN_STEPS - gap) as f64 / TURN_STEPS as f64 * TAU
    }

    /// The lenses of the two halves of the frames are this far apart (`None`: not known, or one
    /// does not cover the picture).
    pub fn halves(&mut self, apart: Option<Apart>) {
        self.parts.stable = apart.map_or(0.0, |a| {
            (STABLE / a.median).min(STABLE_CORNER / a.corner).min(1.0)
        });
        self.bar = self.bar.max(self.parts.mean());
    }

    pub fn parts(&self) -> Parts {
        self.parts
    }

    /// The bar, 0..=1; it never goes back.
    pub fn bar(&self) -> f64 {
        self.bar
    }

    pub fn done(&self) -> bool {
        self.parts.full()
    }

    /// Per cell of the picture, row by row, the share of the frames it needs.
    pub fn cells(&self) -> impl Iterator<Item = f64> {
        self.cells
            .iter()
            .map(|&n| f64::from(n.min(PER_CELL)) / f64::from(PER_CELL))
    }

    /// Per side of the picture (from the right on downwards) the share of the tilt it needs, then
    /// whether the straight view was seen.
    pub fn sides(&self) -> [f64; SIDES + 1] {
        std::array::from_fn(|i| match self.sides.get(i) {
            Some(s) => *s,
            None => f64::from(u8::from(self.straight)),
        })
    }

    /// What to do next; `view` is how the camera is held now (`None`: no board seen), `fast` that
    /// the movement is too fast. The parts come one after the other and a hint stays until it is
    /// followed.
    pub fn hint(&mut self, view: Option<&View>, fast: bool) -> Hint {
        if self.done() {
            return Hint::Done;
        }
        let Some(view) = view else {
            return Hint::ShowBoard;
        };
        if fast {
            return Hint::Slower;
        }
        if !self.straight {
            return Hint::Straight;
        }
        if let Some(place) = self.aim(view) {
            return Hint::From(place);
        }
        if self.parts.turn < 1.0 {
            return Hint::Turn;
        }
        if self.parts.picture < 1.0 {
            return Hint::Fill(self.empty());
        }
        Hint::KeepMoving
    }

    /// The side of the screen to look from next: the one asked for until it is reached, then the
    /// missing one nearest to where the camera is.
    fn aim(&mut self, view: &View) -> Option<Place> {
        // From the picture's axes to the screen's: the camera is turned.
        let place = |side: usize| side as f64 / SIDES as f64 * TAU + view.turn;
        let now = view.normal.y.atan2(view.normal.x);
        let near = |side: usize| (side as f64 / SIDES as f64 * TAU - now).cos();
        self.aim = match self.aim {
            // Asked for by another name only when the camera was clearly turned since.
            Some((side, was)) if self.sides[side] < 1.0 => {
                let off = place(side) - was.angle();
                let same = off.cos() > (0.75 * TAU / SIDES as f64).cos();
                Some((
                    side,
                    if same {
                        was
                    } else {
                        Place::towards(place(side))
                    },
                ))
            }
            _ => (0..SIDES)
                .filter(|&s| self.sides[s] < 1.0)
                .max_by(|&a, &b| near(a).total_cmp(&near(b)))
                .map(|s| (s, Place::towards(place(s)))),
        };
        self.aim.map(|a| a.1)
    }

    /// Where most of the cells are that still need frames.
    fn empty(&self) -> Place {
        let (mut votes, mut middle) = ([0u32; SIDES], 0);
        for (i, &n) in self.cells.iter().enumerate() {
            let missing = u32::from(PER_CELL - n.min(PER_CELL));
            let at = Vector2::new(
                (i % CELLS.0) as f64 + 0.5 - CELLS.0 as f64 / 2.0,
                ((i / CELLS.0) as f64 + 0.5 - CELLS.1 as f64 / 2.0) * CELLS.0 as f64
                    / CELLS.1 as f64,
            );
            if at.norm() < CELLS.0 as f64 / 6.0 {
                middle += missing;
            } else {
                votes[sector(at.y.atan2(at.x))] += missing;
            }
        }
        let (most, side) = votes
            .iter()
            .zip(0..SIDES)
            .map(|(v, s)| (*v, s))
            .max_by_key(|v| v.0)
            .unwrap_or_default();
        if middle > most {
            Place::Middle
        } else {
            Place::towards(side as f64 / SIDES as f64 * TAU)
        }
    }
}
