//! Scoring the tracked markers against the ground truth of a simulated session: position error,
//! markers missed, ghosts and identity switches (CLEAR-MOT style).
//!
//! Each frame, the markers are matched to the true markers nearest first within a gate. A true
//! marker seen by two cameras or more and matched to nothing is a miss (one matched to a
//! coasting marker, a prediction flagged as such, is counted apart: `predicted`); a marker seen
//! in the frame and matched to nothing is a ghost (a coasting one is counted apart: `stray`); a
//! true marker matched to another ID than at its last match is an identity switch.

use std::collections::HashMap;

use espion_sim::sim::{scene::MarkerId, truth::TruthFrame};
use nalgebra::Point3;

use crate::track3d::Marker;

/// One true marker in one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TruthMarker {
    /// Its identity in the scene.
    pub id: u32,
    pub pos: Point3<f64>,
    /// Cameras that truly saw it (in front, in their window, not occluded, LEDs on).
    pub cameras: u8,
}

/// A simulated frame's true markers for the scorer: free marker `i` is ID `i`, the wand's
/// markers are 10 000 + their label.
pub fn truth_markers(f: &TruthFrame) -> Vec<TruthMarker> {
    f.sightings()
        .map(|s| TruthMarker {
            id: match s.id {
                MarkerId::Free(i) => u32::from(i),
                MarkerId::Wand(l) => 10_000 + u32::from(l),
            },
            pos: Point3::from(s.position),
            cameras: s.cameras,
        })
        .collect()
}

/// The score so far.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Score {
    pub frames: u64,
    /// True markers seen by two cameras or more.
    pub visible: u64,
    /// Visible true markers matched to a marker: `matched + misses == visible`. A marker
    /// matched to a true marker fewer than two cameras saw (a prediction coasting through a
    /// dark frame or an occlusion) is neither counted here nor a ghost.
    pub matched: u64,
    /// Those of `matched` with a prediction only (`seen == false`): the cameras saw the marker,
    /// the tracking did not. Their error is not in `errors`.
    pub predicted: u64,
    pub misses: u64,
    pub ghosts: u64,
    /// Coasting markers (predictions, `seen == false`) matched to nothing.
    pub stray: u64,
    pub id_switches: u64,
    /// Position errors of the matched markers seen this frame, m.
    pub errors: Vec<f64>,
}

impl Score {
    /// Root mean square of the position errors, m.
    pub fn rms(&self) -> f64 {
        if self.errors.is_empty() {
            return 0.0;
        }
        (self.errors.iter().map(|e| e * e).sum::<f64>() / self.errors.len() as f64).sqrt()
    }

    /// The `q` quantile (0..=1) of the position errors, m.
    pub fn quantile(&self, q: f64) -> f64 {
        if self.errors.is_empty() {
            return 0.0;
        }
        let mut e = self.errors.clone();
        e.sort_by(f64::total_cmp);
        e[((e.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize]
    }

    /// Share of the visible true markers missed.
    pub fn miss_rate(&self) -> f64 {
        self.misses as f64 / self.visible.max(1) as f64
    }

    /// One line for logs and READMEs.
    pub fn summary(&self) -> String {
        format!(
            "{} frames, {} visible: RMS {:.2} mm, p95 {:.2} mm, max {:.2} mm, misses {} ({:.3} %), only predicted {}, ghosts {}, stray predictions {}, ID switches {}",
            self.frames,
            self.visible,
            self.rms() * 1e3,
            self.quantile(0.95) * 1e3,
            self.quantile(1.0) * 1e3,
            self.misses,
            100.0 * self.miss_rate(),
            self.predicted,
            self.ghosts,
            self.stray,
            self.id_switches,
        )
    }
}

/// Scores frame after frame.
#[derive(Debug, Clone)]
pub struct Scorer {
    /// A marker farther than this (m) from a true marker is not it.
    pub gate_m: f64,
    score: Score,
    last: HashMap<u32, u32>,
}

impl Default for Scorer {
    fn default() -> Self {
        Self {
            gate_m: 0.05,
            score: Score::default(),
            last: HashMap::new(),
        }
    }
}

impl Scorer {
    pub fn score(&self) -> &Score {
        &self.score
    }

    /// Scores one frame.
    pub fn frame(&mut self, truth: &[TruthMarker], markers: &[Marker]) {
        let s = &mut self.score;
        s.frames += 1;
        let mut pairs = Vec::new();
        for (ti, t) in truth.iter().enumerate() {
            for (mi, m) in markers.iter().enumerate() {
                let d = (m.pos - t.pos).norm();
                if d <= self.gate_m {
                    pairs.push((d, ti, mi));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut t_used = vec![false; truth.len()];
        let mut m_used = vec![false; markers.len()];
        for (d, ti, mi) in pairs {
            if t_used[ti] || m_used[mi] {
                continue;
            }
            t_used[ti] = true;
            m_used[mi] = true;
            if truth[ti].cameras >= 2 {
                s.matched += 1;
                s.predicted += u64::from(!markers[mi].seen);
            }
            if markers[mi].seen {
                s.errors.push(d);
            }
            if let Some(old) = self.last.insert(truth[ti].id, markers[mi].id)
                && old != markers[mi].id
            {
                s.id_switches += 1;
            }
        }
        for (ti, t) in truth.iter().enumerate() {
            if t.cameras >= 2 {
                s.visible += 1;
                if !t_used[ti] {
                    s.misses += 1;
                }
            }
        }
        for (m, used) in markers.iter().zip(&m_used) {
            match (used, m.seen) {
                (true, _) => {}
                (false, true) => s.ghosts += 1,
                (false, false) => s.stray += 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nalgebra::Vector3;

    use super::*;

    fn marker(id: u32, x: f64) -> Marker {
        Marker {
            id,
            pos: Point3::new(x, 0.0, 1.0),
            vel: Vector3::zeros(),
            seen: true,
            point: None,
        }
    }

    fn truth(id: u32, x: f64, cameras: u8) -> TruthMarker {
        TruthMarker {
            id,
            pos: Point3::new(x, 0.0, 1.0),
            cameras,
        }
    }

    #[test]
    fn misses_ghosts_and_switches_are_counted() {
        let mut s = Scorer::default();
        s.frame(
            &[truth(1, 0.0, 4), truth(2, 1.0, 3), truth(3, 2.0, 1)],
            &[marker(10, 0.001), marker(11, 1.002), marker(12, 3.0)],
        );
        s.frame(
            &[truth(1, 0.0, 4), truth(2, 1.0, 3)],
            &[marker(11, 0.0), marker(10, 1.0)],
        );
        let mut coasting = marker(13, 5.0);
        coasting.seen = false;
        s.frame(&[truth(1, 0.0, 2)], &[coasting]);
        let sc = s.score();
        assert_eq!(sc.frames, 3);
        assert_eq!(sc.visible, 5);
        assert_eq!(sc.matched, 4);
        assert_eq!(sc.misses, 1);
        assert_eq!(sc.ghosts, 1);
        assert_eq!(sc.stray, 1);
        assert_eq!(sc.id_switches, 2);
        assert!((sc.quantile(1.0) - 0.002).abs() < 1e-12);
    }

    #[test]
    fn a_visible_marker_met_by_a_prediction_only_is_no_miss_but_told_apart() {
        let mut s = Scorer::default();
        let coasting = Marker {
            seen: false,
            ..marker(1, 0.03)
        };
        s.frame(&[truth(1, 0.0, 2)], std::slice::from_ref(&coasting));
        // Fewer than two cameras saw it: a prediction is all there can be.
        s.frame(&[truth(1, 0.0, 1)], &[coasting]);
        let sc = s.score();
        assert_eq!((sc.visible, sc.matched, sc.predicted), (1, 1, 1));
        assert_eq!((sc.misses, sc.stray), (0, 0));
        assert!(sc.errors.is_empty());
    }

    #[test]
    fn predictions_through_a_dark_frame_are_not_matches_of_visible_markers() {
        // The wand's four markers lying still, a dark frame (LEDs off: no camera sees them)
        // between two lit ones; through the dark frame the tracker coasts on its predictions.
        let mut s = Scorer::default();
        let lit: Vec<TruthMarker> = (0..4).map(|i| truth(i, f64::from(i), 3)).collect();
        let dark: Vec<TruthMarker> = (0..4).map(|i| truth(i, f64::from(i), 0)).collect();
        let seen: Vec<Marker> = (0..4).map(|i| marker(20 + i, f64::from(i))).collect();
        let coasting: Vec<Marker> = seen
            .iter()
            .map(|m| Marker {
                seen: false,
                ..m.clone()
            })
            .collect();
        s.frame(&lit, &seen);
        s.frame(&dark, &coasting);
        s.frame(&lit, &seen);
        let sc = s.score();
        assert_eq!(sc.visible, 8);
        assert_eq!(sc.matched, 8);
        assert_eq!(sc.matched + sc.misses, sc.visible);
        assert_eq!((sc.ghosts, sc.stray, sc.id_switches), (0, 0, 0));
        assert_eq!(sc.errors.len(), 8);
    }
}
