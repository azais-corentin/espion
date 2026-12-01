# espion-viewer

The tracking pipeline of `espion-server`, run inside the window's process (no IPC). It talks
to the boards live, to a simulated rig it starts itself, or replays a recording, and shows:

- a **3D view** of the room (from the rig's cameras, else 4 × 4 × 2.5 m): the floor grid and
  world axes, a frustum per calibrated camera (coloured per camera, red when flagged), the
  markers with their IDs (an outline while coasting) and their trails over the last second.
  Drag turns it, the secondary button pans, the wheel zooms, a double click (or "Reset 3D
  view") goes back to the whole room.
- a **panel per camera**, shaped like its window: the blobs of its frame in the newest set with
  their board IDs, blobs masked as ambient light as grey crosses, the tracked markers
  reprojected through its calibration (yellow crosses) with a line to the blob each was
  triangulated from, and during a wand session the coverage heat map (the image cells the wand
  has visited). The title says when the board is uncalibrated, out of the set, dark or
  unlocked.
- the **health panel** (right): per board its MAC, address, its link's set-up (answering,
  being set up, ready, a refused change, another protocol version), whether it is calibrated
  and the upkeep's verdict (ok, drift, bumped, against the baseline), PTP port, offset and
  grandmaster, frames, lost and late shares, unlocked, dark and unsynced frames, the ambient
  spots learnt and the blobs masked, its transit above the smallest, its reprojection error,
  and the bump flag; the pipeline's frame sets (complete, incomplete, late, duplicated); the
  capture-to-close latency (p50, p95, max and a histogram).
- the **session panel** (left):
  - Calibration: start, stop or resume a wand session; per camera the wands found, the
    coverage, the stillness and (after a solve) the RMS; "Solve" once the images are covered
    and the wand lay still on the floor ("Solve now (not ready)" before); the report (frames
    used, RMS per camera, the world frame, warnings); "Apply calibration" (the pipeline takes
    the rig, the upkeep starts and the session ends); "Save rig" to the path in the field;
    "Refine extrinsics" (the upkeep's refinement, with a calibration).
  - Simulation (with `--sim`): "Bump camera N" per board and "Grandmaster failover" with
    its outage.
  - Ground truth (with `--sim`, or `--replay` with `--truth`): the true markers as grey
    crosses with their true IDs (`t` + the scorer's ID: free marker `i` is `i`, the wand's
    10 000 + its label) and the true cameras as thin outlines, drawn in the rig's world frame
    (the room's, or the floor wand's for a rig solved from a wand session: whichever the rig's
    cameras fit); the live scores since the rig was last set (RMS error, misses, ghosts, ID
    switches, `espion_server::score`).

Every control, camera, marker, blob, reprojection, panel and health figure has its own
accessible label, so the egui MCP tools find them by text.

## Run

From the repository root, in the dev shell:

```sh
cargo run -p espion-viewer --release -- --rig rig.toml                  # boards found on the link
cargo run -p espion-viewer --release -- --boards '[::1]:5009,[::1]:5010' --rig rig.toml
cargo run -p espion-viewer --release -- --sim                           # the simulated rig, uncalibrated
cargo run -p espion-viewer --release -- --sim --rig rig.toml            # the simulated rig's free markers
cargo run -p espion-viewer --release -- --sim scenario.toml             # a scenario of espion-sim
cargo run -p espion-viewer --release -- --replay s.esrec --truth s.estruth --rig rig.toml --paused
```

| Option | What |
|---|---|
| `--rig FILE` | The rig's calibration (TOML). Without it the boards are uncalibrated: shown, nothing triangulated |
| `--rig-out FILE` | Where "Save rig" writes (default: the `--rig` file, else `rig.toml`) |
| `--boards ADDR,…` | The boards; default: discovery on the link-local networks (`espion_server::link::find::discover`) |
| `--sim [SCENARIO]` | Starts the simulated rig (`espion_sim::sim::live::LiveSim`) on `[::1]` (free ports) and tracks its boards |
| `--record FILE` | Records every datagram of the live (or simulated) session |
| `--replay FILE` | Replays a recording in real time; "Play replay", "Pause replay" and "Step one frame" in the status bar |
| `--truth FILE` | The replay's truth sidecar (`.estruth`), for the overlay and the scores |
| `--paused` | Starts the replay paused |

`--sim` without a scenario runs the default rig (5 cameras, 640 × 400) with a dark frame every
30 and two static ambient spots per camera. Without `--rig` the scenario is the wand session
(`WandConfig::default()`: waved for 40 s, laid on the floor over 2 s, held still), and the wand
then stays on the floor: the simulation has no way to bring the free markers in after the wand
session, and the wand search wants the wand alone in the room, so that run has no free
markers. With `--rig`, the default free markers and no wand.

`--features inspection` and `EGUI_INSPECTION=1` let an agent drive the window (as
poc-viewer).

## Code

- `worker.rs`: the pipeline's thread (a `Session`, or a replay at the window's pace) feeding
  the calibration and the truth, and the view it hands the window under a mutex.
- `stepper.rs`: a recording fed to the pipeline up to a time or one frame at a time, exactly
  as `espion_server::replay::replay` feeds it.
- `calib.rs`: the wand session (`espion_server::calibrate::Calibrator`, solved on its own
  thread), the solution, `Upkeep`.
- `truth.rs`: the truth (from `LiveSim` or a truth file), its frame, the scores.
- `orbit.rs`: the 3D view's orbit camera and CPU projection; `scene3d.rs`, `cameras2d.rs`,
  `health.rs`, `session.rs`: the views; `app.rs`: the window.

Tests (`cargo test -p espion-viewer`): the projection and orbit (the target centred, axes and
scale, nothing behind the eye, segments cut at the near plane, pan, rotate, zoom limits, the
whole room in the default view); stepping a recording frame by frame and in time gives exactly
`replay`'s frames and figures; the truth goes into the frame the rig fits; the room's extent.

## Verified by driving it

2026-12-01, `egui-headless -s 1600x1000 -p 5721 target/debug/espion-viewer --sim --rig-out
/tmp/espion-viewer-shots/rig.toml` (debug build with `--features inspection`), driven with
the egui MCP tools; screenshots in `/tmp/espion-viewer-shots/`:

| Screenshot | What it shows |
|---|---|
| `01-wand-session.png` | "Start wand session" clicked at the start: per camera the wands found and the coverage growing, heat maps filling the panels, ambient spots as grey crosses, the true wand and true cameras in grey in 3D (nothing calibrated yet) |
| `02-ready.png` | After 43 s: every camera's coverage 98–100 %, the wand still on the floor: "Solve" |
| `03-solved.png` | The solution: 5010 frames, 2500 used, 3 views dropped, RMS 0.063 px (0.060–0.065 per camera), world from the floor wand, gravity 0.17° off |
| `04-applied.png` | "Apply calibration": the frustums coloured, the 4 wand markers tracked on the floor beside their true crosses, the truth drawn in the floor wand's frame; score 0.45 mm RMS, 0.16 % misses, no ghosts or ID switches; upkeep baselines learnt |
| `05-bumped.png` | "Bump camera 3": its frustum, panel and health entry turn red (bump counter and upkeep: bumped); its blobs no longer carry the markers (a dark frame, LEDs off, is on screen) |
| `06-failover.png`, `07-after-failover.png` | "Grandmaster failover" (3 s): the grandmaster board goes Listening, the others count unlocked frames and the markers drop out; 8 s later every board is locked to the new grandmaster (`…1701` instead of `…1700`) |
| `11-refine-refused.png` | Another run (port 5723), wand session, Solve, Apply, "Bump camera 3", then "Refine extrinsics": refused with "the markers were at 4 distinct places, 30 needed: move them through the volume"; the rig and the score (0.56 mm RMS, no ghosts) unchanged |
| `09-replay-stepped.png`, `10-replay-truth.png` | `--replay free.esrec --truth free.estruth --rig true-rig.toml --paused` (written by `espion-sim record --seconds 8`): three "Step one frame", then 5 s played: 10 markers with trails over their true crosses, score 0.29 mm RMS, 0.66 % misses, no ghosts or ID switches |

"Save rig" wrote the applied rig to `/tmp/espion-viewer-shots/rig.toml`. In the first run,
"Refine extrinsics" after the bump, with only the wand lying still on the floor to refine
against (4 places in one plane), moved cameras by up to 53 mm and 0.9° and the score went to
11.4 mm RMS with 75 % misses. Refinement now refuses points that do not constrain the
cameras (`host/espion-calib/README.md`) and keeps the rig, as the second run shows.

Rendering there is software: frame rates and frame times measured headless say nothing about
the real display.
