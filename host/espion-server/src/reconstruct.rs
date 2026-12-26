//! One frame set to 3D points: which blobs of which cameras are the same marker, and where it
//! is.
//!
//! 1. Predictions first: each tracked marker's prediction is projected into every camera, its
//!    uncertainty with it; the blobs within its gate are claimed for it (the likeliest pair first,
//!    a blob and a track's camera claimed once). Two or more claimed views are triangulated; a view
//!    that disagrees is dropped.
//! 2. The blobs left: every pair of rays from two cameras that pass within `ray_gap_m` of each
//!    other in front of both is a candidate; the candidate's point is projected into the other
//!    cameras, which add their nearest free blob within `support_px`. Candidates are taken by
//!    most views, then least reprojection error, each blob once.
//! 3. A track still without a point gets the likeliest blob left in its gate: what one camera sees
//!    of a marker says where it is across that camera's ray.
//!
//! The cameras see each other's LED rings. Each camera's place is known, so blobs there are left out:
//! two cameras facing each other would otherwise pair their rings at any point between them.
//!
//! Only frames of calibrated cameras whose board was locked and whose LEDs were on are used.

use espion_calib::Camera;
use nalgebra::{Matrix2, Matrix3, Point2, Point3, Vector3};

use crate::{
    group::FrameSet,
    triangulate::{Triangulated, View, residual, triangulate},
};

/// A blob's ray: the camera centre and the unit direction, world.
type Ray = (Point3<f64>, Vector3<f64>);

/// How the matching decides.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    /// Two rays closer than this (m) may be the same marker.
    pub ray_gap_m: f64,
    /// A blob is claimed for a prediction within this many standard deviations of its projection ...
    pub gate_sigmas: f64,
    /// ... the prediction's own uncertainty and this (px) together: how far a blob's centre may be off
    /// when markers' images touch or a hand covers part of one.
    pub claim_sigma_px: f64,
    /// A blob this close (px) to a candidate's projection supports it.
    pub support_px: f64,
    /// A point whose views disagree by more (RMS px) is not taken as is: the view whose
    /// removal leaves the others most consistent is dropped first.
    pub max_rms_px: f64,
    /// The same for a new point of two views: nothing else tells a chance pair from a marker.
    pub max_rms_pair_px: f64,
    /// With four views or more, a view the point of the others misses by more than this many
    /// times their RMS (and by more than `outlier_min_px`) is dropped: a blob that merges two
    /// markers' images, or another marker's blob, within `max_rms_px`.
    pub outlier_factor: f64,
    pub outlier_min_px: f64,
    /// A blob within this distance (m, at the camera) of another camera of the rig is its LEDs.
    pub leds_m: f64,
    /// Fewest views of a new point (not claimed by a prediction).
    pub min_views_new: usize,
    /// Points outside this box (world, m) are not taken.
    pub volume: Option<(Point3<f64>, Point3<f64>)>,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            ray_gap_m: 0.01,
            gate_sigmas: 4.0,
            claim_sigma_px: 0.7,
            support_px: 3.0,
            max_rms_px: 0.5,
            max_rms_pair_px: 0.3,
            outlier_factor: 4.0,
            outlier_min_px: 0.3,
            leds_m: 0.03,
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
    /// The position's covariance, m².
    pub cov: Matrix3<f64>,
    /// Not a marker yet: the markers claim their blobs first.
    pub tentative: bool,
}

/// A blob within a prediction's gate.
struct Claim {
    /// Minus twice the log likelihood, but for a constant.
    cost: f64,
    tentative: bool,
    prediction: usize,
    cam: usize,
    blob: usize,
}

/// One blob of a frame set: the board and the blob's index in that board's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BlobRef {
    pub board: usize,
    pub blob: usize,
}

/// A reconstructed point, or a tracked marker one camera only sees.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub pos: Point3<f64>,
    /// Its blobs, by board. One: `pos` is its track's prediction moved onto the blob's ray.
    pub views: Vec<BlobRef>,
    /// Each view's reprojection error, px; empty with one view, which nothing checks.
    pub residuals: Vec<f64>,
    pub rms: f64,
    /// The inverse of its covariance for a noise of 1 px, m⁻²: nothing along a single view's ray.
    pub info: Matrix3<f64>,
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

    /// The points of `set`: those claimed by `predictions`, then those of the blobs left, then the
    /// single blobs left of tracks without a point.
    pub fn reconstruct(&self, set: &FrameSet, predictions: &[Prediction]) -> Vec<Point> {
        let mut cams: Vec<Cam<'_>> = set
            .frames
            .iter()
            .filter(|f| f.locked && !f.dark)
            .filter_map(|f| {
                let camera = self.camera(f.board)?;
                let pixels: Vec<Point2<f64>> = f
                    .blobs
                    .iter()
                    .map(|b| Point2::new(f64::from(b.x) / 256.0, f64::from(b.y) / 256.0))
                    .collect();
                let mut used: Vec<bool> = (0..f.blobs.len())
                    .map(|i| f.ambient.get(i).copied().unwrap_or(false))
                    .collect();
                self.mask_leds(f.board, camera, &pixels, &mut used);
                Some(Cam {
                    board: f.board,
                    camera,
                    pixels,
                    used,
                })
            })
            .collect();
        let mut points = Vec::new();
        let claims = self.claims(&cams, predictions);
        self.claim(&mut cams, predictions, &claims, &mut points);
        self.discover(&mut cams, &mut points);
        self.glimpse(&mut cams, predictions, &claims, &mut points);
        points
    }

    /// The other cameras' LED rings are no markers: a blob on one is marked used.
    fn mask_leds(&self, board: usize, camera: &Camera, pixels: &[Point2<f64>], used: &mut [bool]) {
        for (i, other) in self.cameras.iter().enumerate() {
            let Some(other) = other.as_ref().filter(|_| i != board) else {
                continue;
            };
            let centre = other.centre();
            let Some(at) = camera.project(&centre) else {
                continue;
            };
            let radius = self.params.leds_m * camera.intrinsics.fx / camera.to_camera(&centre).z;
            for (px, used) in pixels.iter().zip(used.iter_mut()) {
                *used |= (px - at).norm() <= radius;
            }
        }
    }

    /// Every blob within a prediction's gate, the likeliest pairs first.
    fn claims(&self, cams: &[Cam<'_>], predictions: &[Prediction]) -> Vec<Claim> {
        let p = &self.params;
        let mut claims = Vec::new();
        for (pi, pred) in predictions.iter().enumerate() {
            for (ci, cam) in cams.iter().enumerate() {
                let Some(at) = cam.camera.project(&pred.pos) else {
                    continue;
                };
                let view = View {
                    camera: cam.camera,
                    pixel: at,
                };
                let Some((_, j)) = residual(&view, &pred.pos) else {
                    continue;
                };
                let s = j * pred.cov * j.transpose()
                    + Matrix2::identity() * (p.claim_sigma_px * p.claim_sigma_px);
                let Some(inv) = s.try_inverse() else { continue };
                let spread = s.determinant().ln();
                for (bi, px) in cam.pixels.iter().enumerate() {
                    if cam.used[bi] {
                        continue;
                    }
                    let miss = px - at;
                    let d2 = miss.dot(&(inv * miss));
                    if d2 <= p.gate_sigmas * p.gate_sigmas {
                        claims.push(Claim {
                            cost: d2 + spread,
                            tentative: pred.tentative,
                            prediction: pi,
                            cam: ci,
                            blob: bi,
                        });
                    }
                }
            }
        }
        claims.sort_by(|a, b| (a.tentative.cmp(&b.tentative)).then(a.cost.total_cmp(&b.cost)));
        claims
    }

    fn claim(
        &self,
        cams: &mut [Cam<'_>],
        predictions: &[Prediction],
        claims: &[Claim],
        points: &mut Vec<Point>,
    ) {
        let p = &self.params;
        let mut taken = vec![Vec::<(usize, usize)>::new(); predictions.len()];
        for c in claims {
            let views = &mut taken[c.prediction];
            if cams[c.cam].used[c.blob] || views.iter().any(|&(ci, _)| ci == c.cam) {
                continue;
            }
            cams[c.cam].used[c.blob] = true;
            views.push((c.cam, c.blob));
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

    /// The tracks without a point and the likeliest blob left for each: one camera's view, which moves the
    /// prediction onto its ray.
    fn glimpse(
        &self,
        cams: &mut [Cam<'_>],
        predictions: &[Prediction],
        claims: &[Claim],
        points: &mut Vec<Point>,
    ) {
        let mut seen: Vec<bool> = predictions
            .iter()
            .map(|p| points.iter().any(|q| q.track == Some(p.track)))
            .collect();
        for c in claims {
            if seen[c.prediction] || cams[c.cam].used[c.blob] {
                continue;
            }
            let pred = &predictions[c.prediction];
            let view = View {
                camera: cams[c.cam].camera,
                pixel: cams[c.cam].pixels[c.blob],
            };
            let Some((r, j)) = residual(&view, &pred.pos) else {
                continue;
            };
            let Some(inv) = (j * j.transpose()).try_inverse() else {
                continue;
            };
            seen[c.prediction] = true;
            cams[c.cam].used[c.blob] = true;
            points.push(Point {
                pos: pred.pos - j.transpose() * inv * r,
                views: vec![BlobRef {
                    board: cams[c.cam].board,
                    blob: c.blob,
                }],
                residuals: Vec::new(),
                rms: 0.0,
                info: j.transpose() * j,
                track: Some(pred.track),
            });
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
                            && (views.len() > 2 || t.rms <= p.max_rms_pair_px)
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
        info: t.info,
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
    use nalgebra::{Isometry3, Rotation3};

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
                cov: Matrix3::identity() * 1e-5,
                tentative: false,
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
    fn the_cameras_leds_are_no_markers() {
        // Two cameras that face each other, each with the other's ring in the picture, found half a
        // pixel above its place: the rays cross half way.
        let (a, b) = (0, 2);
        let mut r = rig();
        r.set_camera(a, Some(camera(Point3::new(1.9, 1.9, 1.3))));
        r.set_camera(b, Some(camera(Point3::new(-1.9, -1.9, 1.3))));
        let m = markers();
        let mut s = set(&r, &m);
        for (i, j) in [(a, b), (b, a)] {
            let ring = r.camera(j).unwrap().centre();
            let at = r.camera(i).unwrap().project(&ring).unwrap();
            s.frames[i].blobs.push(Blob {
                id: 99,
                x: (at.x * 256.0) as u32,
                y: ((at.y - 0.5) * 256.0) as u32,
                width: 1200,
                flux: 60_000,
                area: 350,
                peak: 255,
            });
        }
        assert_eq!(r.reconstruct(&s, &[]).len(), m.len());
    }

    /// Only the ring itself is masked: a marker held 6 cm above a camera is found.
    #[test]
    fn a_marker_beside_a_cameras_leds_is_kept() {
        let mut r = rig();
        // Two cameras across the room from the third, all at one height.
        for (i, (x, y)) in [(1.9, 1.9), (2.2, 1.2), (-1.9, -1.9)]
            .into_iter()
            .enumerate()
        {
            r.set_camera(i, Some(camera(Point3::new(x, y, 1.3))));
        }
        let truth = r.camera(2).unwrap().centre() + Vector3::z() * 0.06;
        let mut s = set(&r, &[truth]);
        s.frames[2].blobs.clear();
        s.frames[3].blobs.clear();
        assert!(s.frames[..2].iter().all(|f| f.blobs.len() == 1));
        let pts = r.reconstruct(&s, &[]);
        assert_eq!(pts.len(), 1);
        assert!((pts[0].pos - truth).norm() < 0.02);
    }

    /// Nothing but their agreement tells two rays of one marker from a chance crossing, so they must
    /// agree better than the views of a marker that is followed.
    #[test]
    fn two_views_make_a_new_point_only_if_they_agree_well() {
        let r = rig();
        let truth = Point3::new(0.1, -0.2, 1.3);
        let mut s = set(&r, &[truth]);
        s.frames[2].blobs.clear();
        s.frames[3].blobs.clear();
        assert_eq!(r.reconstruct(&s, &[]).len(), 1);
        s.frames[1].blobs[0].y += 200;
        let pred = Prediction {
            track: 7,
            pos: truth,
            cov: Matrix3::identity() * 1e-5,
            tentative: false,
        };
        let pts = r.reconstruct(&s, &[pred]);
        assert_eq!((pts.len(), pts[0].track), (1, Some(7)));
        assert!((0.33..0.45).contains(&pts[0].rms), "{}", pts[0].rms);
        assert!(r.reconstruct(&s, &[]).is_empty());
    }

    /// A new marker crosses the place where a hidden one is expected, in one camera's picture: both its
    /// blobs are its own.
    #[test]
    fn a_hidden_markers_track_takes_no_blob_of_a_new_marker() {
        let r = rig();
        let new = Point3::new(0.1, -0.2, 1.3);
        let mut s = set(&r, &[new]);
        s.frames[2].blobs.clear();
        s.frames[3].blobs.clear();
        let ray = (new - r.camera(0).unwrap().centre()).normalize();
        let hidden = Prediction {
            track: 7,
            pos: new + ray * 0.5,
            cov: Matrix3::identity() * 1e-4,
            tentative: false,
        };
        let pts = r.reconstruct(&s, &[hidden]);
        assert_eq!(pts.len(), 1);
        assert_eq!((pts[0].track, pts[0].views.len()), (None, 2));
        assert!((pts[0].pos - new).norm() < 0.002);
    }

    #[test]
    fn a_marker_claims_its_blobs_before_what_may_become_one() {
        let r = rig();
        let truth = Point3::new(0.1, -0.2, 1.3);
        let pred = |track, off: f64, tentative| Prediction {
            track,
            pos: truth + Vector3::x() * off,
            cov: Matrix3::identity() * 1e-5,
            tentative,
        };
        let pts = r.reconstruct(
            &set(&r, &[truth]),
            &[pred(1, 0.0, true), pred(2, 0.005, false)],
        );
        assert_eq!((pts.len(), pts[0].track), (1, Some(2)));
    }

    #[test]
    fn a_blob_one_camera_sees_moves_its_track_across_the_ray_only() {
        let r = rig();
        let truth = Point3::new(0.1, -0.2, 1.3);
        let mut s = set(&r, &[truth]);
        for f in &mut s.frames[1..] {
            f.blobs.clear();
        }
        let camera = r.camera(0).unwrap();
        let ray = (truth - camera.centre()).normalize();
        let across = ray.cross(&Vector3::z()).normalize();
        let pred = Prediction {
            track: 7,
            pos: truth + ray * 0.02 + across * 0.004,
            cov: Matrix3::identity() * 1e-4,
            tentative: false,
        };
        let pts = r.reconstruct(&s, std::slice::from_ref(&pred));
        assert_eq!(pts.len(), 1);
        assert_eq!((pts[0].track, pts[0].views.len()), (Some(7), 1));
        let off = pts[0].pos - truth;
        assert!((off.dot(&ray) - 0.02).abs() < 5e-4, "{off:?}");
        assert!(off.dot(&across).abs() < 5e-5, "{off:?}");
        assert!((pts[0].info * ray).norm() < 0.01 * pts[0].info.norm());
        // Without a track it could be anywhere on the ray: no point.
        assert!(r.reconstruct(&s, &[]).is_empty());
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
