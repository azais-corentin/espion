//! Finding the T wand in one camera's blobs of one frame: three collinear blobs whose spacing
//! fits the bar (250 : 150 mm under perspective) and a fourth off the line near the
//! perpendicular at the middle (0) marker: the bar is placed in 3D from its three blobs
//! (their rays and the wand's spacing), and SIDE must lie near the image of the circle it can
//! be on, square to the bar at ORIGIN. Frames with no such set, or more than one, are
//! rejected. The
//! board's blob IDs carry the labels from frame to frame: a frame whose blobs still carry the
//! last frame's four IDs, in a shape the gates accept, keeps their labels even when the
//! geometry alone would be ambiguous (a stray blob that also fits).
//!
//! The gates work on the blobs undistorted with the nominal intrinsics, in pixels of the
//! nominal focal length, so a strongly distorted bar near the corners still reads as straight.

use nalgebra::{Matrix3, Point2, Vector2, Vector3};

use crate::{camera::Intrinsics, geom::line_distance, session::Spot, wand::Wand};

/// The geometric gates of the search.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gates {
    /// The middle blob's distance from the line through the bar's ends may be at most
    /// `line_px + line_rel × bar length` (pixels).
    pub line_px: f64,
    pub line_rel: f64,
    /// Accepted range of the image ratio |LONG − ORIGIN| / |ORIGIN − SHORT|. The wand's 250 :
    /// 150 reads between 1.13 and 2.56 under perspective when the bar is at least 1 m away
    /// (the ratio scales with the depths of the bar's two halves).
    pub ratio: (f64, f64),
    /// The bar must be at least this long in the image (pixels): a bar seen end-on is not
    /// labelled.
    pub min_bar_px: f64,
    /// Smallest angle between the bar and the ORIGIN → SIDE line in the image (degrees, and
    /// its supplement). A right angle reads within 37° of square up to 60° of tilt.
    pub min_side_angle_deg: f64,
    /// Accepted range of |ORIGIN − SIDE| / |LONG − SHORT| in the image (0.75 seen square).
    pub side_length: (f64, f64),
    /// SIDE may be at most `circle_px + circle_rel × bar length` (pixels) from the image of
    /// the circle it can lie on given the bar's three blobs. Loose enough for a nominal focal
    /// length 20 % off.
    pub circle_px: f64,
    pub circle_rel: f64,
}

impl Default for Gates {
    fn default() -> Self {
        Self {
            line_px: 1.5,
            line_rel: 0.02,
            ratio: (1.08, 3.0),
            min_bar_px: 12.0,
            min_side_angle_deg: 25.0,
            side_length: (0.12, 4.0),
            circle_px: 2.0,
            circle_rel: 0.1,
        }
    }
}

/// Why a frame gave no wand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// Fewer than four blobs.
    TooFew,
    /// More blobs than the search takes ([`MAX_SEARCH`]) and the remembered IDs not among
    /// them.
    TooMany,
    /// No set of four blobs fits the wand.
    NoWand,
    /// More than one set fits, and the IDs don't choose between them.
    Ambiguous,
}

/// The wand found in a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    /// The blobs' pixel centres (as measured, distorted) in label order ([`Wand::LONG`] ..
    /// [`Wand::SIDE`]).
    pub pixels: [Point2<f64>; 4],
    /// The blobs' board IDs in label order.
    pub ids: [u32; 4],
    /// The labels came from the last frame's IDs rather than from the geometric search alone.
    pub by_ids: bool,
}

/// Most blobs the geometric search tries (it looks at every ordered set of four).
pub const MAX_SEARCH: usize = 12;

/// The wand finder of one camera: its nominal intrinsics and the IDs it last labelled.
#[derive(Debug, Clone)]
pub struct WandFinder {
    wand: Wand,
    intrinsics: Intrinsics,
    gates: Gates,
    use_ids: bool,
    last_ids: Option<[u32; 4]>,
}

impl WandFinder {
    /// A finder of `wand` for a camera with intrinsics `intrinsics` (nominal ones are enough).
    pub fn new(wand: Wand, intrinsics: Intrinsics, gates: Gates) -> Self {
        Self {
            wand,
            intrinsics,
            gates,
            use_ids: true,
            last_ids: None,
        }
    }

    /// The same finder ignoring the board's IDs (to measure what they bring).
    pub fn without_ids(mut self) -> Self {
        self.use_ids = false;
        self
    }

    /// Forget the remembered IDs (a new session, a board restart).
    pub fn reset(&mut self) {
        self.last_ids = None;
    }

    /// The wand in a frame's blobs, labelled; frames must come in order for the IDs to help.
    pub fn find(&mut self, spots: &[Spot]) -> Result<Found, Reject> {
        if spots.len() < 4 {
            return Err(Reject::TooFew);
        }
        // Undistorted, in pixels of the nominal focal length. Where the nominal distortion
        // can't be inverted (a nominal focal length far too short pushes the image's corners
        // out of the lens model's range), the blob's raw offset from the principal point.
        let k = &self.intrinsics;
        let ideal = |s: &Spot| -> Point2<f64> {
            let raw = Vector2::new((s.centre.x - k.cx) / k.fx, (s.centre.y - k.cy) / k.fy);
            let n = k.distortion.remove(raw).unwrap_or(raw);
            Point2::new(n.x * k.fx, n.y * k.fx)
        };

        // The remembered IDs first: when all four are present and their shape passes the
        // gates, they keep their labels.
        let remembered = self
            .use_ids
            .then_some(self.last_ids)
            .flatten()
            .and_then(|ids| {
                let mut idx = [0usize; 4];
                for (slot, id) in idx.iter_mut().zip(ids) {
                    *slot = spots.iter().position(|s| s.id == id)?;
                }
                Some(idx)
            });
        if let Some(idx) = remembered {
            let p = idx.map(|i| ideal(&spots[i]));
            if self.bar_fits(p[0], p[1], p[2]) && self.side_fits(p[0], p[1], p[2], p[3]) {
                return Ok(self.accept(spots, idx, true));
            }
        }

        if spots.len() > MAX_SEARCH {
            return Err(Reject::TooMany);
        }
        let mut pts = [Point2::origin(); MAX_SEARCH];
        for (p, s) in pts.iter_mut().zip(spots) {
            *p = ideal(s);
        }
        let pts = &pts[..spots.len()];

        let mut found: Option<[usize; 4]> = None;
        let mut count = 0;
        let mut by_ids: Option<[usize; 4]> = None;
        for a in 0..pts.len() {
            for b in a + 1..pts.len() {
                for m in 0..pts.len() {
                    if m == a || m == b {
                        continue;
                    }
                    let Some((l, s)) = self.bar_ends(pts[a], pts[m], pts[b], a, b) else {
                        continue;
                    };
                    for d in 0..pts.len() {
                        if d == a || d == b || d == m {
                            continue;
                        }
                        if !self.side_fits(pts[l], pts[m], pts[s], pts[d]) {
                            continue;
                        }
                        let idx = [l, m, s, d];
                        count += 1;
                        found = Some(idx);
                        if self.use_ids && self.ids_agree(spots, idx) {
                            by_ids = Some(idx);
                        }
                    }
                }
            }
        }
        match (count, found, by_ids) {
            (0, _, _) => Err(Reject::NoWand),
            (1, Some(idx), _) => Ok(self.accept(spots, idx, false)),
            (_, _, Some(idx)) => Ok(self.accept(spots, idx, true)),
            _ => Err(Reject::Ambiguous),
        }
    }

    fn accept(&mut self, spots: &[Spot], idx: [usize; 4], by_ids: bool) -> Found {
        let ids = idx.map(|i| spots[i].id);
        // ID 0 is no identity (a detector without tracking): nothing to remember then.
        self.last_ids = ids.iter().all(|&i| i != 0).then_some(ids);
        Found {
            pixels: idx.map(|i| spots[i].centre),
            ids,
            by_ids,
        }
    }

    /// At least three of the four blobs carry the label they had in the last frame.
    fn ids_agree(&self, spots: &[Spot], idx: [usize; 4]) -> bool {
        let Some(last) = self.last_ids else {
            return false;
        };
        idx.iter()
            .zip(last)
            .filter(|&(&i, id)| spots[i].id == id)
            .count()
            >= 3
    }

    /// The labels of a collinear set with `m` in the middle: `(LONG, SHORT)` among `(a, b)`.
    fn bar_ends(
        &self,
        pa: Point2<f64>,
        pm: Point2<f64>,
        pb: Point2<f64>,
        a: usize,
        b: usize,
    ) -> Option<(usize, usize)> {
        if self.bar_fits(pa, pm, pb) {
            Some((a, b))
        } else if self.bar_fits(pb, pm, pa) {
            Some((b, a))
        } else {
            None
        }
    }

    /// `long`, `origin`, `short` read as the bar in that order.
    fn bar_fits(&self, long: Point2<f64>, origin: Point2<f64>, short: Point2<f64>) -> bool {
        let g = &self.gates;
        let len = (short - long).norm();
        // Also refuses a NaN length.
        if len.is_nan() || len < g.min_bar_px {
            return false;
        }
        let (dist, t) = line_distance(long, short, origin);
        if dist > g.line_px + g.line_rel * len || !(0.05..0.95).contains(&t) {
            return false;
        }
        let ratio = (origin - long).norm() / (short - origin).norm();
        (g.ratio.0..=g.ratio.1).contains(&ratio)
    }

    /// `side` stands off the bar at `origin`, about square to it: off the line, and near the
    /// image of the circle the SIDE marker can be on (radius |ORIGIN − SIDE| around the bar,
    /// square to it at ORIGIN), the bar placed in 3D from its three blobs.
    fn side_fits(
        &self,
        long: Point2<f64>,
        origin: Point2<f64>,
        short: Point2<f64>,
        side: Point2<f64>,
    ) -> bool {
        let g = &self.gates;
        let bar = short - long;
        let arm = side - origin;
        let (bl, al) = (bar.norm(), arm.norm());
        if al.is_nan() || al < g.side_length.0 * bl || al > g.side_length.1 * bl {
            return false;
        }
        let sin = (bar.x * arm.y - bar.y * arm.x).abs() / (bl * al);
        if sin < g.min_side_angle_deg.to_radians().sin() {
            return false;
        }
        // The nominal focal length may be well off (the lens's field of view was unknown):
        // the circle is tried at the nominal one and 20 % either side.
        FOCAL_SCALES
            .iter()
            .any(|&k| self.on_circle(long, origin, short, side, k * self.intrinsics.fx, g, bl))
    }

    /// `side` lies near the circle's image with the bar placed for focal length `f`.
    #[allow(clippy::too_many_arguments)]
    fn on_circle(
        &self,
        long: Point2<f64>,
        origin: Point2<f64>,
        short: Point2<f64>,
        side: Point2<f64>,
        f: f64,
        g: &Gates,
        bl: f64,
    ) -> bool {
        let Some([l, o, s]) = bar_3d(&self.wand, f, long, origin, short) else {
            return false;
        };
        // An orthonormal pair square to the bar.
        let u = (s - l).normalize();
        let helper = if u.x.abs() < 0.9 {
            Vector3::x()
        } else {
            Vector3::y()
        };
        let e1 = u.cross(&helper).normalize();
        let e2 = u.cross(&e1);
        let r = self.wand.distance(Wand::ORIGIN, Wand::SIDE);
        let miss = |theta: f64| -> f64 {
            let p = o + (e1 * theta.cos() + e2 * theta.sin()) * r;
            if p.z <= 1e-3 {
                return f64::INFINITY;
            }
            (Point2::new(p.x / p.z * f, p.y / p.z * f) - side).norm()
        };
        // Coarse scan, then a ternary search around the best step.
        const STEPS: usize = 72;
        let step = std::f64::consts::TAU / STEPS as f64;
        let (best, _) = (0..STEPS)
            .map(|i| (i as f64 * step, miss(i as f64 * step)))
            .fold((0.0, f64::INFINITY), |a, b| if b.1 < a.1 { b } else { a });
        let (mut lo, mut hi) = (best - step, best + step);
        for _ in 0..30 {
            let (m1, m2) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
            if miss(m1) < miss(m2) {
                hi = m2;
            } else {
                lo = m1;
            }
        }
        miss(0.5 * (lo + hi)) <= g.circle_px + g.circle_rel * bl
    }
}

/// Focal lengths, as multiples of the nominal one, at which SIDE's circle is tried.
const FOCAL_SCALES: [f64; 3] = [1.0, 0.8, 1.25];

/// The bar's markers in the camera frame from their ideal pixels (LONG, ORIGIN, SHORT) for
/// focal length `f`: the depths along the three rays that put ORIGIN between the ends at the
/// wand's spacing, scaled to the bar's length; `None` when no positive depths fit.
fn bar_3d(
    wand: &Wand,
    f: f64,
    long: Point2<f64>,
    origin: Point2<f64>,
    short: Point2<f64>,
) -> Option<[Vector3<f64>; 3]> {
    let ray = |p: Point2<f64>| Vector3::new(p.x / f, p.y / f, 1.0);
    let (a, b, c) = (ray(long), ray(origin), ray(short));
    let length = wand.distance(Wand::LONG, Wand::SHORT);
    let t = wand.distance(Wand::LONG, Wand::ORIGIN) / length;
    // λ_O b = (1 − t) λ_L a + t λ_S c: the null vector of [(1 − t) a, t c, −b].
    let m = Matrix3::from_columns(&[a * (1.0 - t), c * t, -b]);
    let svd = m.svd(false, true);
    let v_t = svd.v_t?;
    let (i, _) = svd
        .singular_values
        .iter()
        .enumerate()
        .min_by(|x, y| x.1.total_cmp(y.1))?;
    let mut x = v_t.row(i).transpose();
    if x.sum() < 0.0 {
        x = -x;
    }
    if x.iter().any(|&d| d <= 0.0) {
        return None;
    }
    let (l, s) = (a * x[0], c * x[1]);
    let scale = length / (s - l).norm();
    let (l, s) = (l * scale, s * scale);
    let o = l + (s - l) * t;
    (l.z > 0.1 && s.z > 0.1 && o.z < 30.0).then_some([l, o, s])
}

#[cfg(test)]
mod tests {
    use nalgebra::{Isometry3, Translation3, UnitQuaternion};

    use super::*;
    use crate::camera::{Camera, Mac};

    fn camera() -> Camera {
        Camera {
            mac: Mac::default(),
            intrinsics: Intrinsics::pinhole(640, 400, 489.5),
            pose: Isometry3::identity(),
        }
    }

    fn spots(cam: &Camera, pose: &Isometry3<f64>, ids: [u32; 4]) -> Vec<Spot> {
        Wand::ESPION
            .markers
            .iter()
            .zip(ids)
            .map(|(m, id)| Spot {
                centre: cam.project(&(pose * m)).unwrap(),
                width: 1.0,
                id,
            })
            .collect()
    }

    fn pose(roll: f64, pitch: f64, yaw: f64) -> Isometry3<f64> {
        Isometry3::from_parts(
            Translation3::new(0.1, -0.05, 2.0),
            UnitQuaternion::from_euler_angles(roll, pitch, yaw),
        )
    }

    #[test]
    fn a_wand_in_any_order_gets_its_labels() {
        let cam = camera();
        let mut f = WandFinder::new(Wand::ESPION, cam.intrinsics, Gates::default()).without_ids();
        for (i, p) in [
            pose(0.0, 0.0, 0.3),
            pose(0.6, -0.4, 2.0),
            pose(-0.5, 0.5, -2.5),
        ]
        .iter()
        .enumerate()
        {
            let mut s = spots(&cam, p, [1, 2, 3, 4]);
            s.rotate_left(i + 1);
            let got = f.find(&s).unwrap();
            assert_eq!(got.ids, [1, 2, 3, 4], "pose {i}");
        }
    }

    #[test]
    fn ids_settle_a_frame_a_stray_blob_makes_ambiguous() {
        let cam = camera();
        let p = pose(0.0, 0.0, 0.0);
        let mut s = spots(&cam, &p, [11, 12, 13, 14]);
        // A stray blob on the other side of the bar, mirroring SIDE: a second T.
        let mirror = Point2::new(s[3].centre.x, 2.0 * s[1].centre.y - s[3].centre.y);
        let mut with_ids = WandFinder::new(Wand::ESPION, cam.intrinsics, Gates::default());
        let mut without = with_ids.clone().without_ids();
        assert!(with_ids.find(&s).is_ok());
        assert!(without.find(&s).is_ok());
        s.push(Spot {
            centre: mirror,
            width: 1.0,
            id: 99,
        });
        assert_eq!(without.find(&s), Err(Reject::Ambiguous));
        let got = with_ids.find(&s).unwrap();
        assert!(got.by_ids);
        assert_eq!(got.ids, [11, 12, 13, 14]);
    }

    #[test]
    fn three_blobs_or_a_bent_bar_give_no_wand() {
        let cam = camera();
        let mut f = WandFinder::new(Wand::ESPION, cam.intrinsics, Gates::default());
        let s = spots(&cam, &pose(0.0, 0.0, 0.0), [1, 2, 3, 4]);
        assert_eq!(f.find(&s[..3]), Err(Reject::TooFew));
        let mut bent = s.clone();
        bent[1].centre.y += 15.0;
        bent.iter_mut().for_each(|b| b.id = 0);
        assert_eq!(f.find(&bent), Err(Reject::NoWand));
    }
}
