//! The bundle adjustment: one lens, one screen (its slight curvature) and one camera pose per
//! frame, fitted to all frames together by Levenberg-Marquardt.
//! The poses are eliminated (Schur complement), so the time grows with the number of frames only
//! linearly.
//!
//! Lengths are in halves of the screen's width ([`crate::board::Board::corner`]): neither the
//! screen's size nor the distances matter for a lens.

use nalgebra::{
    Isometry3, Matrix3, Matrix6, Rotation3, SMatrix, SVector, SymmetricEigen, Translation3,
    UnitQuaternion, Vector2, Vector3, Vector6,
};

use crate::lens::{Lens, MAX_TERMS, PARAMS, by_point};

/// Terms of the screen's shape.
const SHAPE: usize = 8;
/// Parameters all frames share: the lens, the shape.
const SHARED: usize = PARAMS + SHAPE;
/// The screen's cover (glass or acrylic): its refractive index and its thickness, 0.5 mm on a
/// laptop. Not fitted: its effect is under 0.1 px, and a lens that distorts in a way the model
/// does not follow drives a fitted thickness far below zero.
const INDEX: f64 = 1.5;
const COVER: f64 = 0.0026;
/// Noise of a corner, pixels: what the priors are weighed against.
const NOISE: f64 = 0.15;
/// Residuals beyond this count linearly, pixels.
const HUBER: f64 = 0.4;
/// Corners further off than this after a fit are left out of the next, pixels.
const OUTLIER: f64 = 1.5;
/// How far the parameters may be from their start before the frames must say so (one standard
/// deviation): p1, p2, a radial term at the picture's corner, the shape. They only
/// matter while the frames are few. 0.01 is about 2 mm on a laptop's screen.
const PRIOR_TANGENTIAL: f64 = 0.003;
const PRIOR_RADIAL: f64 = 0.5;
const PRIOR_SHAPE: f64 = 0.01;
/// r² near the picture's corner.
const CORNER_R2: f64 = 0.6;

/// A corner seen: where on the screen, where in the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sight {
    pub screen: Vector2<f64>,
    pub pixel: Vector2<f64>,
}

/// The screen: how far it is from a flat sheet of light.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Screen {
    /// Its height (away from the viewer) over x², xy, y², x³, x²y, xy², y³, (x² + y²)².
    pub shape: [f64; SHAPE],
}

fn shape_terms(p: Vector2<f64>) -> [f64; SHAPE] {
    let (x, y) = (p.x, p.y);
    let (xx, yy) = (x * x, y * y);
    let rr = xx + yy;
    [xx, x * y, yy, xx * x, xx * y, x * yy, yy * y, rr * rr]
}

impl Screen {
    /// Where screen point `p` seems to be from `eye`, both in the screen's axes (z away from the
    /// viewer).
    pub(crate) fn point(&self, p: Vector2<f64>, eye: &Vector3<f64>) -> Vector3<f64> {
        let z: f64 = shape_terms(p)
            .iter()
            .zip(self.shape)
            .map(|(t, s)| t * s)
            .sum();
        let to = eye.xy() - p;
        let (across, away) = (to.norm(), (eye.z - z).abs());
        if across < 1e-12 {
            return p.push(z);
        }
        // The light leaves the pixel steeper than it leaves the cover: seen from outside, the
        // pixel seems further from the point under the eye.
        let inside = across / across.hypot(away) / INDEX;
        let shift = COVER * (inside / (1.0 - inside * inside).sqrt() - across / away);
        (p + to / across * shift).push(z)
    }
}

/// What a fit gives.
#[derive(Debug, Clone, PartialEq)]
pub struct Fit {
    pub lens: Lens,
    pub screen: Screen,
    /// Per frame, the camera's pose: camera from screen.
    pub poses: Vec<Isometry3<f64>>,
    /// Root of the mean squared distance between corners and where the fit puts them, pixels,
    /// outliers left out.
    pub rms: f64,
}

/// `pose` turned by `step`'s first half (about the camera) and moved by its second.
fn moved(pose: &Isometry3<f64>, step: &Vector6<f64>) -> Isometry3<f64> {
    let turn = Rotation3::new(step.fixed_rows::<3>(0).into_owned());
    Isometry3::from_parts(
        Translation3::from(pose.translation.vector + step.fixed_rows::<3>(3)),
        UnitQuaternion::from_rotation_matrix(&turn) * pose.rotation,
    )
}

fn eye(pose: &Isometry3<f64>) -> Vector3<f64> {
    -(pose.rotation.inverse() * pose.translation.vector)
}

/// The pixel of screen point `p`; `None` behind the camera.
pub fn project(
    lens: &Lens,
    screen: &Screen,
    pose: &Isometry3<f64>,
    p: Vector2<f64>,
) -> Option<Vector2<f64>> {
    let q = pose.rotation * screen.point(p, &eye(pose)) + pose.translation.vector;
    (q.z > 1e-6).then(|| lens.pixel(q.xy() / q.z))
}

/// Weight and cost of a residual of length `r`.
fn huber(r: f64) -> (f64, f64) {
    if r <= HUBER {
        (1.0, r * r)
    } else {
        (HUBER / r, HUBER * (2.0 * r - HUBER))
    }
}

fn frame_cost(lens: &Lens, screen: &Screen, pose: &Isometry3<f64>, sights: &[Sight]) -> f64 {
    let e = eye(pose);
    let turn = pose.rotation.to_rotation_matrix();
    sights
        .iter()
        .map(|s| {
            let q = turn * screen.point(s.screen, &e) + pose.translation.vector;
            if q.z <= 1e-6 {
                return 1e6;
            }
            huber((lens.pixel(q.xy() / q.z) - s.pixel).norm()).1
        })
        .sum()
}

type Wide = SMatrix<f64, SHARED, 6>;

/// The normal equations of one frame.
struct Normal {
    shared: SMatrix<f64, SHARED, SHARED>,
    shared_right: SVector<f64, SHARED>,
    wide: Wide,
    pose: Matrix6<f64>,
    pose_right: Vector6<f64>,
}

fn normal(lens: &Lens, screen: &Screen, pose: &Isometry3<f64>, sights: &[Sight]) -> Normal {
    let mut n = Normal {
        shared: SMatrix::zeros(),
        shared_right: SVector::zeros(),
        wide: Wide::zeros(),
        pose: Matrix6::zeros(),
        pose_right: Vector6::zeros(),
    };
    let e = eye(pose);
    let turn = pose.rotation.to_rotation_matrix();
    for s in sights {
        let turned = turn * screen.point(s.screen, &e);
        let q = turned + pose.translation.vector;
        if q.z <= 1e-6 {
            continue;
        }
        let (pixel, by_ray, by_lens) = lens.linear(q.xy() / q.z);
        let r = pixel - s.pixel;
        let weight = huber(r.norm()).0;
        let by_q = by_ray * by_point(&q);
        let mut a = SMatrix::<f64, 2, SHARED>::zeros();
        a.fixed_columns_mut::<PARAMS>(0).copy_from(&by_lens);
        let by_height = by_q * turn.matrix().column(2);
        for (i, t) in shape_terms(s.screen).into_iter().enumerate() {
            a.set_column(PARAMS + i, &(by_height * t));
        }
        let mut b = SMatrix::<f64, 2, 6>::zeros();
        b.fixed_columns_mut::<3>(0)
            .copy_from(&(by_q * -turned.cross_matrix()));
        b.fixed_columns_mut::<3>(3).copy_from(&by_q);
        let (wa, wb) = (a.transpose() * weight, b.transpose() * weight);
        n.shared += wa * a;
        n.shared_right += wa * r;
        n.wide += wa * b;
        n.pose += wb * b;
        n.pose_right += wb * r;
    }
    n
}

/// The pose of a frame with the lens and the screen known, from `start` or from the corners
/// alone, and the root mean square of its corners' residuals. `None` when no pose fits.
pub fn locate(
    lens: &Lens,
    screen: &Screen,
    sights: &[Sight],
    start: Option<Isometry3<f64>>,
) -> Option<(Isometry3<f64>, f64)> {
    let mut pose = match start {
        Some(p) => p,
        None => flat_pose(lens, sights)?,
    };
    let mut cost = frame_cost(lens, screen, &pose, sights);
    let mut damping = 1e-4;
    for _ in 0..30 {
        let n = normal(lens, screen, &pose, sights);
        let step = damped(&n.pose, damping).cholesky()?.solve(&-n.pose_right);
        let next = moved(&pose, &step);
        let c = frame_cost(lens, screen, &next, sights);
        if c < cost {
            let done = cost - c < 1e-7 * cost;
            (pose, cost, damping) = (next, c, damping * 0.1);
            if done {
                break;
            }
        } else {
            damping *= 10.0;
            if damping > 1e6 {
                break;
            }
        }
    }
    Some((pose, rms(lens, screen, &[pose], &[sights.to_vec()])))
}

fn damped<const N: usize>(a: &SMatrix<f64, N, N>, damping: f64) -> SMatrix<f64, N, N> {
    let mut a = *a;
    for i in 0..N {
        a[(i, i)] *= 1.0 + damping;
    }
    a
}

/// The pose of a flat screen without a cover, from the homography between it and the rays.
fn flat_pose(lens: &Lens, sights: &[Sight]) -> Option<Isometry3<f64>> {
    if sights.len() < 8 {
        return None;
    }
    let mut a = SMatrix::<f64, 9, 9>::zeros();
    for s in sights {
        let n = lens.normalized(s.pixel)?;
        let p = s.screen.push(1.0);
        for (axis, v) in [(0, n.x), (3, n.y)] {
            let mut row = SVector::<f64, 9>::zeros();
            row.fixed_rows_mut::<3>(axis).copy_from(&p);
            row.fixed_rows_mut::<3>(6).copy_from(&(-v * p));
            a += row * row.transpose();
        }
    }
    let eigen = SymmetricEigen::new(a);
    let h = eigen.eigenvectors.column(eigen.eigenvalues.imin());
    let mut h = Matrix3::from_row_slice(h.into_owned().as_slice());
    h /= (h.column(0).norm() * h.column(1).norm()).sqrt();
    if h[(2, 2)] < 0.0 {
        h = -h;
    }
    let (x, y) = (h.column(0).into_owned(), h.column(1).into_owned());
    let svd = Matrix3::from_columns(&[x, y, x.cross(&y)]).svd(true, true);
    let turn = svd.u? * svd.v_t?;
    Some(Isometry3::from_parts(
        Translation3::from(h.column(2).into_owned()),
        UnitQuaternion::from_rotation_matrix(&Rotation3::from_matrix_unchecked(turn)),
    ))
}

fn rms(lens: &Lens, screen: &Screen, poses: &[Isometry3<f64>], frames: &[Vec<Sight>]) -> f64 {
    let (mut sum, mut n) = (0.0, 0usize);
    for (pose, sights) in poses.iter().zip(frames) {
        for s in sights {
            if let Some(p) = project(lens, screen, pose, s.screen) {
                let e = (p - s.pixel).norm_squared();
                if e < OUTLIER * OUTLIER {
                    sum += e;
                    n += 1;
                }
            }
        }
    }
    (sum / n.max(1) as f64).sqrt()
}

/// Fits a lens of `terms` radial terms to `frames`, from `lens`, `screen` and, where known, the
/// frames' poses. `None` when a frame has no pose or the frames do not hold a lens.
pub fn fit(
    frames: &[Vec<Sight>],
    lens: &Lens,
    screen: &Screen,
    poses: Option<&[Isometry3<f64>]>,
    terms: usize,
) -> Option<Fit> {
    let mut lens = *lens;
    lens.k[terms..].fill(0.0);
    let poses = match poses {
        Some(p) => p.to_vec(),
        None => frames
            .iter()
            .map(|f| locate(&lens, screen, f, None).map(|p| p.0))
            .collect::<Option<_>>()?,
    };
    let first = adjust(frames, lens, *screen, poses, terms)?;
    // Once more without the corners that are off: a wrong corner pulls at a robust fit too.
    let kept: Vec<Vec<Sight>> = frames
        .iter()
        .zip(&first.poses)
        .map(|(f, pose)| {
            f.iter()
                .copied()
                .filter(|s| {
                    project(&first.lens, &first.screen, pose, s.screen)
                        .is_some_and(|p| (p - s.pixel).norm() < OUTLIER)
                })
                .collect()
        })
        .collect();
    if kept.iter().map(Vec::len).eq(frames.iter().map(Vec::len)) {
        return Some(first);
    }
    adjust(&kept, first.lens, first.screen, first.poses, terms)
}

/// The priors: their weight on each shared parameter. The lens's focal length and centre have
/// none, and terms not used are held.
fn priors(terms: usize) -> [Option<f64>; SHARED] {
    let weight = |sigma: f64| (NOISE / sigma).powi(2);
    std::array::from_fn(|i| match i {
        0..=3 => Some(0.0),
        4 | 5 => Some(weight(PRIOR_TANGENTIAL)),
        _ if i < PARAMS => {
            let t = i - 6;
            (t < terms).then(|| weight(PRIOR_RADIAL / CORNER_R2.powi(t as i32 + 1)))
        }
        _ => Some(weight(PRIOR_SHAPE)),
    })
}

fn adjust(
    frames: &[Vec<Sight>],
    mut lens: Lens,
    mut screen: Screen,
    mut poses: Vec<Isometry3<f64>>,
    terms: usize,
) -> Option<Fit> {
    debug_assert!(terms <= MAX_TERMS);
    let priors = priors(terms);
    let shared = |lens: &Lens, screen: &Screen| -> SVector<f64, SHARED> {
        let mut v = SVector::<f64, SHARED>::zeros();
        v.as_mut_slice()[..PARAMS].copy_from_slice(&lens.params());
        v.as_mut_slice()[PARAMS..].copy_from_slice(&screen.shape);
        v
    };
    let window = lens;
    let split = |v: &SVector<f64, SHARED>| -> (Lens, Screen) {
        let v = v.as_slice();
        let mut p = [0.0; PARAMS];
        p.copy_from_slice(&v[..PARAMS]);
        let mut shape = [0.0; SHAPE];
        shape.copy_from_slice(&v[PARAMS..]);
        (window.with_params(&p), Screen { shape })
    };
    let total =
        |v: &SVector<f64, SHARED>, lens: &Lens, screen: &Screen, poses: &[Isometry3<f64>]| {
            let held: f64 = (0..SHARED)
                .map(|i| priors[i].unwrap_or(0.0) * v[i] * v[i])
                .sum();
            held + poses
                .iter()
                .zip(frames)
                .map(|(p, f)| frame_cost(lens, screen, p, f))
                .sum::<f64>()
        };
    let mut at = shared(&lens, &screen);
    let mut cost = total(&at, &lens, &screen, &poses);
    let mut damping = 1e-3;
    for _ in 0..60 {
        let normals: Vec<Normal> = poses
            .iter()
            .zip(frames)
            .map(|(p, f)| normal(&lens, &screen, p, f))
            .collect();
        // The same linearisation with more damping until a step helps.
        let done = loop {
            let mut a = SMatrix::<f64, SHARED, SHARED>::zeros();
            let mut b = SVector::<f64, SHARED>::zeros();
            for n in &normals {
                a += n.shared;
                b += n.shared_right;
            }
            for i in 0..SHARED {
                if let Some(w) = priors[i] {
                    a[(i, i)] += w;
                    b[i] += w * at[i];
                }
            }
            a = damped(&a, damping);
            let mut inverses = Vec::with_capacity(normals.len());
            for n in &normals {
                let inverse = damped(&n.pose, damping).cholesky()?.inverse();
                let w = n.wide * inverse;
                a -= w * n.wide.transpose();
                b -= w * n.pose_right;
                inverses.push(inverse);
            }
            for i in 0..SHARED {
                if priors[i].is_none() {
                    a.fill_row(i, 0.0);
                    a.fill_column(i, 0.0);
                    a[(i, i)] = 1.0;
                    b[i] = 0.0;
                }
            }
            let step = scaled_solve(a, -b);
            let better = step.and_then(|step| {
                let next = at + step;
                let (l, s) = split(&next);
                let p: Vec<_> = normals
                    .iter()
                    .zip(&inverses)
                    .zip(&poses)
                    .map(|((n, inverse), pose)| {
                        let d = inverse * (-n.pose_right - n.wide.transpose() * step);
                        moved(pose, &d)
                    })
                    .collect();
                let c = total(&next, &l, &s, &p);
                (c < cost).then_some((next, l, s, p, c))
            });
            if let Some((next, l, s, p, c)) = better {
                let done = cost - c < 1e-6 * cost;
                (at, lens, screen, poses, cost) = (next, l, s, p, c);
                damping = (damping * 0.1).max(1e-9);
                break done;
            }
            damping *= 10.0;
            if damping > 1e6 {
                break true;
            }
        };
        if done {
            break;
        }
    }
    Some(Fit {
        rms: rms(&lens, &screen, &poses, frames),
        lens,
        screen,
        poses,
    })
}

/// Solves `a x = b` with the parameters brought to the same scale first: a focal length and the
/// fifth radial term are many powers of ten apart.
fn scaled_solve(
    mut a: SMatrix<f64, SHARED, SHARED>,
    mut b: SVector<f64, SHARED>,
) -> Option<SVector<f64, SHARED>> {
    let scale = SVector::<f64, SHARED>::from_fn(|i, _| 1.0 / a[(i, i)].max(1e-300).sqrt());
    for i in 0..SHARED {
        for j in 0..SHARED {
            a[(i, j)] *= scale[i] * scale[j];
        }
        b[i] *= scale[i];
    }
    Some(a.cholesky()?.solve(&b).component_mul(&scale))
}

/// The error of `lens` on frames it was not fitted to, pixels: each frame gets its own pose, and
/// what is left is the lens's.
pub fn error_on(lens: &Lens, screen: &Screen, frames: &[Vec<Sight>]) -> Option<f64> {
    let poses: Vec<_> = frames
        .iter()
        .map(|f| locate(lens, screen, f, None).map(|p| p.0))
        .collect::<Option<_>>()?;
    Some(rms(lens, screen, &poses, frames))
}
