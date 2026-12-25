//! Which frames are kept: sharp ones that show the board from somewhere new. One in five is left
//! out of the fit and only measures its error.

use nalgebra::{Isometry3, Vector2, Vector3};

use crate::{detect::Corner, lens::Lens, solve::Sight};

/// Cells of the picture, across and down.
pub const CELLS: (usize, usize) = (16, 10);
/// Most corners kept of a frame, spread over the picture.
const CORNERS: usize = 250;
/// Fewest corners for a frame to be of use.
pub const CORNERS_MIN: usize = 40;
/// Most frames fitted, and most left out.
const FITTED: usize = 150;
const LEFT_OUT: usize = 40;
/// One new frame in this many is left out of the fit.
const LEAVE: usize = 5;

/// The cell of the picture pixel `p` is in.
pub fn cell(lens: &Lens, p: Vector2<f64>) -> usize {
    let part = |v: f64, size: u16, n: usize| {
        (((v + 0.5) / f64::from(size) * n as f64).max(0.0) as usize).min(n - 1)
    };
    part(p.y, lens.height, CELLS.1) * CELLS.0 + part(p.x, lens.width, CELLS.0)
}

/// How the camera was held for a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// The screen's normal in the picture (x to the right, y down): its length is the sine of
    /// the tilt.
    pub normal: Vector2<f64>,
    /// The turn about the camera's own axis, radians.
    pub turn: f64,
    /// The screen point in the middle of the picture, and the distance to it.
    at: Vector2<f64>,
    distance: f64,
}

impl View {
    pub fn of(pose: &Isometry3<f64>) -> Self {
        let normal = pose.rotation * Vector3::z();
        let look = pose.rotation.inverse() * Vector3::z();
        let eye = -(pose.rotation.inverse() * pose.translation.vector);
        let distance = -eye.z / look.z.max(0.1);
        // The turn left when the camera is swung straight the shortest way.
        let level = nalgebra::Rotation3::rotation_between(&Vector3::z(), &look)
            .unwrap_or_else(nalgebra::Rotation3::identity);
        let x = level.inverse() * (pose.rotation.inverse() * Vector3::x());
        Self {
            normal: normal.xy(),
            turn: x.y.atan2(x.x),
            at: (eye + look * distance).xy(),
            distance,
        }
    }

    /// The tilt off the straight view, radians.
    pub fn tilt(&self) -> f64 {
        self.normal.norm().min(1.0).asin()
    }

    /// How different two views are; 1 is worth another frame: 7° of tilt, 25° of turn, an eighth
    /// of the screen's width aside or 15 % of distance.
    fn from(&self, other: &Self) -> f64 {
        let turn = (self.turn - other.turn).sin_cos();
        let turn = turn.0.atan2(turn.1);
        let parts = [
            (self.normal - other.normal).norm() / 0.12,
            (self.at - other.at).norm() / 0.25,
            (self.distance / other.distance).ln() / 0.15,
            turn / 0.44,
        ];
        parts.iter().map(|p| p * p).sum::<f64>().sqrt()
    }
}

/// A frame kept.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub view: View,
    pub sights: Vec<Sight>,
}

/// The frames kept.
#[derive(Debug, Clone, Default)]
pub struct Kept {
    pub fitted: Vec<Frame>,
    pub left_out: Vec<Frame>,
    /// New frames so far.
    pub count: usize,
}

impl Kept {
    /// Keeps the frame if its view is new; whether it did.
    pub fn offer(&mut self, view: View, sights: impl FnOnce() -> Vec<Sight>) -> bool {
        let near = |frames: &[Frame], but: Option<usize>, v: &View| {
            frames
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != but)
                .map(|(_, f)| v.from(&f.view))
                .fold(f64::INFINITY, f64::min)
        };
        let new = near(&self.fitted, None, &view).min(near(&self.left_out, None, &view));
        if new < 1.0 {
            return false;
        }
        let (frames, most) = if self.count % LEAVE == LEAVE - 1 {
            (&mut self.left_out, LEFT_OUT)
        } else {
            (&mut self.fitted, FITTED)
        };
        if frames.len() == most {
            // The one most like another makes room, if the new one is more of its own.
            let (least, i) = (0..most)
                .map(|i| (near(frames, Some(i), &frames[i].view), i))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .expect("frames kept");
            if least >= new {
                return false;
            }
            frames.swap_remove(i);
        }
        frames.push(Frame {
            view,
            sights: sights(),
        });
        self.count += 1;
        true
    }
}

/// At most [`CORNERS`] of `corners`, as many from each cell of the picture as it has, so the
/// crowded middle doesn't outweigh the edges.
pub fn spread(lens: &Lens, corners: &[Corner]) -> Vec<Corner> {
    let mut cells = vec![Vec::new(); CELLS.0 * CELLS.1];
    for c in corners {
        cells[cell(lens, c.pixel)].push(*c);
    }
    let mut out = Vec::with_capacity(corners.len().min(CORNERS));
    let mut round = 0;
    while out.len() < CORNERS.min(corners.len()) {
        out.extend(cells.iter().filter_map(|c| c.get(round)));
        round += 1;
    }
    out.truncate(CORNERS);
    out
}
