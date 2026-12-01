# espion-sim

Simulated camera boards for the host's tracking pipeline: the board engine, which speaks the
whole camera stream of `espion-proto` over UDP as `poc-p4-stream` does, and the simulated
rig that drives it. Host only; not part of the firmware.

## The board engine

`espion_sim::board` is the engine of poc-viewer's fake camera, moved here so the simulated rig
and poc-viewer share it. poc-viewer keeps only its scenes (the Lissajous markers, the
simulated screen of the screen target).

What moved, unchanged in behaviour:

- `board::camera`: every check of a `SetCamera` with the `ov9281` driver, in the board's
  order (`validate`: the mode, the CSI-2 receiver's geometry, the encoding, exposure and gain),
  the settings as applied and the mode as the wire carries it (`applied`, `mode_info`), and
  the figures poc-viewer's window shows (`build_mode`, `fastest_rates`, `slowest_rate`).
- `Board::spawn(BoardConfig, Arc<dyn Sensor>)`: one socket and four threads (receiver, JPEG
  encoder, detector, engine) per board. The engine handles every request with its checks and
  repeats (same number and source: the last result, not executed again), the state and its
  counters, the stream timeout, raw frames and JPEG through the encoder with its waiting
  slots, and the link model.
- Detection: the detector thread runs `espion_sim::detect::FrameDetector` on each frame it
  can take, the cut model of core 1 (`board_detect_ns`: 1.4 ns a pixel, RAW10 1.95, 3.7 µs a
  run, cut when longer than the frame period), the area filter, the blobs' IDs
  (`espion_vision::track`, as on the board), the automatic threshold, exposure and quality.
- The made-up PTP lock (`ptp_state`: listening 3 s, uncalibrated 2 s, then slave settling
  into ±30 ns, a 1 Hz PPS) and the default MAC `FAKE_MAC`.
- The board's own test patterns (`render_pattern`: bars, rolling bars, grey and black and
  white squares, noise; a white bar moving 8 pixels a frame and the frame number in white
  digits), and the pixel writes scenes share (`encode_line`, `Canvas`).

### The `Sensor` trait

What a board's camera sees with the test pattern off, and the board's own figures:

| Method | Default | What |
|---|---|---|
| `render(c, encoding, capture, out)` | (required) | The picture of a `Capture` (frame number, exposure instant, sync, dark) in the settings' size, RAW8 or packed RAW10. Every frame sent comes from it |
| `blobs(c, capture, out)` | `false` | Analytic blobs (centre, width, flux, area, peak; before the area filter). When given, the frame is not rendered, detected or cut for detection; the area filter, IDs, counters and `FrameBlobs` go on as usual |
| `trigger(after)` | `None` | The trigger schedule: the next frame's exposure instant, its `FrameSync` (k, capture_ns, locked) and whether it is dark (`FrameBlobs::DARK`). Without one the board free-runs at the mode's rate with `sync: None` |
| `mac()` | `FAKE_MAC` | `State::mac` |
| `imu(now)` | `None` | `State::imu`; may change over time (bumps) |
| `ptp(now, uptime, pps_reported)` | `ptp_state` | `State::ptp`; a sensor may supply its own (failover) |

`board::render(sensor, …)` is the frame a board sends: the test pattern when one is on, else
the sensor's picture.

### Link faults

`LinkConfig` applies to every datagram the board sends (answers, chunks, blobs), seeded
(xorshift64, `seed`):

- `mbps`: a line-rate limit in Ethernet bytes on the wire (`WIRE_OVERHEAD` per datagram), a
  token bucket of 8 datagrams; chunks wait for it, answers and blobs may overdraw it.
- `loss`: the fraction of datagrams dropped.
- `late`: `Late { share, delay, spread }`: each kept datagram is held with probability
  `share`, for `delay` plus a uniform draw up to `spread`. Held datagrams go out in the order
  they fall due; the others are sent at once and overtake them.

Several boards run in one process, each with its own bind address (the simulation: five on
`[::1]` with consecutive ports) and identity (`Sensor::mac`).

Tests (`cargo test -p espion-sim --lib board`): two boards on `[::1]` answer with their own
MACs; an analytic sensor's blobs come back with IDs, the speck below the area filter dropped;
a scheduled sensor's `FrameSync` and `DARK` flags arrive; half the datagrams held 40 ms arrive
40 ms late, in order, overtaken by the others. poc-viewer's tests (`e2e.rs`, `target.rs`)
run the same engine with its scenes.

## The simulated rig

`espion_sim::sim` is the rig the host's tracking pipeline is tested against: a 3D scene seen by
simulated cameras, the blobs each board would detect in each frame, the datagrams it would
send for them, and the ground truth. It is deterministic: every random draw is a hash of the
seed and its indices, so a run is a pure function of its configuration
(`sim::Config`, TOML; every field has a default and a scenario names only what it changes).

### What is modelled

- **Scene** (`sim::scene`), functions of true time:
  - free markers: spheres (Ø 14 mm) on smooth random paths (four sinusoids per axis), inside a
    box, at most 3 m/s.
  - the T wand (`espion_calib::Wand::ESPION`): waved for 40 s over every camera's whole image
    in turn (a serpentine of targets from edge to edge, corners included, about 180 px apart
    at full resolution; one marker on each target, the wand whole and readable in that camera
    and in at least one other, inside the room), turning all the while through every
    orientation; then laid on the floor over 2 s and held still (4 s by default). The targets
    are planned on the cameras' true images, as the live coverage shows them to the person
    waving. Markers move at 2.3 m/s on average, 4.6 m/s at most; the wand turns at most
    about 200°/s.
  - people: vertical cylinders (r 0.2 m, 1.8 m) walking the room, hiding what is behind them.
- **Rig** (`sim::rig`): a 4 × 4 × 2.5 m room, four cameras high in the corners at
  (±1.9, ±1.9, 2.4) m aimed at (0, 0, 1.25) m, a fifth on the floor at (0, 0, 0.05) m looking
  up; OV9281 640 × 400 binned (default) or 1280 × 800. Each camera's true calibration is the
  nominal lens plus a seeded perturbation (f ±3 %, principal point ±8 px at full resolution,
  k1 ±0.01, k2 ±0.02, k3 ±0.02, p1 and p2 ±5·10⁻⁴; mounting ±2 cm, ±1° per axis). Each board
  has a distinct locally administered MAC (`02:45:…`), an accelerometer misaligned against
  the camera's axes (σ 0.5° per axis) with 300 µg of noise, and bumps on demand (1°, 5 mm;
  the true pose jumps and the bump counter moves).
- **Optics** (`sim::optics`): projection through `espion_calib::Camera`; a marker is seen when
  it is in front, inside the lens model's monotonic range (`Distortion::max_r2`), in the
  window and not behind a person (a sphere is seen from any side). Its spot is a Gaussian
  whose σ combines the projected sphere (radius / 2) and the lens blur (σ 0.7 px at
  640 × 400), integrated over each pixel; its light falls with the square of the distance and
  with cos² of the angle off the LED ring's axis.
- **Blobs**, two paths, IDs from each board's own `espion_vision::track::DefaultTracker`:
  - analytic: the centres plus Gaussian noise (σ 0.05 px); area, peak and flux from the
    pixel-integrated spot at the board's automatic threshold; spots closer than
    max(3.5 σ, their saturated cores) merge into one flux-weighted blob.
  - rendered: the spots drawn into a RAW8 frame over a noisy background (level 10, σ 1), then
    the board's detector (`detect::FrameDetector`), area filter and automatic threshold.
- **PTP** (`sim::ptp`): per board a clock error (white trigger jitter σ 10 ns, a slow wander of
  20 ns), lock state and `State::ptp`; grandmaster failover on demand: the others hold over
  (rate error σ 100 ppb), elect the lowest clock identity after the 3 s announce timeout and
  re-lock through 2 s uncalibrated (`locked = false`); the old grandmaster comes back as a
  slave. Frame `k` is exposed at true time `T(k) + L + exposure / 2 − e_b`; `FrameSync`
  carries the nominal `T(k) + L + exposure / 2` and `locked`.
- **Faults**, each seeded and off by default but merging: ambient IR spots per camera
  (static and flickering), dark frames (every Nth, `FrameBlobs::DARK`, ambient spots only),
  lost and late datagrams; occlusion and merges come from the scene.
- **Datagrams**: per frame and board the encoded `FrameBlobs` as a board sends it (its own
  frame counter, generation, µs clock with its crystal's rate error, plausible
  `DetectTiming`, flags, sync, at most 63 blobs), and every 250 ms a `CamResponse` with its
  `State` (MAC, mode, detect state, PTP, accelerometer), with per-board latency (80–250 µs plus
  an exponential 20 µs), loss and lateness, as `(arrival ns on the host's clock, source
  [::1]:5009 + i, bytes)` events in arrival order (`Simulation::into_events`, `sim::run`).
- **Truth** (`sim::truth`, never on the wire): per `k` each marker's true position and identity
  (wand labels for the wand), each board's true exposure time, clock error, lock, what it saw
  and which blob carries it; `TruthFrame::sightings` gives each marker with the number of
  cameras that saw it. The truth sidecar file (`.estruth`, `TruthWriter`, `read_truth`):
  magic `ESTRUTH\0`, a `u32` version, then `u32`-length-prefixed postcard records: a header
  (configuration, true rig, wand floor pose, host clock), one per frame, then the events
  (bumps, failovers). A file cut short reads with its whole frames.

Not modelled: the sensor's exposure and gain (the brightness is the scene's), rolling
shutter, motion blur within the exposure, lens vignetting, the PPS servo apart from the
lock flag, the LED ring's own falloff with temperature, reflections, and the host's requests
(a simulated session's states answer implied polls).

### Optics: the measured lens

The nominal lens is the one measured on the dev board (2026-12-01): f = 979 px at
1280 × 800 (489.5 px binned), ±2 %, the principal point assumed at the centre. Its radial
distortion was measured in the screen model `r(1 + a q² + b q⁴)` with q = r / 754.7 px:
a ≈ +0.055, b ≈ −0.065, i.e. Brown-Conrady k1 ≈ +0.093, k2 ≈ −0.18 on normalized coordinates.

### Live boards and the CLI

`sim::live::LiveSim::start(Config, LiveOptions)` runs each camera as a `board::Board` on
`[::1]:5009 + i` in real time, so a real host talks the whole protocol to them. One
`Simulation` drives them: their trigger schedules are the frames' true exposure instants
(time since the start is network time), their blobs the simulation's, their pictures the
frames' spots drawn over the background (scaled to the window asked for), their state's MAC,
PTP and accelerometer the simulation's; loss and lateness go through the engine's
`LinkConfig`. A host that sets another window gets the board's detector on the picture.
`bump(board)` and `failover(outage_s)` act on the next frame; the truth is written as it runs.

```sh
espion-sim run [--config scenario.toml] [--seconds S] [--truth out.estruth] \
    [--rig-out true.toml] [--nominal-rig-out nominal.toml] [--bind '[::1]:5009']
# stdin: bump N, failover S, quit
espion-sim record --config scenario.toml --out session.esrec [--truth session.estruth] [--seconds S]
```

`record` writes the deterministic event stream in espion-server's recording format
(`sim::esrec`: magic `ESREC\0`, format 1, protocol version, start 0, then
`u32`-length records of arrival ns since true time 0, direction 0, the board's IPv6 address,
port and scope, the datagram). `--rig-out` writes the true calibration at the start
(`espion_calib::Rig` TOML), `--nominal-rig-out` the nominal lens at each placement's pose.

### Measured

From `cargo test -p espion-sim --test 'sim_*' -- --nocapture` (default configuration, seeded):

| What | Figure |
|---|---|
| Speed, analytic path (release) | 60 s × 120 Hz × 5 boards, 20 markers + wand + 2 people + faults: 0.45–0.56 s (12.5–15.5 µs a board frame) |
| Speed, rendered path (release) | 10 s × 5 boards: 0.35 s (about 59 µs a board frame) |
| Rendered blob centres vs the true projections, isolated | RMS 0.029 px, median 0.014, p99 0.059 (10 486 blobs) |
| … within 4 widths of the frame's edge | RMS 0.77 px, max 3.9 (141 blobs; `refine`'s clipped window) |
| … touching another marker | RMS 1.0 px, max 5.1 (90 blobs) |
| Analytic blob centres (σ 0.05 px) | RMS 0.070 px, max 0.21 |
| Wand coverage, 16 × 10 cells of each image (frames with the four markers as four blobs, none within 2 px of the edge), seeds 1–8 | every camera 96.9–100 % (the floor camera 98.1–100 %) |
| Wand whole in a camera while waved | corner cameras 81–97 % of the frames, floor camera 30–36 % |
| espion-calib's 46 s session (`--test sim_wand`, seed 5): its coverage, distortion error over the whole window | 99–100 %; 0.015–0.068 px |
| Lost / late datagrams (asked 5 % / 3 %) | 4.65 % / 2.71 %; late ones 5.7–31 ms, on time within 335 µs |
| Flickering ambient spots lit (asked 30 %) | 30.15 % |
| Markers hidden by 3 people (30 markers) | 24.9 % of the sightings; merges 1.48 % |
| Failover (at 5 s, 5 s outage) | other boards unlocked 2 s, old grandmaster 8 s; holdover drift ≤ 461 ns over 3 s; after re-lock within 66 ns of the new grandmaster |
| Live boards (`live_boards.rs`) | `FrameBlobs` within 0.18 px of the truth's projections (1 164 markers over 0.8 s); streamed frames bright at every marker |

`cargo test -p espion-sim --release --test sim_perf -- --ignored --nocapture` repeats the
timings.
