# espion-viewer

The tracking pipeline of `espion-server`, run inside the window's process (no IPC). It talks
to the boards live, to a simulated rig it starts itself, or replays a recording. The window is
a dark console (IBM Plex Sans and Mono, vendored under `assets/fonts/` with their OFL licence):
amber for markers and the main action, one cool colour and number per camera ("Cam 1", "Cam
2", … in MAC order, with the MAC beside it), and green, amber and red only for health.

- **Top bar**: the source (live, simulation, or the recording with its transport: to the
  start, step back, play or pause, step, the position bar with the time and frame set, speed
  0.25× to 4×, loop), the rig's health in one line (click it for the health panel), markers,
  frame sets per second and latency, the activity log (with its unread count) and the two
  panel switches. In a narrow window one side panel shows at a time.
- **3D view** of the room (from the rig's cameras, else 4 × 4 × 2.5 m): the floor grid and
  axes, a frustum and numbered badge per calibrated camera (dashed and ringed in its status
  colour when it needs attention), the markers with their IDs (an outline while not seen for
  a moment) and their trails over the last second; hovering a marker shows its position,
  its trail and, in a simulation, the distance to the nearest true marker. Drag turns it, the
  secondary button pans, the wheel zooms, a double click (or the frame button) shows the
  whole room; the layers button switches IDs, trails, truth and the legend (which folds to
  its title, and starts folded in a small view).
- **A panel per camera** under it, shaped like its sensor: its live picture with its frame rate,
  bandwidth and lost pictures, its blobs with their IDs, ambient spots as crosses, the tracked markers reprojected with a line to their blob, and during a
  wand session the coverage heat map. Hovering a blob or marker names it; the expand button
  or a double click shows one camera alone. The split between 3D and cameras is draggable;
  without a calibration the cameras start with most of the height. Under the panels, for live
  boards: **Video** turns the pictures on or off, **Room light** exposes the cameras for the
  room and brightens dark pictures on screen (off: the markers' exposure, which leaves the room
  black). A board without a locked clock still shows its picture and blobs, but nothing of it
  is triangulated. **LEDs** turns the cameras' IR LEDs on or off: on at first, off when the viewer
  closes, and shown only when a board has some. A replay shows the pictures its recording has.
- **Health panel** (right): one row per camera with its status (healthy, uncalibrated,
  knocked, drifting, off calibration, clock not locked, LEDs off, dark, silent…) and in its details
  the link, clock, chip temperature, LEDs, frames, ambient spots, latency and calibration figures, with what to do
  ("Clear the knock" once a knocked camera is put back); the frame sets of the last 10 s;
  the capture-to-ready latency.
- **Session panel** (left):
  - Recordings (live): the takes worth keeping, so that the detection, the calibration and
    whatever comes later can be worked on without the cameras
    ([takes](../espion-server/README.md#takes)): the wand calibration, a second wand session
    (never calibrated from), the wand in exact pixels, the empty room (stops by itself). A take
    sets the cameras up itself (LEDs, the markers' exposure, its pictures), waits until they are
    steady, and gives the window's switches back when it ends; the wand's one starts the
    calibration with it, whose result is saved beside it when applied. Each finished take says
    how whole it is. Closing the window ends the take under way properly.
  - Calibration, in four steps: capture the wand (each camera's coverage against what is
    enough, the wand lying still on the floor), solve (or "Solve anyway…" before the
    session is ready), apply to tracking, save the rig (to the field's path; an existing
    file is only overwritten after a confirmation). With a calibration: "Refine camera
    positions" once the markers have been at enough places.
  - Simulation (with `--sim`): bump a camera, put the cameras back, wave the wand again,
    fail the reference clock for a set outage.
  - Ground truth (with `--sim`, or `--replay` with `--truth`): the true markers and cameras
    in 3D, and the live scores since the rig was last set (error, misses, ghosts, ID
    switches, `espion_server::score`).
- **Activity log**: every event of the session (solves, applies, saves, clock changes,
  knocks), the newest also as a short notice under the 3D view's buttons.

Keys: Space plays or pauses a replay, ← and → step it, Home goes to its start, R frames the
3D view, Escape closes a popover or leaves a focused control; Tab moves through the controls
with a visible focus ring. Every control, camera, marker, blob, panel and health figure has
its own accessible label, so the egui MCP tools find them by text.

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
| `--wand FILE` | The wand's measured size (TOML, [hardware/wand](../../hardware/wand/README.md)); default: the 40 cm wand. Not with `--sim`, which waves that one |
| `--boards ADDR,…` | The boards; default: discovery on the link-local networks (`espion_server::link::find::discover`) |
| `--sim [SCENARIO]` | Starts the simulated rig (`espion_sim::sim::live::LiveSim`) on `[::1]` (free ports) and tracks its boards |
| `--takes FOLDER` | Where the takes go, a folder each (default: `espion-recordings` in the home folder) |
| `--record FILE` | Records the whole live (or simulated) session into one file, in place of takes |
| `--replay FILE` | Replays a recording in real time, with the transport in the top bar (above the 3D view in a narrow window) |
| `--truth FILE` | The replay's truth sidecar (`.estruth`), for the overlay and the scores |
| `--paused` | Starts the replay paused, on its first frame set with every camera in it |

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
  the calibration and the truth, the events, and the view it hands the window under a mutex.
- `stepper.rs`: a recording fed to the pipeline up to a time or one frame at a time, exactly
  as `espion_server::replay::replay` feeds it.
- `takes.rs`: the takes on the pipeline's thread; `recordings.rs`: their card.
- `calib.rs`: the wand session (`espion_server::calibrate::Calibrator`, solved on its own
  thread), the solution, saving, `Upkeep`.
- `truth.rs`: the truth (from `LiveSim` or a truth file), its frame, the scores.
- `orbit.rs`: the 3D view's orbit camera and CPU projection.
- `theme.rs` (colours, fonts, egui style), `widgets.rs` (the painted controls: buttons,
  toggles, segmented choices, pills, badges, meters, the position bar, cards, the focus
  ring), `fmt.rs` (numbers, times and percentages as the window writes them), `ident.rs`
  (camera numbers, names and statuses), `history.rs` (rates over the last seconds).
- `scene3d.rs`, `cameras2d.rs`, `health.rs`, `session.rs`: the views; `app.rs`: the window.

Tests (`cargo test -p espion-viewer`): the projection and orbit (the target centred, axes and
scale, nothing behind the eye, segments cut at the near plane, pan, rotate, zoom limits, the
whole room in the default view); stepping a recording frame by frame and in time gives exactly
`replay`'s frames and figures; a take under way is finished when the window closes; the truth goes into the frame the rig fits; the room's extent.

## Verified by driving it

2026-12-01, release build with `--features inspection`, run with `egui-headless` and driven
with the egui MCP tools:

- `-s 1280x720 … --sim --rig-out rig.toml`: Tab moves a visible focus ring through the top
  bar and the session panel; "Start wand session", left to run for 100 s (11,729 wand
  frames), every camera covered (97.5–100 %) and the wand still on the floor; "Solve" in
  0.9 s, reprojection error 0.064 px, 2,500 frames used, floor and axes from the floor wand,
  the session panel keeping its width; "Apply calibration" (the
  health summary turns to "All cameras healthy", 4 markers tracked on the floor); "Save
  rig" wrote the file and the step shows "Saved just now"; "Bump" on Cam 3 (red frustum,
  panel and health row, "1 camera needs attention"), then "Clear the knock" (healthy again).
- `-s 1000x650 … --replay free.esrec --truth free.estruth --rig true-rig.toml --paused`
  (written by `espion-sim record`): the transport in its own strip above the 3D view, the
  legend folded, the first frame set with all 10 markers; → steps one frame set, Space plays
  and pauses, trails stay while paused.

Rendering there is software: frame rates and frame times measured headless say nothing about
the real display.
