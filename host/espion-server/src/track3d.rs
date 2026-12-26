//! Tracking the reconstructed points over frames: each marker keeps its ID while it is the same
//! marker.
//!
//! A track is a Kalman filter on position and velocity. Its prediction and how sure it is of it say
//! which blobs may be the marker ([`Tracker::predict`], the matching in [`crate::reconstruct`]); each
//! point corrects it as far as the cameras determine it, which near the line between two cameras is
//! not at all along that line. A blob only one camera saw corrects it across that camera's ray, and
//! keeps its ID, though the marker is not reported as seen.
//!
//! A tentative track is confirmed (and given its ID) after `confirm_hits` points within
//! `confirm_window` frames. A marker without points is reported at its prediction for `coast_s`; its
//! track waits for it longer, but not longer than it had been followed, so that what flickers does
//! not live from one chance to the next.

use nalgebra::{Matrix3, Matrix6, Point3, SMatrix, Vector3, Vector6};

use crate::reconstruct::{Point, Prediction};

/// How the tracker decides.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    /// How much a marker's velocity wanders: the spectral density of its acceleration, m²/s³, at rest ...
    pub wander_rest: f64,
    /// ... and per (m/s)² of the fastest it was lately: a hand turns where it is slow, but as hard as it
    /// was fast.
    pub wander_per_v2: f64,
    /// How long ago "lately" is, s (it fades with this time constant).
    pub lately_s: f64,
    /// Noise of the blobs' centres in a point whose views agree, px.
    pub sigma_px: f64,
    /// Noise of a blob no other camera confirms, px: it may be merged, half hidden or another's.
    pub alone_sigma_px: f64,
    /// Speed of a marker not followed yet, m/s (one standard deviation an axis).
    pub start_speed_mps: f64,
    /// A point farther than this from the prediction (squared, in standard deviations) says that the
    /// prediction was less sure than it seemed: its covariance grows until it isn't.
    pub surprise: f64,
    /// A point within this many standard deviations of a track's prediction may update it ...
    pub gate_sigmas: f64,
    /// ... their uncertainties and this (m) together.
    pub gate_sigma_m: f64,
    /// Points needed to confirm a track ...
    pub confirm_hits: u32,
    /// ... within this many frames since it started.
    pub confirm_window: u32,
    /// A marker without a point is still reported for this long, s.
    pub coast_s: f64,
    /// A marker no camera sees keeps its ID for this long at most, s ...
    pub hold_s: f64,
    /// ... and one that a single camera sees for this long, s.
    pub hold_alone_s: f64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            wander_rest: 0.2,
            wander_per_v2: 0.5,
            lately_s: 0.3,
            sigma_px: 0.2,
            alone_sigma_px: 0.7,
            start_speed_mps: 2.0,
            surprise: 3.0,
            gate_sigmas: 4.0,
            gate_sigma_m: 0.002,
            confirm_hits: 3,
            confirm_window: 5,
            coast_s: 0.25,
            hold_s: 0.35,
            hold_alone_s: 1.5,
        }
    }
}

/// A tracked marker in one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    /// Stable ID, from 1.
    pub id: u32,
    pub pos: Point3<f64>,
    /// m/s.
    pub vel: Vector3<f64>,
    /// Seen by two cameras or more in this frame (else a prediction, corrected by one camera at most).
    pub seen: bool,
    /// Index of its point in the frame's points, when seen.
    pub point: Option<usize>,
}

#[derive(Debug, Clone)]
struct Track {
    key: u32,
    /// 0 until confirmed.
    id: u32,
    /// Position and velocity at `t_ns`, and their covariance.
    state: Vector6<f64>,
    cov: Matrix6<f64>,
    t_ns: u64,
    /// The square of the fastest it was lately, (m/s)².
    v2: f64,
    born_frame: u64,
    hits: u32,
    /// Its last point, and the last blob any camera had of it.
    seen_ns: u64,
    glimpsed_ns: u64,
    /// Time with points less time without any blob, s, up to `hold_s`.
    credit_s: f64,
}

impl Track {
    fn start(
        key: u32,
        frame: u64,
        t_ns: u64,
        pos: Point3<f64>,
        noise: &Matrix3<f64>,
        p: &Params,
    ) -> Self {
        let mut cov = Matrix6::zeros();
        cov.fixed_view_mut::<3, 3>(0, 0).copy_from(noise);
        cov.fixed_view_mut::<3, 3>(3, 3)
            .fill_diagonal(p.start_speed_mps * p.start_speed_mps);
        Self {
            key,
            id: 0,
            state: Vector6::new(pos.x, pos.y, pos.z, 0.0, 0.0, 0.0),
            cov,
            t_ns,
            v2: 0.0,
            born_frame: frame,
            hits: 1,
            seen_ns: t_ns,
            glimpsed_ns: t_ns,
            credit_s: 0.0,
        }
    }

    /// The state and its covariance at `t_ns`.
    fn at(&self, t_ns: u64, p: &Params) -> (Vector6<f64>, Matrix6<f64>) {
        let dt = secs(t_ns, self.t_ns);
        let mut f = Matrix6::identity();
        for i in 0..3 {
            f[(i, i + 3)] = dt;
        }
        let mut cov = f * self.cov * f.transpose();
        let wander = p.wander_rest + p.wander_per_v2 * self.v2;
        let t = dt.abs();
        for i in 0..3 {
            cov[(i, i)] += wander * t * t * t / 3.0;
            cov[(i, i + 3)] += wander * t * t / 2.0;
            cov[(i + 3, i)] += wander * t * t / 2.0;
            cov[(i + 3, i + 3)] += wander * t;
        }
        (f * self.state, cov)
    }

    /// Corrects the track with `point` at `t_ns`: a Kalman filter's update with the point's information
    /// in place of its covariance, which a single view has not.
    fn correct(&mut self, t_ns: u64, point: &Point, p: &Params) {
        let (x, mut cov) = self.at(t_ns, p);
        let alone = point.views.len() == 1;
        let sigma = if alone { p.alone_sigma_px } else { p.sigma_px };
        let info = point.info / (sigma * sigma);
        let miss = point.pos.coords - x.fixed_rows::<3>(0);
        // The innovation's covariance (P + info⁻¹), inverted.
        let weight = |cov: &Matrix6<f64>| {
            let p = cov.fixed_view::<3, 3>(0, 0);
            Some(info * (Matrix3::identity() + p * info).try_inverse()?)
        };
        let mut s = weight(&cov);
        if let Some(d2) = s.map(|s| miss.dot(&(s * miss)))
            && d2 > p.surprise
            && !alone
        {
            cov *= d2 / p.surprise;
            s = weight(&cov);
        }
        let dt = secs(t_ns, self.t_ns);
        self.t_ns = t_ns;
        self.state = x;
        if let Some(s) = s {
            let columns: SMatrix<f64, 6, 3> = cov.fixed_view::<6, 3>(0, 0).into();
            let gain = columns * s;
            self.state += gain * miss;
            cov -= gain * columns.transpose();
            // Rounding leaves it a little askew.
            cov = (cov + cov.transpose()) * 0.5;
        }
        self.cov = cov;
        let v2 = self.state.fixed_rows::<3>(3).norm_squared();
        self.v2 = v2.max(self.v2 * (-dt / p.lately_s).exp());
    }
}

/// The 3D tracker.
#[derive(Debug, Clone, Default)]
pub struct Tracker {
    pub params: Params,
    tracks: Vec<Track>,
    next_key: u32,
    next_id: u32,
    frames: u64,
    /// Network time of the last frame.
    last_ns: u64,
    /// Confirmed tracks ended since the start.
    ended: u64,
}

impl Tracker {
    pub fn new(params: Params) -> Self {
        Self {
            params,
            next_key: 1,
            next_id: 1,
            ..Self::default()
        }
    }

    /// Every track's predicted position at `t_ns` (network time), for the matching. After a gap in the
    /// frames, the tracks nobody saw for `hold_s` end first: they could be anywhere and would claim
    /// another marker's blobs.
    pub fn predict(&mut self, t_ns: u64) -> Vec<Prediction> {
        let hold_s = self.params.hold_s;
        let ended = &mut self.ended;
        self.tracks.retain(|t| {
            let keep = secs(t_ns, t.glimpsed_ns) <= hold_s;
            *ended += u64::from(!keep && t.id != 0);
            keep
        });
        self.tracks
            .iter()
            .map(|t| {
                let (x, cov) = t.at(t_ns, &self.params);
                Prediction {
                    track: t.key,
                    pos: x.fixed_rows::<3>(0).into_owned().into(),
                    cov: cov.fixed_view::<3, 3>(0, 0).into(),
                    tentative: t.id == 0,
                }
            })
            .collect()
    }

    /// Confirmed tracks ended since the start.
    pub fn ended(&self) -> u64 {
        self.ended
    }

    /// Network time started over: every track ends, none can be continued across it.
    pub fn restart(&mut self) {
        self.ended += self.tracks.iter().filter(|t| t.id != 0).count() as u64;
        self.tracks.clear();
    }

    /// The frame at `t_ns` (network time) with its points; the confirmed markers.
    pub fn update(&mut self, t_ns: u64, points: &[Point]) -> Vec<Marker> {
        let p = &self.params;
        self.frames += 1;
        let dt = secs(t_ns, self.last_ns).clamp(0.0, p.hold_s);
        self.last_ns = t_ns;
        // Which point each track has, and which points have a track.
        let mut point_of: Vec<Option<usize>> = vec![None; self.tracks.len()];
        let mut owned = vec![false; points.len()];
        // Points claimed by a prediction.
        for (pi, pt) in points
            .iter()
            .enumerate()
            .filter(|(_, pt)| pt.views.len() > 1)
        {
            if let Some(key) = pt.track
                && let Some(ti) = self.tracks.iter().position(|t| t.key == key)
                && point_of[ti].is_none()
            {
                point_of[ti] = Some(pi);
                owned[pi] = true;
            }
        }
        // The rest to the tracks left, markers first, the likeliest pairs first.
        let noise: Vec<Option<Matrix3<f64>>> = points
            .iter()
            .zip(&owned)
            .map(|(pt, &owned)| {
                (!owned && pt.views.len() > 1)
                    .then(|| (pt.info / (p.sigma_px * p.sigma_px)).try_inverse())
                    .flatten()
            })
            .collect();
        let mut pairs = Vec::new();
        for (ti, t) in self.tracks.iter().enumerate() {
            if point_of[ti].is_some() || noise.iter().all(Option::is_none) {
                continue;
            }
            let (x, cov) = t.at(t_ns, p);
            for (pi, noise) in noise.iter().enumerate() {
                let Some(noise) = noise else { continue };
                let s = cov.fixed_view::<3, 3>(0, 0)
                    + noise
                    + Matrix3::identity() * (p.gate_sigma_m * p.gate_sigma_m);
                let Some(inv) = s.try_inverse() else { continue };
                let miss = points[pi].pos.coords - x.fixed_rows::<3>(0);
                let d2 = miss.dot(&(inv * miss));
                if d2 <= p.gate_sigmas * p.gate_sigmas {
                    pairs.push((t.id == 0, d2 + s.determinant().ln(), pi, ti));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        for (_, _, pi, ti) in pairs {
            if !owned[pi] && point_of[ti].is_none() {
                point_of[ti] = Some(pi);
                owned[pi] = true;
            }
        }
        // Correct the tracks with their points, else with the blob one camera has of them.
        for (ti, t) in self.tracks.iter_mut().enumerate() {
            if let Some(pi) = point_of[ti] {
                t.correct(t_ns, &points[pi], p);
                t.seen_ns = t_ns;
                t.glimpsed_ns = t_ns;
                t.hits += 1;
                t.credit_s = (t.credit_s + dt).min(p.hold_s);
            } else if let Some(pt) = points
                .iter()
                .find(|pt| pt.views.len() == 1 && pt.track == Some(t.key))
            {
                t.correct(t_ns, pt, p);
                t.glimpsed_ns = t_ns;
            } else {
                t.credit_s -= dt;
            }
        }
        // New tentative tracks.
        for (pi, pt) in points.iter().enumerate() {
            let Some(noise) = noise[pi].filter(|_| !owned[pi]) else {
                continue;
            };
            let mut track = Track::start(self.next_key, self.frames, t_ns, pt.pos, &noise, p);
            track.credit_s = dt;
            self.tracks.push(track);
            self.next_key = self.next_key.wrapping_add(1).max(1);
            point_of.push(Some(pi));
        }
        // Confirm, coast, end.
        let mut out = Vec::new();
        let mut keep = Vec::with_capacity(self.tracks.len());
        for (mut t, point) in std::mem::take(&mut self.tracks).into_iter().zip(point_of) {
            let age = self.frames - t.born_frame + 1;
            if t.id == 0 && t.hits >= p.confirm_hits {
                t.id = self.next_id;
                self.next_id += 1;
            }
            let silent = secs(t_ns, t.seen_ns);
            let alive = if t.id == 0 {
                age <= u64::from(p.confirm_window) && silent <= 2.5 / 120.0
            } else {
                t.credit_s >= 0.0
                    && secs(t_ns, t.glimpsed_ns) <= p.hold_s
                    && silent <= p.hold_alone_s
            };
            if !alive {
                if t.id != 0 {
                    self.ended += 1;
                }
                continue;
            }
            if t.id != 0 && silent <= p.coast_s {
                let (x, _) = t.at(t_ns, p);
                out.push(Marker {
                    id: t.id,
                    pos: x.fixed_rows::<3>(0).into_owned().into(),
                    vel: x.fixed_rows::<3>(3).into(),
                    seen: point.is_some(),
                    point,
                });
            }
            keep.push(t);
        }
        self.tracks = keep;
        out
    }
}

/// `a − b` in seconds.
fn secs(a: u64, b: u64) -> f64 {
    (a as f64 - b as f64) * 1e-9
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconstruct::BlobRef;

    const DT: u64 = 8_333_333;

    fn point(x: f64, y: f64, z: f64) -> Point {
        Point {
            pos: Point3::new(x, y, z),
            views: vec![BlobRef { board: 0, blob: 0 }, BlobRef { board: 1, blob: 0 }],
            residuals: Vec::new(),
            rms: 0.0,
            // Two cameras 2 m away at a right angle.
            info: Matrix3::identity() * 6e4,
            track: None,
        }
    }

    fn run(tr: &mut Tracker, k: u64, pts: &[Point]) -> Vec<Marker> {
        tr.update(k * DT, pts)
    }

    #[test]
    fn two_crossing_markers_keep_their_ids() {
        let mut tr = Tracker::new(Params::default());
        let mut ids = None;
        for k in 0..240u64 {
            let t = k as f64 / 120.0;
            // Two markers at 2 m/s on parallel lines 10 cm apart, passing each other.
            let a = point(-1.0 + 2.0 * t, 0.05, 1.0);
            let b = point(1.0 - 2.0 * t, -0.05, 1.0);
            let m = run(&mut tr, k, &[a, b]);
            if k >= 2 {
                assert_eq!(m.len(), 2, "frame {k}");
                let left = m.iter().find(|m| m.pos.y > 0.0).unwrap().id;
                let right = m.iter().find(|m| m.pos.y < 0.0).unwrap().id;
                match ids {
                    None => ids = Some((left, right)),
                    Some(i) => assert_eq!(i, (left, right), "frame {k}"),
                }
            }
        }
    }

    /// The marker `at` as one camera on the x axis sees it: nothing known along x.
    fn glimpse(tr: &mut Tracker, k: u64, at: Point3<f64>) -> Point {
        let pred = &tr.predict(k * DT)[0];
        Point {
            pos: Point3::new(pred.pos.x, at.y, at.z),
            views: vec![BlobRef { board: 0, blob: 0 }],
            info: Matrix3::from_diagonal(&Vector3::new(0.0, 6e4, 6e4)),
            track: Some(pred.track),
            ..point(0.0, 0.0, 0.0)
        }
    }

    #[test]
    fn a_marker_one_camera_follows_round_a_bend_keeps_its_id() {
        let mut tr = Tracker::new(Params::default());
        // 1 m/s on a circle of 15 cm in the plane that camera sees: half a turn in 0.47 s.
        let at = |k: u64| {
            let a = k as f64 / 120.0 / 0.15;
            Point3::new(0.2, 0.15 * a.cos(), 1.0 + 0.15 * a.sin())
        };
        let id = |m: &[Marker]| m.iter().map(|m| m.id).collect::<Vec<_>>();
        for k in 0..60 {
            run(&mut tr, k, &[point(at(k).x, at(k).y, at(k).z)]);
        }
        for k in 60..116 {
            let g = glimpse(&mut tr, k, at(k));
            let m = run(&mut tr, k, &[g]);
            assert!(m.iter().all(|m| !m.seen && (m.pos - at(k)).norm() < 0.02));
        }
        assert_eq!(
            id(&run(
                &mut tr,
                116,
                &[point(at(116).x, at(116).y, at(116).z)]
            )),
            [1]
        );
        assert_eq!(tr.ended(), 0);
    }

    #[test]
    fn a_marker_only_one_camera_sees_is_let_go_in_the_end() {
        let mut tr = Tracker::new(Params::default());
        let at = Point3::new(0.2, 0.1, 1.0);
        for k in 0..60 {
            run(&mut tr, k, &[point(at.x, at.y, at.z)]);
        }
        for k in 60..60 + 170 {
            let g = glimpse(&mut tr, k, at);
            run(&mut tr, k, &[g]);
        }
        assert_eq!(tr.ended(), 0);
        for k in 230..250 {
            let g = (tr.ended() == 0).then(|| glimpse(&mut tr, k, at));
            run(&mut tr, k, g.as_slice());
        }
        assert_eq!(tr.ended(), 1);
    }

    /// No frames for a while: after longer than a marker is held for, what is seen next is another.
    #[test]
    fn a_gap_in_the_frames_hands_no_id_to_another_marker() {
        // Still for half a second, a gap, then a marker `off` metres away for 5 frames.
        let after = |gap: u64, off: f64| {
            let mut tr = Tracker::new(Params::default());
            for k in 0..60 {
                run(&mut tr, k, &[point(0.0, 0.0, 1.0)]);
            }
            let mut ids = Vec::new();
            for k in 60 + gap..65 + gap {
                tr.predict(k * DT);
                ids = run(&mut tr, k, &[point(off, 0.0, 1.0)]);
            }
            (ids[0].id, tr.ended())
        };
        assert_eq!(after(30, 0.01), (1, 0));
        assert_eq!(after(60, 0.25), (2, 1));
    }

    #[test]
    fn a_spot_that_flickers_does_not_live_on_from_chance_to_chance() {
        let mut tr = Tracker::new(Params::default());
        let mut reported = 0;
        for k in 0..600u64 {
            // Lit for 3 frames of 30.
            let lit = (k % 30 < 3).then(|| point(0.5, 0.5, 0.5));
            reported += run(&mut tr, k, lit.as_slice()).len();
        }
        assert!(reported <= 20 * 5, "{reported} sightings");
    }

    #[test]
    fn a_marker_coasts_through_a_short_gap_and_ends_after_a_long_one() {
        let mut tr = Tracker::new(Params::default());
        let at = |k: u64| point(k as f64 * 0.01, 0.0, 1.0);
        for k in 0..10 {
            run(&mut tr, k, &[at(k)]);
        }
        let id = run(&mut tr, 10, &[at(10)])[0].id;
        // 10 frames hidden (83 ms): coasting, same ID when it comes back.
        for k in 11..21 {
            let m = run(&mut tr, k, &[]);
            assert_eq!(m.len(), 1);
            assert!(!m[0].seen);
            assert!((m[0].pos - at(k).pos).norm() < 0.01);
        }
        assert_eq!(run(&mut tr, 21, &[at(21)])[0].id, id);
        // Hidden for longer than the coast: ended.
        for k in 22..60 {
            run(&mut tr, k, &[]);
        }
        assert!(run(&mut tr, 60, &[]).is_empty());
        assert_eq!(tr.ended(), 1);
    }

    #[test]
    fn a_single_ghost_point_never_becomes_a_marker() {
        let mut tr = Tracker::new(Params::default());
        for k in 0..100u64 {
            let pts = if k % 7 == 0 {
                vec![point(0.5 * (k as f64).sin(), 0.3, 1.0)]
            } else {
                vec![]
            };
            assert!(run(&mut tr, k, &pts).is_empty());
        }
    }
}
