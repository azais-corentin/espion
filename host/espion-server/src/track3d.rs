//! Tracking the reconstructed points over frames: each marker keeps its ID while it is the same
//! marker.
//!
//! A track predicts its position at constant velocity; a point claimed by a track's prediction
//! during matching updates that track, any other point goes to the nearest free track within
//! the gate, or starts a tentative track. A tentative track is confirmed (and given its ID)
//! after `confirm_hits` points within `confirm_window` frames; a track without points coasts
//! on its prediction for `coast_s`, then ends. The position reported for a marker seen in the
//! frame is its triangulated point (no filter lag); the velocity is filtered (the beta of an
//! alpha-beta filter whose alpha is 1).

use nalgebra::{Point3, Vector3};

use crate::reconstruct::{Point, Prediction};

/// How the tracker decides.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    /// A point this far (m) from a track's prediction may update it ...
    pub gate_m: f64,
    /// ... plus `½ a t²` for a track unseen for `t`: the most a marker's path may bend
    /// away from the prediction, m/s².
    pub accel_mps2: f64,
    /// Points needed to confirm a track ...
    pub confirm_hits: u32,
    /// ... within this many frames since it started.
    pub confirm_window: u32,
    /// A track without points ends after this long, s.
    pub coast_s: f64,
    /// Share of a prediction's miss (per frame time) added to the velocity.
    pub beta: f64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            gate_m: 0.08,
            accel_mps2: 20.0,
            confirm_hits: 3,
            confirm_window: 5,
            coast_s: 0.25,
            beta: 0.5,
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
    /// Seen in this frame (else coasting on its prediction).
    pub seen: bool,
    /// Index of its point in the frame's points, when seen.
    pub point: Option<usize>,
}

#[derive(Debug, Clone)]
struct Track {
    key: u32,
    /// 0 until confirmed.
    id: u32,
    pos: Point3<f64>,
    vel: Vector3<f64>,
    t_ns: u64,
    born_frame: u64,
    hits: u32,
    seen_ns: u64,
}

/// The 3D tracker.
#[derive(Debug, Clone, Default)]
pub struct Tracker {
    pub params: Params,
    tracks: Vec<Track>,
    next_key: u32,
    next_id: u32,
    frames: u64,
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

    /// Every track's predicted position at `t_ns` (network time), for the matching.
    pub fn predict(&self, t_ns: u64) -> Vec<Prediction> {
        self.tracks
            .iter()
            .map(|t| Prediction {
                track: t.key,
                pos: t.pos + t.vel * secs(t_ns, t.t_ns),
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
        self.frames += 1;
        let p = self.params.clone();
        let mut owner: Vec<Option<usize>> = vec![None; points.len()];
        let mut taken = vec![false; self.tracks.len()];
        // Points claimed by a prediction.
        for (pi, pt) in points.iter().enumerate() {
            if let Some(key) = pt.track
                && let Some(ti) = self.tracks.iter().position(|t| t.key == key)
                && !taken[ti]
            {
                taken[ti] = true;
                owner[pi] = Some(ti);
            }
        }
        // The rest by nearest prediction, globally nearest first.
        let mut pairs = Vec::new();
        for (pi, pt) in points.iter().enumerate() {
            if owner[pi].is_some() {
                continue;
            }
            for (ti, t) in self.tracks.iter().enumerate() {
                if taken[ti] {
                    continue;
                }
                let d = (pt.pos - (t.pos + t.vel * secs(t_ns, t.t_ns))).norm();
                let unseen = secs(t_ns, t.seen_ns);
                if d <= p.gate_m + 0.5 * p.accel_mps2 * unseen * unseen {
                    pairs.push((d, pi, ti));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, pi, ti) in pairs {
            if owner[pi].is_none() && !taken[ti] {
                taken[ti] = true;
                owner[pi] = Some(ti);
            }
        }
        // Update the tracks with points.
        let mut point_of = vec![None; self.tracks.len()];
        for (pi, pt) in points.iter().enumerate() {
            let Some(ti) = owner[pi] else { continue };
            let t = &mut self.tracks[ti];
            let dt = secs(t_ns, t.t_ns);
            let pred = t.pos + t.vel * dt;
            let r = pt.pos - pred;
            if dt > 0.0 {
                t.vel += r * (p.beta / dt);
            }
            t.pos = pt.pos;
            t.t_ns = t_ns;
            t.seen_ns = t_ns;
            t.hits += 1;
            point_of[ti] = Some(pi);
        }
        // New tentative tracks.
        for (pi, pt) in points.iter().enumerate() {
            if owner[pi].is_some() {
                continue;
            }
            self.tracks.push(Track {
                key: self.next_key,
                id: 0,
                pos: pt.pos,
                vel: Vector3::zeros(),
                t_ns,
                born_frame: self.frames,
                hits: 1,
                seen_ns: t_ns,
            });
            self.next_key = self.next_key.wrapping_add(1).max(1);
            point_of.push(Some(pi));
        }
        // Confirm, coast, end.
        let mut out = Vec::new();
        let mut keep = Vec::with_capacity(self.tracks.len());
        for (ti, mut t) in std::mem::take(&mut self.tracks).into_iter().enumerate() {
            let age = self.frames - t.born_frame + 1;
            if t.id == 0 && t.hits >= p.confirm_hits {
                t.id = self.next_id;
                self.next_id += 1;
            }
            let silent = secs(t_ns, t.seen_ns);
            let alive = if t.id == 0 {
                age <= u64::from(p.confirm_window) && silent <= 2.5 / 120.0
            } else {
                silent <= p.coast_s
            };
            if !alive {
                if t.id != 0 {
                    self.ended += 1;
                }
                continue;
            }
            if t.id != 0 {
                let seen = point_of[ti].is_some();
                out.push(Marker {
                    id: t.id,
                    pos: if seen {
                        t.pos
                    } else {
                        t.pos + t.vel * secs(t_ns, t.t_ns)
                    },
                    vel: t.vel,
                    seen,
                    point: point_of[ti],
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

    const DT: u64 = 8_333_333;

    fn point(x: f64, y: f64, z: f64) -> Point {
        Point {
            pos: Point3::new(x, y, z),
            views: Vec::new(),
            residuals: Vec::new(),
            rms: 0.0,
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
