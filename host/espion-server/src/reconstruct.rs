//! One frame set to 3D points: which blobs of which cameras are the same marker, and where it
//! is.
//!
//! 1. Predictions first: each tracked marker's predicted position is projected into every
//!    camera; the nearest free blob within the gate is claimed for it (globally nearest first,
//!    a blob and a track's camera claimed once). Two or more claimed views are triangulated; a
//!    view that disagrees is dropped.
//! 2. The blobs left: every pair of rays from two cameras that pass within `ray_gap_m` of each
//!    other in front of both is a candidate; the candidate's point is projected into the other
//!    cameras, which add their nearest free blob within `support_px`. Candidates are taken by
//!    most views, then least reprojection error, each blob once.
//!
//! Only frames of calibrated cameras whose board was locked and whose LEDs were on are used.

use espion_calib::Camera;
use nalgebra::{Point2, Point3, Vector3};

use crate::{
    group::FrameSet,
    triangulate::{Triangulated, View, triangulate},
};

/// A blob's ray: the camera centre and the unit direction, world.
type Ray = (Point3<f64>, Vector3<f64>);

/// How the matching decides.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    /// Two rays closer than this (m) may be the same marker.
    pub ray_gap_m: f64,
    /// A blob this close (px) to a prediction's projection is claimed for it.
    pub claim_px: f64,
    /// A blob this close (px) to a candidate's projection supports it.
    pub support_px: f64,
    /// A point whose views disagree by more (RMS px) is not taken as is: the view whose
    /// removal leaves the others most consistent is dropped first.
    pub max_rms_px: f64,
    /// With four views or more, a view the point of the others misses by more than this many
    /// times their RMS (and by more than `outlier_min_px`) is dropped: a blob that merges two
    /// markers' images, or another marker's blob, within `max_rms_px`.
    pub outlier_factor: f64,
    pub outlier_min_px: f64,
    /// Fewest views of a new point (not claimed by a prediction).
    pub min_views_new: usize,
    /// Points outside this box (world, m) are not taken.
    pub volume: Option<(Point3<f64>, Point3<f64>)>,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            ray_gap_m: 0.01,
            claim_px: 4.0,
            support_px: 3.0,
            max_rms_px: 0.5,
            outlier_factor: 4.0,
            outlier_min_px: 0.3,
            min_views_new: 2,
            volume: None,
        }
    }
}

/// A tracked marker's prediction for the frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Prediction {
    /// The track's key.
    pub track: u32,
    pub pos: Point3<f64>,
}

/// One blob of a frame set: the board and the blob's index in that board's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BlobRef {
    pub board: usize,
    pub blob: usize,
}

/// A reconstructed point.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub pos: Point3<f64>,
    /// Its blobs, by board.
    pub views: Vec<BlobRef>,
    /// Each view's reprojection error, px.
    pub residuals: Vec<f64>,
    pub rms: f64,
    /// The track whose prediction claimed it.
    pub track: Option<u32>,
}

/// One usable camera of a frame set.
struct Cam<'a> {
    board: usize,
    camera: &'a Camera,
    /// Blob centres, px.
    pixels: Vec<Point2<f64>>,
    used: Vec<bool>,
}

/// Reconstructs frame sets with the rig's cameras.
pub struct Reconstructor {
    /// Each board's calibrated camera, by board index.
    cameras: Vec<Option<Camera>>,
    pub params: Params,
}

impl Reconstructor {
    pub fn new(params: Params) -> Self {
        Self {
            cameras: Vec::new(),
            params,
        }
    }

    /// Board `board`'s camera (`None`: not calibrated, its blobs are not used).
    pub fn set_camera(&mut self, board: usize, camera: Option<Camera>) {
        if self.cameras.len() <= board {
            self.cameras.resize(board + 1, None);
        }
        self.cameras[board] = camera;
    }

    pub fn camera(&self, board: usize) -> Option<&Camera> {
        self.cameras.get(board).and_then(Option::as_ref)
    }

    /// The points of `set`, tracked ones (claimed by `predictions`) first.
    pub fn reconstruct(&self, set: &FrameSet, predictions: &[Prediction]) -> Vec<Point> {
        let mut cams: Vec<Cam<'_>> = set
            .frames
            .iter()
            .filter(|f| f.locked && !f.dark)
            .filter_map(|f| {
                let camera = self.camera(f.board)?;
                Some(Cam {
                    board: f.board,
                    camera,
                    pixels: f
                        .blobs
                        .iter()
                        .map(|b| Point2::new(f64::from(b.x) / 256.0, f64::from(b.y) / 256.0))
                        .collect(),
                    used: (0..f.blobs.len())
                        .map(|i| f.ambient.get(i).copied().unwrap_or(false))
                        .collect(),
                })
            })
            .collect();
        let mut points = Vec::new();
        self.claim(&mut cams, predictions, &mut points);
        self.discover(&mut cams, &mut points);
        points
    }

    fn claim(&self, cams: &mut [Cam<'_>], predictions: &[Prediction], points: &mut Vec<Point>) {
        let p = &self.params;
        // (distance, prediction, camera, blob)
        let mut claims: Vec<(f64, usize, usize, usize)> = Vec::new();
        for (pi, pred) in predictions.iter().enumerate() {
            for (ci, cam) in cams.iter().enumerate() {
                let Some(proj) = cam.camera.project(&pred.pos) else {
                    continue;
                };
                for (bi, px) in cam.pixels.iter().enumerate() {
                    let d = (px - proj).norm();
                    if d <= p.claim_px {
                        claims.push((d, pi, ci, bi));
                    }
                }
            }
        }
        claims.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut taken = vec![Vec::<(usize, usize)>::new(); predictions.len()];
        for (_, pi, ci, bi) in claims {
            if cams[ci].used[bi] || taken[pi].iter().any(|&(c, _)| c == ci) {
                continue;
            }
            cams[ci].used[bi] = true;
            taken[pi].push((ci, bi));
        }
        for (pi, mut views) in taken.into_iter().enumerate() {
            let (point, dropped) = consistent(cams, &mut views, p);
            for (ci, bi) in dropped {
                cams[ci].used[bi] = false;
            }
            match point {
                Some(t) if self.inside(&t.point) => {
                    points.push(point_of(cams, &views, t, Some(predictions[pi].track)));
                }
                _ => {
                    for (ci, bi) in views {
                        cams[ci].used[bi] = false;
                    }
                }
            }
        }
    }

    fn discover(&self, cams: &mut [Cam<'_>], points: &mut Vec<Point>) {
        let p = &self.params;
        let rays: Vec<Vec<Option<Ray>>> = cams
            .iter()
            .map(|c| {
                c.pixels
                    .iter()
                    .zip(&c.used)
                    .map(|(px, &used)| {
                        (!used)
                            .then(|| c.camera.ray(*px))
                            .flatten()
                            .map(|(o, d)| (o, d.into_inner()))
                    })
                    .collect()
            })
            .collect();
        let mut candidates: Vec<(Vec<(usize, usize)>, Triangulated)> = Vec::new();
        for i in 0..cams.len() {
            for j in i + 1..cams.len() {
                for (a, ra) in rays[i].iter().enumerate() {
                    let Some(ra) = ra else { continue };
                    for (b, rb) in rays[j].iter().enumerate() {
                        let Some(rb) = rb else { continue };
                        let Some(mid) = closest(ra, rb, p.ray_gap_m) else {
                            continue;
                        };
                        if !self.inside(&mid) {
                            continue;
                        }
                        let mut views = vec![(i, a), (j, b)];
                        for (ci, cam) in cams.iter().enumerate() {
                            if ci == i || ci == j {
                                continue;
                            }
                            let Some(proj) = cam.camera.project(&mid) else {
                                continue;
                            };
                            let near = cam
                                .pixels
                                .iter()
                                .enumerate()
                                .filter(|(bi, _)| !cam.used[*bi])
                                .map(|(bi, px)| (bi, (px - proj).norm()))
                                .filter(|(_, d)| *d <= p.support_px)
                                .min_by(|x, y| x.1.total_cmp(&y.1));
                            if let Some((bi, _)) = near {
                                views.push((ci, bi));
                            }
                        }
                        let (t, _) = consistent(cams, &mut views, p);
                        if views.len() < p.min_views_new {
                            continue;
                        }
                        views.sort_unstable();
                        if candidates.iter().any(|(v, _)| *v == views) {
                            continue;
                        }
                        if let Some(t) = t
                            && self.inside(&t.point)
                        {
                            candidates.push((views, t));
                        }
                    }
                }
            }
        }
        candidates.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.1.rms.total_cmp(&b.1.rms)));
        for (views, t) in candidates {
            if views.iter().any(|&(ci, bi)| cams[ci].used[bi]) {
                continue;
            }
            for &(ci, bi) in &views {
                cams[ci].used[bi] = true;
            }
            points.push(point_of(cams, &views, t, None));
        }
    }

    fn inside(&self, x: &Point3<f64>) -> bool {
        self.params
            .volume
            .is_none_or(|(lo, hi)| (0..3).all(|i| lo[i] <= x[i] && x[i] <= hi[i]))
    }
}

/// Triangulates `views`, dropping the views that disagree, and returns the point (if two
/// views or more agree) and the views dropped; `views` keeps the rest.
///
/// While the views disagree by more than `max_rms_px` (RMS) and more than two are left, the
/// view whose removal leaves the others most consistent is dropped (a blob of another marker
/// drags the point and spreads its error over every view, so the worst residual does not name
/// it). Then, with four views or more, a view the others' point misses by far more than they
/// agree among themselves is dropped ([`Params::outlier_factor`]).
fn consistent(
    cams: &[Cam<'_>],
    views: &mut Vec<(usize, usize)>,
    p: &Params,
) -> (Option<Triangulated>, Vec<(usize, usize)>) {
    let mut dropped = Vec::new();
    let mut rest = Vec::with_capacity(views.len());
    loop {
        let Some(t) = (views.len() >= 2).then(|| solve(cams, views)).flatten() else {
            dropped.append(views);
            return (None, dropped);
        };
        if views.len() == 2 && t.rms > p.max_rms_px {
            dropped.append(views);
            return (None, dropped);
        }
        if views.len() == 2 || (t.rms <= p.max_rms_px && views.len() < 4) {
            return (Some(t), dropped);
        }
        // Each view against the point of the others: (view, the others' RMS, its miss).
        let loo: Vec<(usize, f64, f64)> = (0..views.len())
            .filter_map(|j| {
                rest.clear();
                rest.extend(
                    views
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != j)
                        .map(|(_, v)| *v),
                );
                let o = solve(cams, &rest)?;
                let (ci, bi) = views[j];
                let miss = cams[ci]
                    .camera
                    .project(&o.point)
                    .map_or(f64::INFINITY, |q| (q - cams[ci].pixels[bi]).norm());
                Some((j, o.rms, miss))
            })
            .collect();
        let drop = if t.rms > p.max_rms_px {
            loo.iter().min_by(|a, b| a.1.total_cmp(&b.1)).map(|l| l.0)
        } else {
            loo.iter()
                .filter(|l| l.2 > p.outlier_min_px.max(p.outlier_factor * l.1))
                .max_by(|a, b| (a.2 / a.1.max(1e-6)).total_cmp(&(b.2 / b.1.max(1e-6))))
                .map(|l| l.0)
        };
        match drop {
            Some(j) => dropped.push(views.remove(j)),
            None if t.rms <= p.max_rms_px => return (Some(t), dropped),
            None => {
                dropped.append(views);
                return (None, dropped);
            }
        }
    }
}

fn solve(cams: &[Cam<'_>], views: &[(usize, usize)]) -> Option<Triangulated> {
    let v: Vec<View<'_>> = views
        .iter()
        .map(|&(ci, bi)| View {
            camera: cams[ci].camera,
            pixel: cams[ci].pixels[bi],
        })
        .collect();
    triangulate(&v)
}

fn point_of(
    cams: &[Cam<'_>],
    views: &[(usize, usize)],
    t: Triangulated,
    track: Option<u32>,
) -> Point {
    Point {
        pos: t.point,
        views: views
            .iter()
            .map(|&(ci, bi)| BlobRef {
                board: cams[ci].board,
                blob: bi,
            })
            .collect(),
        residuals: t.residuals,
        rms: t.rms,
        track,
    }
}

/// Where two rays (origin, unit direction) come closest, if within `gap` and at least 5 cm in
/// front of both origins: the midpoint of their closest approach.
fn closest(
    (o1, d1): &(Point3<f64>, Vector3<f64>),
    (o2, d2): &(Point3<f64>, Vector3<f64>),
    gap: f64,
) -> Option<Point3<f64>> {
    let w = o1 - o2;
    let b = d1.dot(d2);
    let denom = 1.0 - b * b;
    if denom < 1e-9 {
        return None;
    }
    let (d, e) = (d1.dot(&w), d2.dot(&w));
    let s = (b * e - d) / denom;
    let t = (e - b * d) / denom;
    if s < 0.05 || t < 0.05 {
        return None;
    }
    let (p1, p2) = (o1 + d1 * s, o2 + d2 * t);
    ((p1 - p2).norm() <= gap).then(|| nalgebra::center(&p1, &p2))
}

#[cfg(test)]
mod tests {
    use espion_calib::{Distortion, Intrinsics, Mac};
    use espion_proto::cam::Blob;
    use nalgebra::{Isometry3, Matrix3, Rotation3};

    use super::*;
    use crate::group::BoardFrame;

    fn camera(at: Point3<f64>) -> Camera {
        let target = Point3::new(0.0, 0.0, 1.25);
        let z = (target - at).normalize();
        let x = z.cross(&Vector3::z()).normalize();
        let y = z.cross(&x);
        let r = Rotation3::from_matrix_unchecked(Matrix3::from_columns(&[x, y, z]));
        Camera {
            mac: Mac::default(),
            intrinsics: Intrinsics {
                distortion: Distortion {
                    k1: 0.093,
                    k2: -0.18,
                    ..Distortion::default()
                },
                ..Intrinsics::pinhole(640, 400, 489.5)
            },
            pose: Isometry3::from_parts(at.coords.into(), r.into()),
        }
    }

    fn rig() -> Reconstructor {
        let mut r = Reconstructor::new(Params::default());
        for (i, (x, y)) in [(1.9, 1.9), (-1.9, 1.9), (-1.9, -1.9), (1.9, -1.9)]
            .into_iter()
            .enumerate()
        {
            r.set_camera(i, Some(camera(Point3::new(x, y, 2.4))));
        }
        r
    }

    /// The frame set of `markers` seen by every camera, blobs in a scrambled order.
    fn set(r: &Reconstructor, markers: &[Point3<f64>]) -> FrameSet {
        let frames = (0..4)
            .map(|board| {
                let cam = r.camera(board).unwrap();
                let mut blobs: Vec<Blob> = markers
                    .iter()
                    .filter_map(|m| cam.project(m))
                    .enumerate()
                    .map(|(i, p)| Blob {
                        id: i as u32 + 1,
                        x: (p.x * 256.0).round() as u32,
                        y: (p.y * 256.0).round() as u32,
                        width: 600,
                        flux: 1000,
                        area: 12,
                        peak: 200,
                    })
                    .collect();
                blobs.rotate_left(board % markers.len().max(1));
                BoardFrame {
                    board,
                    k: 1,
                    capture_ns: 0,
                    locked: true,
                    dark: false,
                    overflow: false,
                    blobs,
                    ambient: Vec::new(),
                    arrival_ns: 0,
                }
            })
            .collect();
        FrameSet {
            k: 1,
            frames,
            complete: true,
            closed_ns: 0,
        }
    }

    fn markers() -> Vec<Point3<f64>> {
        vec![
            Point3::new(0.0, 0.0, 1.0),
            Point3::new(0.4, -0.3, 1.5),
            Point3::new(-0.6, 0.2, 0.4),
            Point3::new(0.1, 0.7, 1.9),
            Point3::new(-0.3, -0.8, 1.2),
        ]
    }

    #[test]
    fn every_marker_is_found_once_from_scratch() {
        let r = rig();
        let m = markers();
        let pts = r.reconstruct(&set(&r, &m), &[]);
        assert_eq!(pts.len(), m.len());
        for truth in &m {
            let found: Vec<_> = pts
                .iter()
                .filter(|p| (p.pos - truth).norm() < 0.002)
                .collect();
            assert_eq!(found.len(), 1, "{truth:?}");
            assert_eq!(found[0].views.len(), 4);
        }
    }

    #[test]
    fn predictions_claim_their_markers() {
        let r = rig();
        let m = markers();
        let preds: Vec<_> = m
            .iter()
            .enumerate()
            .map(|(i, p)| Prediction {
                track: 100 + i as u32,
                pos: p + Vector3::new(0.003, -0.002, 0.001),
            })
            .collect();
        let pts = r.reconstruct(&set(&r, &m), &preds);
        assert_eq!(pts.len(), m.len());
        for (i, truth) in m.iter().enumerate() {
            let p = pts
                .iter()
                .find(|p| p.track == Some(100 + i as u32))
                .unwrap();
            assert!((p.pos - truth).norm() < 0.002);
        }
    }

    #[test]
    fn unlocked_and_dark_frames_are_not_used() {
        let r = rig();
        let m = markers();
        let mut s = set(&r, &m);
        s.frames[0].locked = false;
        s.frames[1].dark = true;
        s.frames[2].locked = false;
        assert!(r.reconstruct(&s, &[]).is_empty());
    }
}
