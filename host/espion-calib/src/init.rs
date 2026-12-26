//! The rig's first estimate, with no prior pose: for each pair of cameras that saw the wand in
//! enough of the same frames, the essential matrix (normalised 8-point inside RANSAC, on the
//! intrinsics given), its decomposition with the cheirality check, and the scale from the
//! wand's known lengths. The pairs' relative poses are chained from camera 0 over the spanning
//! tree of the pair graph with the most inliers, and each frame's wand pose is fitted to its
//! markers triangulated from every camera that saw it.
//!
//! Poses here are in the rig frame: camera 0's frame, until [`crate::world`] sets the world.

use nalgebra::{
    Isometry3, Matrix3, Point3, Rotation3, SMatrix, SVector, Translation3, UnitQuaternion, Vector2,
    Vector3,
};

use crate::{
    ba::{BaCamera, project},
    camera::Intrinsics,
    geom::{SplitMix, fit_rigid, ray, triangulate_rays},
    session::{View, WandFrame, normalize},
    wand::Wand,
};

/// A marker seen by two cameras: its normalized point in each.
type Correspondence = (Vector2<f64>, Vector2<f64>);

/// Views of a solved rig agree on a wand when its markers are this close (px) to where they have
/// them: far above a blob's noise and a solved rig's errors, yet below the 2.6 px between a small wand's
/// ball and its mirror image in the floor 3 m away, which the pose moves towards.
const AGREE_PX: f64 = 1.0;

/// The initialisation's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InitOptions {
    /// Fewest frames two cameras must share for their pair to be estimated.
    pub min_shared_frames: usize,
    /// RANSAC draws per pair.
    pub ransac_iterations: usize,
    /// Inlier gate of the epipolar (Sampson) distance, pixels of the focal length given.
    pub inlier_px: f64,
    /// Largest RMS distance (metres) between a frame's triangulated markers and the wand
    /// fitted to them for the frame to get a pose.
    pub max_wand_fit: f64,
    /// RANSAC's seed.
    pub seed: u64,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self {
            min_shared_frames: 20,
            ransac_iterations: 400,
            inlier_px: 4.0,
            max_wand_fit: 0.05,
            seed: 0x5eed_ca11b,
        }
    }
}

/// One camera pair's estimate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pair {
    pub a: usize,
    pub b: usize,
    /// Frames where both saw the wand.
    pub frames: usize,
    /// Marker correspondences within the epipolar gate.
    pub inliers: usize,
    /// Camera `b`'s frame from camera `a`'s, metres.
    pub b_from_a: Isometry3<f64>,
}

/// The first estimate.
#[derive(Debug, Clone, PartialEq)]
pub struct Initial {
    /// Each camera's pose, camera from rig (camera 0's is the identity).
    pub poses: Vec<Isometry3<f64>>,
    /// Each frame's wand pose, rig from wand (`None`: too few views or a poor fit).
    pub wands: Vec<Option<Isometry3<f64>>>,
    /// Every pair estimated.
    pub pairs: Vec<Pair>,
    /// The pairs `(a, b)` of the spanning tree the poses were chained over.
    pub tree: Vec<(usize, usize)>,
    /// Median reprojection error of the wand's markers with these poses (pixels): the
    /// estimate's quality, which compares focal lengths in a sweep.
    pub median_px: f64,
}

/// Why there is no first estimate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitError {
    /// These cameras share too few wand frames with the others to be placed.
    Unconnected(Vec<usize>),
}

impl std::fmt::Display for InitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unconnected(c) => {
                write!(f, "cameras {c:?} share too few wand frames with the rest")
            }
        }
    }
}

impl std::error::Error for InitError {}

/// The first estimate of a rig of `intrinsics.len()` cameras from its wand frames.
pub fn initialise(
    frames: &[WandFrame],
    intrinsics: &[Intrinsics],
    wand: &Wand,
    opts: &InitOptions,
) -> Result<Initial, InitError> {
    let n = intrinsics.len();
    // Every view's markers in normalized coordinates, once.
    let normalized: Vec<Vec<Option<[Vector2<f64>; 4]>>> = frames
        .iter()
        .map(|f| {
            f.views
                .iter()
                .map(|v| {
                    let k = &intrinsics[v.camera];
                    let mut out = [Vector2::zeros(); 4];
                    for (o, p) in out.iter_mut().zip(v.pixels) {
                        *o = k.normalized(p)?;
                    }
                    Some(out)
                })
                .collect()
        })
        .collect();

    let mut rng = SplitMix::new(opts.seed);
    let mut pairs = Vec::new();
    let mut corr: Vec<Correspondence> = Vec::new();
    for a in 0..n {
        for b in a + 1..n {
            corr.clear();
            for (f, nv) in frames.iter().zip(&normalized) {
                let find = |c: usize| {
                    f.views
                        .iter()
                        .position(|v| v.camera == c)
                        .and_then(|i| nv[i])
                };
                if let (Some(pa), Some(pb)) = (find(a), find(b)) {
                    corr.extend(pa.into_iter().zip(pb));
                }
            }
            let shared = corr.len() / 4;
            if shared < opts.min_shared_frames {
                continue;
            }
            let f_px = 0.5 * (intrinsics[a].fx + intrinsics[b].fx);
            let gate = opts.inlier_px / f_px;
            if let Some((b_from_a, inliers)) = estimate_pair(&corr, gate, wand, opts, &mut rng) {
                pairs.push(Pair {
                    a,
                    b,
                    frames: shared,
                    inliers,
                    b_from_a,
                });
            }
        }
    }

    // Maximum spanning tree (Kruskal) over the pairs, weighted by inliers.
    let mut order: Vec<usize> = (0..pairs.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(pairs[i].inliers));
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let mut tree = Vec::new();
    for i in order {
        let (ra, rb) = (root(&mut parent, pairs[i].a), root(&mut parent, pairs[i].b));
        if ra != rb {
            parent[ra] = rb;
            tree.push(i);
        }
    }
    // Chain the poses out from camera 0.
    let mut poses: Vec<Option<Isometry3<f64>>> = vec![None; n];
    poses[0] = Some(Isometry3::identity());
    loop {
        let mut grew = false;
        for &i in &tree {
            let p = &pairs[i];
            match (poses[p.a], poses[p.b]) {
                (Some(pa), None) => {
                    poses[p.b] = Some(p.b_from_a * pa);
                    grew = true;
                }
                (None, Some(pb)) => {
                    poses[p.a] = Some(p.b_from_a.inverse() * pb);
                    grew = true;
                }
                _ => {}
            }
        }
        if !grew {
            break;
        }
    }
    let unconnected: Vec<usize> = (0..n).filter(|&c| poses[c].is_none()).collect();
    if !unconnected.is_empty() {
        return Err(InitError::Unconnected(unconnected));
    }
    let poses: Vec<Isometry3<f64>> = poses.into_iter().flatten().collect();

    // Each frame's wand: triangulate its markers, fit the wand to them.
    let mut errors = Vec::new();
    let wands = frames
        .iter()
        .zip(&normalized)
        .map(|(f, nv)| {
            let pose = wand_pose(f, nv, &poses, wand, opts.max_wand_fit)?;
            for (v, n) in f.views.iter().zip(nv) {
                if n.is_none() {
                    continue;
                }
                let cam = BaCamera {
                    intrinsics: intrinsics[v.camera],
                    camera_from_rig: poses[v.camera],
                };
                for (m, p) in wand.markers.iter().zip(v.pixels) {
                    if let Some(q) = project(&cam, &pose, m) {
                        errors.push((q - p).norm());
                    }
                }
            }
            Some(pose)
        })
        .collect();
    let median_px = median(&mut errors).unwrap_or(f64::INFINITY);
    Ok(Initial {
        poses,
        wands,
        tree: tree.iter().map(|&i| (pairs[i].a, pairs[i].b)).collect(),
        pairs,
        median_px,
    })
}

/// The wand pose (rig from wand) fitted to the markers triangulated from a frame's views.
pub fn wand_pose(
    frame: &WandFrame,
    normalized: &[Option<[Vector2<f64>; 4]>],
    poses: &[Isometry3<f64>],
    wand: &Wand,
    max_fit: f64,
) -> Option<Isometry3<f64>> {
    let mut points = [Point3::origin(); 4];
    for (m, p) in points.iter_mut().enumerate() {
        *p = triangulate_rays(
            frame
                .views
                .iter()
                .zip(normalized)
                .filter_map(|(v, n)| n.map(|n| ray(&poses[v.camera], n[m]))),
        )?;
    }
    let pose = fit_rigid(&wand.markers, &points)?;
    let rms = (wand
        .markers
        .iter()
        .zip(&points)
        .map(|(m, p)| (pose * m - p).norm_squared())
        .sum::<f64>()
        / 4.0)
        .sqrt();
    (rms <= max_fit).then_some(pose)
}

/// The wand pose (rig from wand) that a frame's views agree on, with the cameras of a solved rig, and
/// those views. While a marker is more than [`AGREE_PX`] from where the pose has it, the view without
/// which the others agree best is left out: it shows something else, such as some of the wand's balls and
/// the mirror images of the others in a shiny floor, which may well look like a wand. `None` if no two
/// views agree.
pub fn agreed_wand(
    frame: &WandFrame,
    cameras: &[BaCamera],
    wand: &Wand,
) -> Option<(Isometry3<f64>, Vec<View>)> {
    let poses: Vec<Isometry3<f64>> = cameras.iter().map(|c| c.camera_from_rig).collect();
    // The pose of some views, and their marker farthest off, px.
    let fit = |views: Vec<View>| {
        let frame = WandFrame { k: frame.k, views };
        let normalized = normalize(&frame, |c| cameras[c].intrinsics);
        let pose = wand_pose(&frame, &normalized, &poses, wand, f64::INFINITY)?;
        let worst = frame
            .views
            .iter()
            .flat_map(|v| wand.markers.iter().zip(v.pixels).map(|m| (v.camera, m)))
            .map(|(c, (m, p))| {
                project(&cameras[c], &pose, m).map_or(f64::INFINITY, |q| (q - p).norm())
            })
            .fold(0.0, f64::max);
        Some((worst, pose, frame.views))
    };
    let mut best = fit(frame.views.clone())?;
    while best.0 > AGREE_PX {
        let views = best.2;
        if views.len() <= 2 {
            return None;
        }
        best = (0..views.len())
            .filter_map(|i| {
                let mut others = views.clone();
                others.remove(i);
                fit(others)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))?;
    }
    Some((best.1, best.2))
}

/// The median of `v` (reordered); `None` when empty.
pub fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mid = v.len() / 2;
    let (_, m, _) = v.select_nth_unstable_by(mid, f64::total_cmp);
    Some(*m)
}

/// Fewest RANSAC draws, whatever the inlier ratio says.
const MIN_DRAWS: usize = 30;

/// Camera `b`'s pose from camera `a`'s and the number of inliers, from the correspondences
/// `(a, b)` in normalized coordinates, four per frame in wand label order.
fn estimate_pair(
    corr: &[Correspondence],
    gate: f64,
    wand: &Wand,
    opts: &InitOptions,
    rng: &mut SplitMix,
) -> Option<(Isometry3<f64>, usize)> {
    let frames = corr.len() / 4;
    let gate2 = gate * gate;
    let mut best: Option<(Matrix3<f64>, usize)> = None;
    let mut sample = [(Vector2::zeros(), Vector2::zeros()); 8];
    let mut picked = [usize::MAX; 8];
    // Draws needed for a 99.9 % chance of one all-inlier sample at the best inlier ratio so
    // far (at most the configured number).
    let mut needed = opts.ransac_iterations;
    let mut drawn = 0;
    while drawn < needed {
        drawn += 1;
        // Eight different frames, one marker of each: wand markers of one frame lie too close
        // together to pin the geometry.
        for i in 0..8 {
            let f = loop {
                let f = rng.below(frames);
                if !picked[..i].contains(&f) {
                    break f;
                }
            };
            picked[i] = f;
            sample[i] = corr[4 * f + rng.below(4)];
        }
        let Some(e) = eight_point(&sample) else {
            continue;
        };
        let count = corr.iter().filter(|c| sampson(&e, c) < gate2).count();
        if best.is_none_or(|(_, n)| count > n) {
            best = Some((e, count));
            let w = count as f64 / corr.len() as f64;
            let miss = 1.0 - w.powi(8);
            let n = if miss <= 0.0 {
                MIN_DRAWS
            } else {
                ((0.001f64.ln() / miss.ln()).ceil() as usize).max(MIN_DRAWS)
            };
            needed = needed.min(n);
        }
    }
    let (e, _) = best?;
    // Refit on every inlier, then recount.
    let inliers: Vec<_> = corr
        .iter()
        .copied()
        .filter(|c| sampson(&e, c) < gate2)
        .collect();
    let e = eight_point(&inliers)?;
    let inliers: Vec<_> = corr
        .iter()
        .copied()
        .filter(|c| sampson(&e, c) < gate2)
        .collect();

    // Decomposition: the candidate with the most points in front of both cameras.
    let (r, t) = decompose(&e).into_iter().max_by_key(|(r, t)| {
        inliers
            .iter()
            .filter(|c| two_view(r, t, c).is_some())
            .count()
    })?;

    // Scale: the wand's six marker distances against the unit-baseline triangulation, over
    // every frame whose four markers are inliers.
    let mut ratios = Vec::new();
    for f in 0..frames {
        let c = &corr[4 * f..4 * f + 4];
        if c.iter().any(|c| sampson(&e, c) >= gate2) {
            continue;
        }
        let mut pts = [Point3::origin(); 4];
        let mut ok = true;
        for (p, c) in pts.iter_mut().zip(c) {
            match two_view(&r, &t, c) {
                Some(x) => *p = x,
                None => ok = false,
            }
        }
        if !ok {
            continue;
        }
        for i in 0..4 {
            for j in i + 1..4 {
                let d = (pts[i] - pts[j]).norm();
                if d > 0.0 {
                    ratios.push(wand.distance(i, j) / d);
                }
            }
        }
    }
    let scale = median(&mut ratios)?;
    let rot = UnitQuaternion::from_rotation_matrix(&Rotation3::from_matrix_unchecked(r));
    Some((
        Isometry3::from_parts(Translation3::from(t * scale), rot),
        inliers.len(),
    ))
}

/// The squared Sampson distance of correspondence `(x1, x2)` to `x2ᵀ E x1 = 0`.
fn sampson(e: &Matrix3<f64>, (x1, x2): &Correspondence) -> f64 {
    let a = Vector3::new(x1.x, x1.y, 1.0);
    let b = Vector3::new(x2.x, x2.y, 1.0);
    let ea = e * a;
    let eb = e.transpose() * b;
    let num = b.dot(&ea);
    num * num / (ea.x * ea.x + ea.y * ea.y + eb.x * eb.x + eb.y * eb.y)
}

/// The essential matrix of at least eight correspondences (Hartley-normalised 8-point,
/// projected onto the essential manifold).
fn eight_point(corr: &[Correspondence]) -> Option<Matrix3<f64>> {
    if corr.len() < 8 {
        return None;
    }
    let norm = |pick: fn(&Correspondence) -> Vector2<f64>| {
        let n = corr.len() as f64;
        let c = corr.iter().map(pick).fold(Vector2::zeros(), |a, p| a + p) / n;
        let d = corr.iter().map(|x| (pick(x) - c).norm()).sum::<f64>() / n;
        let s = std::f64::consts::SQRT_2 / d.max(1e-12);
        Matrix3::new(s, 0.0, -s * c.x, 0.0, s, -s * c.y, 0.0, 0.0, 1.0)
    };
    let t1 = norm(|c| c.0);
    let t2 = norm(|c| c.1);
    let mut m = SMatrix::<f64, 9, 9>::zeros();
    for (x1, x2) in corr {
        let a = t1 * Vector3::new(x1.x, x1.y, 1.0);
        let b = t2 * Vector3::new(x2.x, x2.y, 1.0);
        let row = SVector::<f64, 9>::from_column_slice(&[
            b.x * a.x,
            b.x * a.y,
            b.x,
            b.y * a.x,
            b.y * a.y,
            b.y,
            a.x,
            a.y,
            1.0,
        ]);
        m += row * row.transpose();
    }
    let eig = m.symmetric_eigen();
    let (i, _) = eig
        .eigenvalues
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))?;
    let v = eig.eigenvectors.column(i);
    let f = Matrix3::new(v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8]);
    let e = t2.transpose() * f * t1;
    let svd = e.svd(true, true);
    let (u, v_t) = (svd.u?, svd.v_t?);
    Some(u * Matrix3::from_diagonal(&Vector3::new(1.0, 1.0, 0.0)) * v_t)
}

/// The four `(R, t)` (unit `t`) of essential matrix `e`, `x_b = R x_a + t`.
fn decompose(e: &Matrix3<f64>) -> [(Matrix3<f64>, Vector3<f64>); 4] {
    let svd = e.svd(true, true);
    let mut u = svd.u.unwrap_or_else(Matrix3::identity);
    let mut v_t = svd.v_t.unwrap_or_else(Matrix3::identity);
    if u.determinant() < 0.0 {
        u = -u;
    }
    if v_t.determinant() < 0.0 {
        v_t = -v_t;
    }
    let w = Matrix3::new(0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0);
    let r1 = u * w * v_t;
    let r2 = u * w.transpose() * v_t;
    let t: Vector3<f64> = u.column(2).into();
    [(r1, t), (r1, -t), (r2, t), (r2, -t)]
}

/// Correspondence `c` triangulated in camera a's frame for `x_b = R x_a + t`; `None` when it
/// lands behind either camera.
fn two_view(r: &Matrix3<f64>, t: &Vector3<f64>, (x1, x2): &Correspondence) -> Option<Point3<f64>> {
    let da = Vector3::new(x1.x, x1.y, 1.0).normalize();
    let ob = Point3::from(-(r.transpose() * t));
    let db = (r.transpose() * Vector3::new(x2.x, x2.y, 1.0)).normalize();
    let p = triangulate_rays([(Point3::origin(), da), (ob, db)])?;
    (p.z > 0.0 && (r * p.coords + t).z > 0.0).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_eight_point_essential_matrix_recovers_a_relative_pose() {
        let r = UnitQuaternion::from_euler_angles(0.1, -0.4, 0.2);
        let t = Vector3::new(-1.0, 0.2, 0.3).normalize();
        let mut rng = SplitMix::new(3);
        let corr: Vec<_> = (0..40)
            .map(|_| {
                let p = Vector3::new(
                    rng.uniform() * 2.0 - 1.0,
                    rng.uniform() * 2.0 - 1.0,
                    2.0 + rng.uniform() * 3.0,
                );
                let q = r * p + t;
                (p.xy() / p.z, q.xy() / q.z)
            })
            .collect();
        let e = eight_point(&corr).unwrap();
        let rm = r.to_rotation_matrix().into_inner();
        let (gr, gt) = decompose(&e)
            .into_iter()
            .max_by_key(|(gr, gt)| {
                corr.iter()
                    .filter(|c| two_view(gr, gt, c).is_some())
                    .count()
            })
            .unwrap();
        assert!((gr - rm).norm() < 1e-9);
        assert!((gt - t).norm() < 1e-9);
    }
}
