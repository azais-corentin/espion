# espion-server

The host's tracking pipeline, as a library (the viewer embeds it) and a command line. It finds
the camera boards, sets them up and keeps them sending over the camera stream of
`espion-proto` ([docs/protocol.md](../../docs/protocol.md)), groups their blobs by frame `k`
([docs/timing.md](../../docs/timing.md)), triangulates the markers with the rig's calibration
(`espion-calib`), tracks them in 3D, calibrates the rig with the T wand and keeps the
calibration up. Every datagram, the boards' pictures included, can be recorded and replayed
through the same code.

```mermaid
flowchart LR
  udp[UDP datagrams] --> pipeline
  rec[.esrec recording] --> pipeline
  subgraph pipeline[Pipeline]
    ingest[ingest: decode, MAC, loss, clock map, ambient mask] --> group[group by k]
    group --> recon[reconstruct: claim, discover, triangulate]
    recon --> track[track3d]
  end
  track --> out[TrackedFrame: points, markers, latency]
  out --> calibrate[calibrate: wand session, upkeep]
  out --> score[score against the simulation's truth]
```

## Command line

```sh
# Live: the boards found on the link-local networks (or --boards), markers tracked, recorded.
espion-server run --rig rig.toml [--boards ADDR,...] [--record session.esrec] [--seconds S]
# A recording through the same pipeline; scored when the simulation's truth is given.
espion-server replay session.esrec --rig rig.toml [--realtime] [--truth t.estruth [--world-from wand.estruth]]
# A wand session, live or recorded, solved into the rig's calibration.
# --wand: the wand's measured size, for another than the 40 cm one (hardware/wand).
espion-server calibrate [--boards ADDR,...] [--replay wand.esrec] [--wand wand-24cm.toml] --out rig.toml [--seconds S]
# A take: whether its pictures give the boards' blobs back, and its content as plain files.
espion-server check TAKE
# How well a wand take is seen and tracked, against the wand itself.
espion-server assess TAKE [--rig rig.toml] [--blobs sent|again|every] [--reference FILE]
espion-server export TAKE --out FOLDER
```

Against the simulation (`espion-sim`, which writes the same `.esrec` files):

```sh
espion-sim record --config wand.toml --out wand.esrec --truth wand.estruth
espion-server calibrate --replay wand.esrec --out rig.toml
espion-sim record --config markers.toml --out markers.esrec --truth markers.estruth
espion-server replay markers.esrec --rig rig.toml --truth markers.estruth --world-from wand.estruth
```

`--world-from` places the calibrated world (the floor wand's frame) in the simulated room, so
the truth is scored in the rig's world; without it the rig is taken to be in the room's frame,
as the true rig `espion-sim record --rig-out` writes.

## Modules

| Module | What |
|---|---|
| `link` | Addresses, interfaces, discovery (ICMPv6 echo to `ff02::1` every 300 ms for 0.9 s, then the camera port of every node that answered; a node on several networks once, by a wired one if there is one) |
| `session` | The live session: one socket for every board, one request in flight per board, repeated every 200 ms, a poll every 250 ms; each board set up from its state (frames off, the calibrated window or 640 × 400 binned at 120 Hz, detection on), a refused change or another protocol version reported; every datagram with the time the kernel received it (Linux, `socket`). With `set_video`, the pictures too (below) |
| `client` | One board's camera stream for a program that shows or measures its pictures (`poc-viewer`, `espion-lens`), apart from the tracking session: its own socket and thread, one request in flight, the newest whole frame, the last blob frames, statistics with the board's PTP figures |
| `video`, `jpeg` | The pictures put back together from their chunks, each with its own frame's blobs, the newest kept; bandwidth, pictures whole and cut; the JPEG decoder |
| `pipeline` | Datagrams in, tracked frames out: boards known by MAC, their health, the rig's camera per board |
| `clock` | Network time placed on the host's clock: the smallest (arrival − send) over 2 s, the send time being the capture plus the frame's end plus the board's `queued_us` |
| `ambient` | Each camera's ambient IR spots, learnt from its dark frames; lit blobs on them are not matched |
| `group` | Frames by `k`; a set closes when no board's frame is still to be waited for (below); late and duplicate frames counted |
| `reconstruct` | The other cameras' LED rings left out; predictions claim the blobs within 4 σ of them, the blobs left are paired by rays passing within 1 cm and supported by the other cameras (3 px); each point's views checked (below); a track without a point gets the blob one camera has of it |
| `triangulate` | Linear (DLT on undistorted rays), then Gauss-Newton on the pixel residuals through the full camera model, Huber at 1 px |
| `track3d` | A Kalman filter on position and velocity per marker (below); confirmed after 3 points in 5 frames; reported for 0.25 s without a point |
| `take` | Recordings kept to be used again (below) |
| `record`, `replay` | The `.esrec` format (in `record.rs`), written on a thread of its own that never holds up the session, and its replay at the recorded arrival times |
| `calibrate` | The wand session fed from the pipeline (progress, solve) and the online upkeep (drift, bump, refinement); the solver is `espion-calib`'s |
| `score` | Markers against the simulation's truth: nearest pairs within 5 cm, misses (true markers seen by two cameras or more), true markers seen but matched by a prediction only, ghosts (markers seen in the frame matching nothing), stray predictions (coasting markers matching nothing), ID switches |

**When a set closes.** A camera is waited for until its frame, or a later one, arrives (cameras send in order and skip
the blobs of frames they have no time for), and no longer than its own wait after the frame's capture. That wait follows
how late the camera's frames are, so that 1 in 100 comes too late; it is 18 ms at most and starts there. On three real
takes (each 15 Mbit/s of pictures per camera, boards on the firmware before `d1e90af`), against closing 6 ms after a
set's first frame:

| Take | Frames too late, of all received | Capture to triangulation: median, 95 % within, max |
|---|---|---|
| 158 s, a person in view | 13.0 → 2.1 % | 11.5, 16.2, 33.8 → 12.4, 18.0, 26.2 ms |
| 30 s, the wand at rest | 0.3 → 0.7 % | 11.1, 16.6, 24.4 → 11.1, 15.5, 18.4 ms |
| 75 s, the wand waved | 9.7 → 0.8 % | 11.1, 13.9, 23.8 → 11.3, 16.9, 18.0 ms |

A camera whose frames carry no time, or that of another timeline while it joins, is not waited for.

What counts is when the kernel received a frame, not when the program read it: a program held up for a moment groups the
frames that waited as they came, and records them so. The first 40 s of the first take sent again over loopback to a live
session held up for 100 ms once a second: 140 of 13 220 frames too late, as many as without (764 when the time of reading
counted). The latency a live session reports includes what a set waited for the program.

Nearly all of the wait is the cameras' own time: core 1 measures a frame's blobs between the next frame's strips. A
picture's chunks add little (a blob datagram waits behind those already queued, 0.1 to 0.2 ms each), and no datagram was lost: of
938 541 chunks all arrived, and the frames without blobs are those the cameras counted as skipped.

A point's views are checked twice: while they disagree by more than 0.5 px RMS, the view
whose removal leaves the others most consistent goes (a blob of another marker drags the point
and spreads its error over every view, so the worst residual does not name it); then, with four
views or more, a view the others' point misses by more than 4 × their RMS (and 0.3 px) goes.
The second check is what removes blobs where two markers' images merge in one camera: they
stay within 0.5 px but pull the point by millimetres. A new point of two views only must agree within 0.3 px.

**How a marker is followed.** A track knows its position and velocity and how sure it is of them:

- What the cameras tell of a point counts as far as they determine it. Near the line between two cameras that face each
  other a point is known across the line and hardly along it: half a pixel there is centimetres.
- A marker's velocity wanders more the faster it was in the last 0.3 s, as measured on the wand's path in two real takes.
  A point farther off than the track expects widens its uncertainty, so the next points count more.
- A blob that one camera only has of a marker corrects it across that camera's ray. The marker is not reported as seen,
  but keeps its ID for up to 1.5 s this way. Seen by no camera it keeps it for 0.35 s, and never for longer than it had
  been followed. That holds too when no frame came at all for a while. The wand waved by hand is some 18 cm off its prediction after 0.25 s (RMS): whoever turns up there later may
  as well be another marker.
- The cameras see each other's LED rings, large and saturated. Their places are in the calibration: a blob within 3 cm of
  another camera is not matched. Two cameras facing each other made a ghost of them that ran along the line between them.

The rings' reflections on a shiny floor stay: two cameras see each other's at the same place of the floor, so it is a
point like any other. The dark frames don't show them either, since every camera is dark in the same frame.

## Live pictures

Off unless the program asks (`Session::set_video`; the viewer does, the command line does not). Every
board then sends JPEG pictures, 60 a second at most, and the boards behind one network interface get
**equal shares** of it: 90 % of its speed (100 Mbit/s where the system doesn't say) divided by the
boards that answered in the last 3 s, less 2 Mbit/s each for blobs, states, the log and updates. The
board itself keeps to its share (`max_kbps`), lowering its JPEG quality when the picture needs more,
so a noisy picture takes nothing from the others. A share is a ceiling: a simple picture uses less.
Measured on the boards: [cam-p4](../../firmware/cam-p4/README.md#camera-stream-on-three-boards-2026-12-24).

`Session::set_room_light` exposes the boards for the picture (up to the mode's longest exposure and
15.5× gain) instead of the markers, whose exposure leaves a room black. Large areas near the
detection threshold can then cost a board some frames' blobs. `Session::finish` gives the exposure
back; a program that is killed leaves it.

## Takes

A take (`take`, made from [espion-viewer](../espion-viewer/README.md)) is a folder with all that was received and
what is needed to use it again:

| File | What |
|---|---|
| `recording.esrec` | Every datagram: blobs, pictures, the boards' states (exposure, threshold, clock, gravity, temperature) |
| `take.toml` | Its kind and date, the lens, and per camera the frames, missing frames and pictures |
| `wand.toml`, `rig.toml` | The wand's measured size; the calibration in force, or the one the take gave |

| Kind | Pictures | What for |
|---|---|---|
| `wand` | Every frame (120/s), JPEG at quality 95 or what the link allows | The calibration session |
| `wand-check` | The same | A second session, never calibrated from: it checks a calibration |
| `exact-pixels` | RAW8 at what the link allows (13/s with three boards on 100 Mbit/s) | What JPEG may hide; the real shape of a spot |
| `empty-room` | Every frame, JPEG | LEDs lit, then dark: reflections and ambient light |

On simulated spots, JPEG at quality 95 moves a blob's centre by 0.004 to 0.011 px, less than the sensor's noise.
On three real boards every picture arrived, at quality 86 and 16 Mbit/s per board (330 MB a minute in all). A
board's detector gives up on a frame when much of it is bright (3 % of them with a person close by): its picture is
recorded all the same, so its blobs can be found later.
`check` finds the blobs again in the pictures with the board's own detector and threshold and compares them with the
board's: a change of the detector starts from there. `replay` and `calibrate --replay` take a take's
`recording.esrec`.

`assess` measures a `wand` take against the wand: rigid and of known size, it says where its four balls are in every
picture. Per camera: how many visible balls the blobs lack, blobs that are something else, how far off the centres
are, frames too late for their set; for the tracking: misses, balls the cameras saw but only a prediction stood for (no
miss, and not in the errors), ghosts, ID switches, errors, and the time from capture to triangulation, as if the program
always came in time. `--blobs` takes the boards' blobs, or finds them again with
the present detector (`again`: in the frames the boards sent; `every`: in every picture). To compare two versions, give
both the same `--reference` file (the wand's path, written on the first run). It covers only the moments two cameras or
more see the whole wand (an error if there are none, or if the calibration lacks one of the take's cameras), and is found with the same detector and calibration, so an error they share doesn't show. A ghost
is any marker that is not the wand's, a real one in the room too.

A recording is read only by a program with its protocol version (`take.toml` names it). **Before a version change,
`export` the takes with the old program**: `frames.csv` and `blobs.csv` (full precision), `states.jsonl` and
`pictures/` (`.jpg` as received, or `.pgm`) per camera need none of our code.

## IR LEDs

On in `run`, `calibrate` and the viewer (`Session::set_leds`), for the boards that have them. The boards light
their synchronised frames and take one in 120 dark for the ambient mask. `Session::finish` turns them off, and
the boards do it themselves 3 s after the last request. A board that can't light them (USB power, too hot, a
fault) says so in its state; the viewer shows it.

`tests/leds.rs` checks real boards: `ESPION_SECS=10 cargo test -p espion-server --release --test leds --
--ignored --nocapture`. It stops at 52 °C on any board's chip.

## Deviations

Deviation from the plan: blobs and points go to the tracks likeliest pair first, not by the Hungarian assignment. It was
tried for the points: no fewer switches on the waved take below or in the simulation. The scorer pairs nearest first too.

## Measured on real takes

Three cameras, the 24 cm wand waved by hand or at rest (`assess --blobs again`, the same reference path), before the
work of 2026-12-26 (sets closed 6 ms after their first frame, gates of fixed size, markers that touch as one blob) and after
it. Not seen: a ball two cameras or more had, missed or only predicted.

| Take | Not seen | Ghosts | ID switches | Markers | RMS | Max |
|---|---|---|---|---|---|---|
| 158 s, a person in view | 1552 → 750 of 12 961 | 2122 → 21 | 123 → 80 | 268 → 148 | 1.26 → 1.25 mm | 22.8 → 20.3 mm |
| 30 s, the wand at rest | 216 → 241 of 14 244 | 3613 → 0 | 0 → 0 | 12 → 4 | 0.95 → 0.82 mm | 2.3 → 1.4 mm |
| 75 s, the wand waved | 1518 → 504 of 11 083 | 2263 → 94 | 120 → 93 | 234 → 141 | 1.36 → 1.15 mm | 38.1 → 13.7 mm |

- Of the balls not seen, most were in frames whose blobs the cameras never sent. With blobs found in every picture
  (`--blobs every`) 173, 70 and 104 are left.
- Most ID switches left are balls no two cameras had for 0.3 s or more (hidden, or out of the pictures). In 10 and 12 of
  them (6 and 9 before) the ball got an ID another ball had.
- The largest errors are balls near the line between two cameras, seen by those two only.
- Not counted as ghosts: markers within 15 cm of a camera (715 sightings in the last take).
- Reconstructing and tracking a set takes 14 to 33 µs in the median, 75 µs in 99 of 100.

## Measured against the simulation's truth

Default simulated rig (`espion-sim`: 4 corner cameras and one on the floor, 640 × 400 binned,
blob noise σ 0.05 px), true calibration, 10 s runs, first second left out. `cargo test -p
espion-server --test sim_tracking -- --nocapture`.

| Run | RMS | p95 | Max | Misses | Ghosts | Stray predictions | ID switches |
|---|---|---|---|---|---|---|---|
| 10 markers | 0.24 mm | 0.41 mm | 0.78 mm | 0 | 0 | 0 | 0 |
| 20 markers, 2 people walking, 2 static + 2 flickering ambient spots per camera, a dark frame every 30, 2 % lost and 2 % late datagrams | 0.32 mm | 0.48 mm | 7.4 mm | 0.08 % | 0 | 62 | 7 |
| Live over UDP on loopback, 10 markers, 3 s (`live_session`) | 0.23 mm | 0.41 mm | 0.74 mm | 0 | 0 | 0 | 0 |

- The ID switches under faults are markers hidden by a walking person for longer than a track
  waits for them (they are hidden for 30 to 120 frames): identical markers cannot be told apart after that, so they come
  back under a new ID. The test checks that there are no more switches than ended tracks.
- The largest errors under faults are points seen by two or three cameras, one of which merges
  the marker with another: with so few views the merged one cannot be singled out.
- Ambient spots: before the dark-frame mask, two cameras' static ambient spots whose rays
  crossed made a persistent ghost (3 ghost frames in that run); with it, none.
- The replay of a recorded session gives the live run's tracked frames and health exactly.
- Latency: the clock map's estimate of capture-to-triangulation time is short by 82 to 87 µs
  against the simulation's true host clock: the smallest one-way transit (the boards' base
  latencies are 80 to 250 µs), which a host whose clock is not the grandmaster's cannot see.

### Calibration from an uncalibrated start

`cargo test -p espion-server --test sim_calibrate -- --nocapture`: a 60 s wand session through
the pipeline into `calibrate::Calibrator`, then 20 s of 10 free markers (same seed, same rig)
tracked with the solved rig and with the true one.

| Tracking with | RMS | p95 | Max | Misses | Ghosts | ID switches |
|---|---|---|---|---|---|---|
| True rig | 0.25 mm | 0.42 mm | 1.12 mm | 0 | 0 | 0 |
| Solved rig, world frame | 0.28 mm (×1.14) | 0.47 mm | 1.31 mm | 0 | 0 | 0 |
| Solved rig, after the best rigid alignment | 0.25 mm (×1.00) | 0.42 mm | 1.15 mm | 0 | 0 | 0 |

The world frame's part is the noise of the wand's 4 s at rest: ×1.03 to ×1.26 from different parts of them.

Through the command lines (the commands under "Command line", seed 7: the default 46 s wand
session, then 20 s of 10 markers with 2 static ambient spots per camera, a dark frame every
30 and 1 % lost datagrams): coverage 98 to 100 % per camera, solve 1.5 s, reprojection RMS
0.063 px; tracking RMS 0.34 mm with the solved rig against 0.31 mm with the true one (×1.10,
the plan's limit), no miss or ghost with either.

Solve 1.5 s, reprojection RMS 0.063 px; worst camera position 0.19 mm in the world frame.
A camera knocked by 0.2° and 2 mm while tracking is flagged `Bumped` 22 frames later (its next
state); refinement brings it back to 0.03° (the gauge keeps the mean camera centre, so its
position only moves to 1.6 mm).

### The board IDs (2D IDs experiment)

The plan's variant where a blob carrying the board ID the track had in that camera last frame
is claimed first. Same simulated sessions, 20 s each, with the faults above:

| Session | Without: ghosts / ID switches | With: ghosts / ID switches |
|---|---|---|
| 20 markers, 2 people, seed 1 | 0 / 48 | 139 / 101 |
| 20 markers, 2 people, seed 2 | 0 / 38 | 168 / 107 |
| 40 markers, 3 people, seed 1 | 9 / 144 | 496 / 314 |
| 40 markers, 3 people, seed 2 | 8 / 149 | 337 / 284 |
| 40 markers at up to 6 m/s, seed 1 | 20 / 13 | 2100 / 904 |
| 40 markers at up to 6 m/s, seed 2 | 1 / 5 | 2168 / 898 |

(With the board ID allowed to claim a blob up to 3 × the gate it was worse still.) A board's
tracker swaps the IDs of two markers that cross in its image; the 3D prediction does not. So
the pipeline does not use the board IDs; the variant was removed.

## Tests

`cargo test -p espion-server`: unit tests of every module; `sim_tracking` (the runs above,
replay equality, the recording format against `espion-sim`'s writer, the latency estimate);
`sim_calibrate` (calibration end to end and the knocked camera); `take` (a take has every frame with its
picture and replays as it ran, its blobs found again in its pictures, its export); `live_session` (UDP on
loopback against the simulation's boards, also held up again and again, and its recording replayed); `video` (the pictures, their blobs and the shares with one
board filming noise; its ignored test measures the shares on the real boards); `sync` (ignored, on the real
boards: their frames start together and their clocks agree). The simulation runs optimised in dev builds (root
`Cargo.toml` profiles).
