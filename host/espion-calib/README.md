# espion-calib

The camera model the host crates share and the rig's calibration: the intrinsics of every
camera and the rig's extrinsics, solved from a T wand waved through the room with no prior
pose, then kept up while tracking. Host only.

## Modules

| Module | What |
|---|---|
| `camera`, `file`, `wand` | The camera model (pinhole + Brown-Conrady), the TOML calibration file keyed by MAC, the wand's geometry (the 40 cm wand built in, another from a TOML file with its measured size) |
| `session` | A wand session's input (`CameraSetup`: MAC, nominal intrinsics, gravity in camera axes; cameras may join as their boards appear; per camera and frame `k`, the blobs as `Spot`s; dark frames, whose blobs are ambient spots left out from then on), the labelled wand views it keeps (not those with a marker within 2 px of the window's edge, its spot cut), and `Session::solve`: selection, first estimate, bundle adjustment, world frame, warnings |
| `wand2d` | `WandFinder`: the wand in one camera's blobs of one frame, labelled `LONG`, `ORIGIN`, `SHORT`, `SIDE`; ambiguous frames rejected; the board's blob IDs keep the labels from frame to frame |
| `init` | The first estimate with no prior: per camera pair, the essential matrix (normalised 8-point in RANSAC), its decomposition with the cheirality check, the scale from the wand's lengths; poses chained over the maximum spanning tree of the pair graph (weights: inliers); per-frame wand poses fitted to the triangulated markers |
| `select` | At most K frames (2500 by default), spread over each camera's image grid and over the wand's looks in it (bar direction, which side SIDE is on, bar length) |
| `ba` | The bundle adjustment: per camera fx, fy, cx, cy, k1, k2, k3, p1, p2 and pose, per frame the wand's 6-DoF pose; Huber loss; any intrinsic can be held (`Fixed`: focal, fy = fx, principal point, k1, k2, k3, p1 and p2); camera 0's pose held (gauge) |
| `coverage` | Per camera, the image cells the wand has visited and the reprojection RMS of the frames since the last solve, updated as frames come |
| `world` | Up from the floor wand's plane, checked against the cameras' gravity (rotated by their solved orientations, averaged), which also says which side is up (`WorldOptions::up_from_gravity` takes up from gravity instead); the floor wand found as the wand still (within 5 mm) for 1 s, the lowest such spell; origin at its `ORIGIN` marker lowered by the sphere's radius, +x towards `SHORT`, +y towards `SIDE` |
| `refine` | Online refinement of the extrinsics from ordinary tracked markers (sightings of 3D points), intrinsics fixed; the cameras' mean centre, spread and mean orientation put back afterwards, so repeated refinements cannot drift. Refused (`RefineError`, the rig kept) unless the points support it: 30 distinct places or more (3 cm clusters), not in a plane (thinnest spread 5 cm or more), every camera seeing 10 of them in 4 of the 16 cells of its image; the fit leaves one place in five out and must lower their reprojection RMS by 2 %; no camera may move more than 10 cm or turn more than 3° |
| `drift` | Per camera an EWMA of the squared reprojection error against the baseline after calibration; flag at 2× the baseline or above 0.3 px, and at once on a bump-counter change |
| `geom` | Rotation vectors, triangulation of rays, rigid and similarity fits, SplitMix64 |

The solve, in order (`session::solve`):

1. `select` keeps K frames that show the wand in two cameras or more.
2. `init` at three focal lengths, the nominal one × 0.8, 1 and 1.25 (the lens's FOV reading
   was unknown); the one with the smallest median reprojection error starts the adjustment.
3. `ba`: a coarse pass (fy = fx, no k3, p1, p2, Huber 4 px), the full model (Huber 1 px),
   views beyond 6 robust σ (at least 0.3 px) dropped, then the final pass with Huber at 3 σ.
4. `world`: the world frame; the rig stays in camera 0's frame if the wand never lay still
   (a `NoFloor` warning). Gravity more than 1° off the floor's normal gives a
   `GravityDisagrees` warning: an accelerometer misread, or a floor that is not level.

Every intrinsic is free by default, k3 included: holding k3 at 0 suits a lens of two radial
terms, as the measured one, but the simulated lenses carry k3 up to ±0.02, whose whole effect
(up to 1.5 px in the corners) then lands in the other terms: 0.3–1.0 px of distortion error
against espion-sim. Free, k3 needs the wand in the images' corners.

## Measured

Tolerances (the plan): f 0.1 %, principal point 0.5 px, distortion 0.1 px, camera position
2 mm, orientation 0.05°, scale 0.1 %; blob noise σ 0.05 px. "Distortion" compares the two
distortions of the same undistorted point through the true pinhole, on an 8 px grid of the
window: where the wand went (the 16 × 10 coverage cells it visited), and over the whole
window, where the cells it never visited are extrapolated. "Whole mapping" compares the solved
and true pixel of the same normalized point, so it also carries the focal and principal point
errors. Positions after the best rigid alignment of the camera centres on the truth, and in
the world frame (no alignment: the world frame's own error included).

`cargo test -p espion-calib` (dev profile, espion-calib and nalgebra at opt-level 3) runs in
about 30 s, espion-sim's runs included.

### Against espion-sim (`tests/sim_wand.rs`)

The simulated boards' datagrams decoded as the host receives them (`FrameBlobs` in 1/256 px,
`State` with MAC and gravity), unlocked frames left out, dark frames used for the ambient
spots. The default rig (4 corner cameras, one on the floor), 640 × 400, the true lenses the
nominal one perturbed (f ± 3 %, principal point ± 8 px full resolution, k1 ± 0.01, k2 ± 0.02,
k3 ± 0.02, p1, p2 ± 5e-4), poses ± 2 cm / 1°, accelerometers misaligned by σ 0.5°. The wand
session: waving, 2 s laid down, 4 s still. Worst camera of five:

| Quantity | 100 s waving, f ×1.2 (seed 3) | 100 s, f ÷1.2, faults (seed 4) | 40 s, nominal f (seed 5) |
|---|---|---|---|
| Focal length | 0.0085 % | 0.0046 % | 0.0137 % |
| Principal point | 0.103 px | 0.098 px | 0.090 px |
| Distortion where the wand went | 0.093 px | 0.066 px | 0.094 px |
| Distortion over the window | 0.099 px | 0.079 px | 0.292 px |
| Position, aligned / world frame | 0.14 / 0.16 mm | 0.10 / 0.38 mm | 0.12 / 0.33 mm |
| Orientation, aligned / world frame | 0.0124° / 0.0120° | 0.0116° / 0.0151° | 0.0094° / 0.0125° |
| Scale | 0.0021 % | 0.0002 % | 0.0025 % |
| Coverage per camera | 84–97 % | 84–96 % | 54–85 % |
| Views dropped as outliers | 4 | 9 | 0 |
| Gravity against the floor | 0.15° | 0.11° | 0.29° |

Faults: 2 static and 2 flickering ambient spots per camera, a dark frame every 30, 2 % of the
datagrams lost and 2 % late. Before the dark frames' ambient spots were left out of the wand
search, an ambient spot standing in for a hidden SIDE marker cost 900 views as outliers and
1.6 px of distortion in the floor camera; after, 9 views.

The tolerances hold where the wand went. Over the whole window they hold once the wand has
covered the images (about 85 % of the cells and more): with the plan's 40 s of waving the
simulated script leaves the floor camera's image half covered, and its corners are 0.3 px off.
Over seeds 3–6 with 100 s of waving, the worst distortion over the window was 0.06–0.10 px. The
live coverage figure is what tells the operator to go on waving.

### Wand size

Measured with a changed copy of the synthetic rig below, not by a test here: three cameras 60° apart at the same distance from
the middle, 100 s of waving and 2 s in each corner of each image, 16 mm balls placed σ 0.1 mm off their told places, blob noise
0.05 px, nominal f. The worst camera's position after the best rigid alignment, median of 9 seeds:

| Bar, SIDE | 2 m | 2.5 m | 3 m |
|---|---|---|---|
| 100, 75 mm | 0.82 mm | 0.95 mm | 1.43 mm |
| 150, 112 mm | 0.52 mm | 0.53 mm | 0.91 mm |
| 180, 135 mm | 0.37 mm | 0.37 mm | 0.43 mm |
| 200, 135 mm | 0.29 mm | 0.34 mm | 0.50 mm |
| 240, 135 mm ([the printed wand](../../hardware/wand/README.md)) | 0.25 mm | 0.35 mm | 0.43 mm |
| 240, 180 mm | 0.25 mm | 0.38 mm | 0.43 mm |

- The balls' places cost more than the blob noise: twice the noise changes little, and the error falls as the bar grows. Hence the
  file with the wand's measured size.
- The T's proportions hardly count. Neither does the fourth ball, for accuracy (Cramér-Rao bound, a triangle against the T):
  it is there to recognise the wand in one image.
- With 0.1 px of noise a wand of 240 mm at rest 3 m away reads up to 4 mm off in single frames, so the floor search allows 5 mm
  (`WorldOptions::still_m`, `tests/floor.rs`); with 2 mm it found the floor in 2 runs of 9.

### Synthetic rig (`tests/solve.rs`)

The same rig built in the tests with `Camera` (true k3 = 0), a stray blob in 2 % of the camera
frames, markers closer than 3 px lost. The session: 120 s of waving through the room, 40 s
over the floor camera, two seconds at each image edge and corner of each camera, 2 s on the
floor; every 4th frame of 120 Hz. Worst camera of five:

| Quantity | Tolerance | ×1.2 (seed 7) | ÷1.2 (seed 11) |
|---|---|---|---|
| Focal length | 0.1 % | 0.0067 % | 0.0103 % |
| Principal point | 0.5 px | 0.047 px | 0.063 px |
| Distortion where the wand went | 0.1 px | 0.041 px | 0.077 px |
| Distortion over the window | — | 0.065 px | 0.131 px |
| Whole intrinsic mapping | — | 0.103 px | 0.170 px |
| Position (aligned) | 2 mm | 0.13 mm | 0.10 mm |
| Orientation | 0.05° | 0.0072° | 0.0080° |
| Scale | 0.1 % | 0.0020 % | 0.0003 % |
| Triangulation RMS, recovered vs true rig | +10 % | +2.3 % | +1.2 % |
| Focal scale the sweep kept | — | ×0.8 | ×1.25 |
| Final reprojection RMS | — | 0.063 px | 0.063 px |
| Solve time (dev, opt-level 3) | — | 1.8 s | 3.5 s |

Triangulation: 2000 random points in the volume seen by three cameras or more, σ 0.05 px. The
÷1.2 run's 0.131 px over the window is the floor camera's top right corner, which the wand's
markers never reached whole.

Without the focal sweep (nominal × 1 only), the first estimate's median error is 7–13 px
instead of 2–3 px, and the bundle adjustment still converged at ±20 % and even at ×1.5; at
×0.6 the distortion ended 0.3 px off. The sweep stays: it costs two more first estimates
(about 0.3 s).

### World frame (`tests/solve.rs`, `tests/sim_wand.rs`)

| Up from | Origin | Up | Heading |
|---|---|---|---|
| The floor wand's plane (default) | 0.07 / 0.10 mm | 0.0035° / 0.0058° | 0.002° / 0.006° |
| Gravity (5 boards, misaligned σ 0.5°; `up_from_gravity`) | 0.07 / 0.11 mm | 0.13° / 0.21° | 0.002° / 0.006° |

Gravity against the floor: 0.11–0.29° reported over the synthetic and simulated runs, below
the 1° warning.

### Wand search and the board's IDs (`tests/wand2d.rs`)

60 s of waving, stray blobs in half the camera frames, 6633 camera frames with all four
markers imaged:

| | Found | Mislabelled | Ambiguous |
|---|---|---|---|
| With the IDs | 5477 | 31 | 0 |
| Without | 5357 | 31 | 120 |
| With, nominal f ×1.2 | 5442 | 32 | 0 |
| With, nominal f ÷1.2 | 5369 | 22 | 0 |

The IDs settle every frame a stray blob makes ambiguous. Mislabelled frames stay rare
(0.6 %, with or without IDs); in the solves above the bundle adjustment drops 3–13 views of
2500 frames as outliers.

### Online upkeep (`tests/online.rs`)

- Refinement: two cameras moved (3.2 mm and 0.1°, 2 mm and 0.05°), 2000 tracked markers:
  worst camera 1.7 mm / 0.11° before, 0.05 mm / 0.002° after; held-out reprojection RMS
  0.63 → 0.061 px. Two more rounds on a rig already right are refused (no gain on the held-out
  points, 0.060 → 0.060 px) and leave it as it was. The mean camera centre moves by < 1e-14 m
  and the spread by < 3e-15.
- Refusals, a camera knocked by 1° and 5 mm: the wand lying still on the floor (4 places over
  3000 frames) → too few places; 200 markers on the floor → a plane (16 mm thin); 300 markers
  in one corner of the room → camera 0 sees them in 2 of 16 cells. The rig is unchanged each
  time. 2000 markers through the volume: refined, held-out RMS 3.76 → 0.061 px, worst camera
  0.05 mm / 0.001°.
- Drift, with leave-one-out errors (each camera's pixel against the marker triangulated by the
  others): baselines 0.10–0.12 px. A camera turned by 0.05° is flagged after 10 frames (0.08 s
  at 120 Hz), 0.02° after 52 frames (0.43 s); ten seconds unmoved, no flag. The points a moved
  camera skews raise the others' errors too: at 0.05° two other cameras cross 2× their
  baseline. The moved camera has the largest ratio to its baseline (4.4 against ≤ 2.9), and
  the refinement on the same markers turns it by 0.052° and the others by ≤ 0.005°.
- A bump-counter change flags its camera at once.

## Solver choice

The same bundle adjustment on four solvers: the 5-camera rig above, 1000, 3000 and 5000 wand
frames (3750, 11 233, 18 770 views), every intrinsic but k3 free, camera 0 held, Huber 1 px,
started from the truth perturbed (f +1 %, principal point 2 px, k1 +0.01, k2 −0.02, camera
poses 1 cm / 0.3°, wand poses 5 mm / 0.5°). Release build, 24 threads available, one run each
(a throwaway crate under `/tmp`, not kept).

| Solver | Jacobians | Linear solve | 1000 frames | 3000 frames | 5000 frames | CPU at 5000 | Peak RSS at 5000 |
|---|---|---|---|---|---|---|---|
| Ours (`ba`) | analytic | Schur complement of the wand poses, dense 75 × 75 Cholesky | 0.038 s, 7 it. | 0.108 s, 7 it. | 0.186 s, 7 it. | 0.5 s (1 thread) | 45 MB |
| apex-solver 1.6.0 | analytic (hand-written factor) | explicit sparse Schur | 0.165 s, 9 it. | 0.539 s, 9 it. | 1.142 s, 9 it. | 4.6 s | 441 MB |
| apex-solver 1.6.0 | same | sparse Cholesky | 0.178 s | 0.669 s | 1.299 s | 4.7 s | 499 MB |
| tiny-solver 0.19.0 | automatic (num-dual) | sparse Cholesky (faer) | 0.370 s, 6 it. | 1.152 s, 6 it. | 2.122 s, 6 it. | 10.6 s | 376 MB |
| factrs 0.3.0 | automatic (forward mode) | sparse Cholesky (faer) | 0.442 s | 1.355 s | 2.427 s | 3.9 s | 328 MB |

All four reach the same minimum to the printed digits (3000 frames: RMS 0.0633 px, worst f
0.0063 %, principal point 0.054 px, position 0.46 mm without alignment, orientation 0.008°).

| | Ours | apex-solver | tiny-solver | factrs |
|---|---|---|---|---|
| Licence | the repo's | Apache-2.0 only | MIT OR Apache-2.0 | MIT |
| Crates pulled in (normal deps) | none new | 232 (rayon, chrono, tracing-subscriber, `image` and its codecs through apex-io) | 118 | 128 |
| nalgebra | 0.35 (ours) | 0.35 | 0.34 (a second copy) | 0.34 (a second copy) |
| unsafe | none | forbidden in the crate; faer underneath | none in the crate; faer underneath | none in the crate; faer underneath |
| Maintenance (crates.io, 2026-12-01) | — | 11 releases, last 2026-11-06 | 39 releases, last 2026-11-17 | 3 releases, last 2026-03-20 |
| Holding parameters | per parameter | per coordinate | per coordinate, not on a manifold variable | none: a tight prior on the gauge camera |

**Pick: our own Levenberg-Marquardt** (`ba`). The problem's shape is fixed and small: five
cameras of 15 parameters, every residual touches one camera and one wand pose, so the Schur
complement leaves a dense 75 × 75 system and 6 × 6 blocks, which nalgebra's fixed-size
matrices handle without allocation per residual. It is 5–12 times faster than the
fastest crate on one thread against many, uses a tenth of the memory, adds no dependency, and
its Jacobians are analytic and checked against finite differences (`ba` unit test). The
crates are general factor graphs whose sparse machinery this problem doesn't need; apex-solver
is the closest (a Schur path, analytic factors) but brings 232 crates and an Apache-only
licence. The same code is reused by `refine` (6 per camera, 3 per point).

## Open points

- The distortion over the whole window needs the wand in the images' corners: the simulated
  wand script covers them in about 100 s of waving, not in the plan's 40 s.
