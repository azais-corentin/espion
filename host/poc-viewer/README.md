# poc-viewer

A bench viewer: live view and control of one board's OV9281 camera, over the camera stream of
`espion-proto` (`docs/protocol.md`, "Camera stream"; protocol version 13). The other end is a
board running [`cam-p4`](../../firmware/cam-p4/README.md#camera-stream), or the fake camera below,
which needs no board. The fake also serves the tests of the stream from end to end; its engine is
the simulated rig's (`espion-sim`). To track with several boards, use
[`espion-viewer`](../espion-viewer/README.md).

The viewer was written for the proof of concept
[`poc-p4-stream`](../../firmware/poc-p4-stream/README.md), whose code is gone; "Measured on the real
camera" below is from that board. `cam-p4` refuses the modes its detector can't take in strips
(`Receiver`), which that firmware streamed without detection.

It shows the board's frames as they arrive and sends every camera setting the `ov9281` driver
knows (format, size, crop or 2x2 binning, origin, frame rate and tolerance, exposure or automatic exposure, gain, test pattern),
the stream settings (on or off, JPEG, RAW8 or RAW10 on the wire, the JPEG quality and automatic
quality, a frame-rate limit) and the marker detection settings (on or off, the threshold, the
area filter). It draws the markers the board finds (IR spots) over the picture, with their
trails and their statistics, and serves a **screen target** page (simulated markers on a screen
held in front of the camera) to check the detection against a known answer (below). Not part of
the product.

- The camera's client is `espion-server`'s `client` module: one request in flight, repeated every
  200 ms until answered, a poll every 250 ms (which keeps the board's stream alive), chunk
  reassembly into the newest complete frame, the last 1024 blob frames, statistics, and the
  board's PTP figures over its last 120 states (30 s of polls): the offset from the master
  (min, max, mean) and the PPS capture spacing.
- `src/blobs.rs`: the markers as the window shows them: the blob frames of the last seconds,
  the statistics of one marker (mean, spread, detection rate) and the trails.
- `src/camera.rs`: the board's checks of a `SetCamera`, run here as the user edits, so the
  window shows the driver's verdict (and the HTS, VTS, clock and longest exposure it chose)
  before anything is sent. The board's answer stays authoritative.
- `src/stream.rs`: the stream settings as the window edits them: the JPEG quality set by hand,
  kept apart from the ceiling sent with automatic quality.
- `src/echo.rs`: the detection settings sent and not yet shown by the board, so the board's
  answer to an older request does not undo a newer edit while a change the board makes itself
  (the threshold scaled by a mode change to the other format) reaches the editor.
- `src/decode.rs`: the decoding stage between the network thread and the window, on its own
  thread: it decodes only what can be shown (below), with `espion-server`'s `jpeg` module.
- `src/fake.rs`: the fake camera: the board engine of `espion-sim` (`espion_sim::board`, see
  its [README](../espion-sim/README.md)), which speaks the whole protocol with JPEG and marker
  detection and is the reference behaviour of the firmware, seeing this crate's scenes (the
  markers scene and the simulated screen); what the end-to-end tests run against. The camera
  settings' checks with the `ov9281` driver, which the window runs too, are
  `espion_sim::board::camera`.
- `src/timing.rs`: where a frame's time goes from the start of its exposure to the GPU (below,
  "Pipeline timing").
- `src/main.rs`, `src/app.rs`, `src/display.rs`, `src/ui/`: the window. `src/ui/` holds its
  look (`theme.rs`) and its controls, painted by hand (`widgets.rs`, the picture, the sensor
  window picker, the timing diagram). Frames go to the GPU as they came off the wire, a JPEG
  frame as the decoding stage made it (RAW8 or packed RAW10, expanded in the shader).
  `src/selftest.rs`: the self-test switch.
- `src/screen_target/`: the screen target (below): the page link (`link.rs`), the screen-to-sensor
  model (`model.rs`), the hub and the HTTP server (`server.rs`, axum), the calibration
  (`calib.rs`), the check (`check.rs`), the simulated screen and the tests' page (`sim.rs`);
  the page itself is `assets/screen-target/index.html`, embedded in the binary.

## Run

From the repository root, in the dev shell.

Against the board (link-local, on any interface: plugged into this computer, or into the
switch or router this computer is on):

```sh
cargo run -p poc-viewer --release
cargo run -p poc-viewer --release -- '[fe80::82f1:b2ff:feda:e467%enp6s0]:5009'   # one board, one interface
```

The board needs nothing from this computer's network set-up. By default (the discovery
address `[ff02::1]:5009`) the viewer looks for a board as `docs/protocol.md` ("Transport")
describes: an ICMPv6 echo request to `ff02::1` on every interface with a link-local address,
then a state request to each node that answered, and it takes the first board that answers.
It needs unprivileged ICMP sockets (`net.ipv4.ping_group_range` holding the user's group).
With several boards on the link, give the one wanted by its address (each board's is the
EUI-64 of its MAC, `espion_proto::cam::link_local`). A link-local address without an interface
scope is looked for on every interface; `%name` pins it to one. Once found, the viewer talks
to the board on the interface it answered on only, and looks again once the link is lost
(1.5 s without an answer), so a cable moved between this computer and the router is found
again within a couple of seconds. The status bar shows where the board answered
(`[fe80::82f1:b2ff:feda:e467%enp6s0]:5009`). The viewer talks first, so the board's answers
and frames come back as replies (a host firewall lets them in). The viewer adopts the board's
settings at its first answer, and again after the link was lost or the board restarted.
Settings can also be sent at start, for example
`--size 640x400 --binned --rate 250`, `--format raw10 --encoding raw10` or `--encoding jpeg
--quality 75 --auto-quality false` (`--help` lists them; `--quality` applies with automatic
quality off). Automatic exposure is on unless `--exposure` or `--gain` is given;
`--auto-exposure false` turns it off.

Against the fake camera (on loopback, no board):

```sh
cargo run -p poc-viewer --release -- --fake                       # as fast as it can (JPEG q90)
cargo run -p poc-viewer --release -- --fake --fake-mbps 100       # the board's link
cargo run -p poc-viewer --release -- --fake --fake-loss 0.001     # 0.1 % of datagrams lost
cargo run -p poc-viewer --release --bin poc-fake-cam              # the fake on its own, [::1]:5009
```

## The fake camera

The engine lives in `espion-sim` (`espion_sim::board`); this crate gives it its scenes as
`Sensor`s (`fake::MarkerScene`, and `SimScreen` with `--fake-screen`). It starts as the board
does: 1280x800 RAW8 at 120 Hz, stream on, JPEG at quality 90 with automatic quality. It
checks every request as the board does (the `ov9281` driver, the
receiver's geometry, `Encoding::check` and `StreamSettings::check` of `espion-proto`) and
answers a refusal with its values. JPEG goes capture, encoder, link: the encoder (`jpeg-encoder`
on its own thread, a baseline greyscale file of the RAW8 rendering at the quality in use, IJG
tables) and the link each have one waiting slot holding the newest frame, and a frame replaced
there counts (`encoder.frames_skipped`, `frames_skipped`). Automatic quality takes one step of
`espion_proto::cam::auto_quality` every 200 ms with the link's busy share of the period, so
with `--fake-mbps` it settles where the frames fit. What the firmware must match is in
`docs/protocol.md`; the fake is the reference for it.

With the test pattern off it shows a **markers scene**: a dark background (level 40 of 1023
with noise of 4, the same for every frame number but shifted row by row), the frame number in
dark digits (level 0, so it never makes a blob), and three Gaussian spots (sigma 1.5 px, peak
brightness 1.0, 0.85 and 0.7 of the brightest) that move along Lissajous paths, each in its
third of the picture, by more than half a pixel per frame. Their brightness grows with exposure
times gain, so automatic exposure has something to settle on. The true centres are known
(`fake::marker_centres`), which is what the accuracy test checks the blobs against. The test
patterns keep their white bar and white frame number.

Its **PTP** state (`State::ptp`, `espion_sim::board::ptp_state`) is a made-up lock to a
master, from the fake's start: listening for 3 s (its own clock identity as grandmaster),
uncalibrated for 2 s
(one clock step, the offset near 50 µs), then slave, the offset decaying from 50 µs into noise
of ±30 ns and the frequency correction settling at −2400 ppb (time constant 1.5 s), the mean
delay near 2 µs, Sync and Delay_Req counted at 8 Hz each. Clock `PLL_F80M`, digital rollover,
13 ns increment; UDP/IPv6 link-local. The PPS (fixed, 1 Hz, GPIO22) is captured once a second
on a 25 ns timer; the spacing of two captures follows the frequency correction (the timer runs
from the crystal, the PPS from the steered clock: about 40 000 096 ticks at −2400 ppb), ±1 tick.

Detection runs as on the board: a detector thread takes each captured frame while it is free;
a frame captured while it is busy is not detected and counts in `detect.frames_skipped`. It runs
whether or not frames are sent. It works in two steps: the threshold **finds** the blobs
(`espion-vision`'s detector, RAW8 or RAW10 at the sensor's depth), then
`espion_vision::refine` **measures** each one (a bright one by the sums of its light above the
threshold, a dim one by an iterated Gaussian-weighted centroid with the
local background, the median of a ring around the
spot, taken off), giving its centre, width (sigma) and flux. The area filter, the automatic
threshold (from the frame's background and the highest peak kept) and the overflow count follow
`docs/protocol.md`; the blob frames go to an active host only, after pending answers. A frame
the board's core 1 would not keep up with is cut as on the board (`detect.frames_cut`, no blobs,
its background still moving the automatic threshold): the fake models core 1's time from the
board's measures, 1.4 ns a pixel (RAW10 1.95) and 3.7 µs a run
(`espion_sim::board::board_detect_ns`), and
cuts a frame whose time is longer than the frame period, so a threshold inside the background's
noise cuts every frame as on the board. Automatic exposure takes one step every 100 ms with the
highest peak of the blobs sent in that period.

Measured against the true centres (`blobs_are_at_the_true_centres_of_their_frame`, 1280x800,
120 blobs per stream):

| Stream | Largest error | Mean signed error x / y |
|---|---|---|
| RAW8 | 0.015 px | −0.0003 / −0.0006 px |
| RAW10 | 0.018 px | −0.0006 / +0.0004 px |
| JPEG | as RAW8 (the blobs come from the sensor's frame, not the JPEG) | |

The plain centroid of the pixels above the threshold was off by up to 0.2 px: it cuts the
spot's skirt unevenly, which pulls the centre towards the pixel grid. Both measures avoid that.

`jpeg-encoder` is under `(MIT OR Apache-2.0) AND IJG`: a binary that includes the fake camera
(both of this crate's) is "based in part on the work of the Independent JPEG Group".

## Decoding

JPEG frames are decoded off the UI thread by the decoding stage (`src/decode.rs`), with
`zune-jpeg` 0.5 (pure Rust, SIMD on x86, strict mode). The stage holds at most one decoded
picture for the window and decodes nothing while it waits; the network thread meanwhile keeps
only the newest complete frame. When the window takes the picture, the stage takes the newest
frame and decodes it, so frames replaced in between are never decoded ("Replaced before
shown"). A frame that fails the header check or the decoder is counted ("Decode failures") and
dropped. The network thread never waits for a decode. Raw frames pass through untouched.

The decoder was chosen by measurement on this PC (i7-13700KF, one thread, greyscale output,
the board's own files from `firmware/esp32p4-jpeg` run 5; logs in
`/tmp/poc-p4-eth/viewer-jpeg/decode-bench-*.log`):

| File | Bytes | `zune-jpeg` 0.5.15, mean per frame | libjpeg-turbo 3 (`tjbench -pixelformat gray`) |
|---|---|---|---|
| camera 1280x800 q90 | 47 093 | 0.822 ms (1217 frames/s) | 1389 Mpixel/s = 0.737 ms |
| camera 1280x800 q90 (soak) | 47 722 | 0.825 ms | 1386 Mpixel/s = 0.739 ms |
| test picture 1280x800 q90 | 143 109 | 1.426 ms | 838.5 Mpixel/s = 1.221 ms |
| camera 1280x800 q75 | 19 251 | 0.373 ms | 2203 Mpixel/s = 0.465 ms |
| camera 640x400 q90 | 17 736 | 0.232 ms | 1268 Mpixel/s = 0.202 ms |
| camera 320x200 q90 | 2 776 | 0.038 ms | 1789 Mpixel/s = 0.036 ms |

libjpeg-turbo is up to 0.2 ms per frame faster at quality 90 and slower at 75; both decode a
1280x800 frame in well under the 6.5 ms between frames at 153.98 Hz, and the stage decodes at
most one frame per presented frame (about 120 per second). `zune-jpeg` needs no C library in
the dev shell and is the decoder the header check already uses.

## The window

Dark neutral greys around the picture; colour means a pipeline stage (exposure amber, readout
teal, encode indigo, send rust, decode blue, draw rose, detection lime, the markers' measure a
lighter lime), the same in the timing diagrams, on the settings that act on that stage and on its
counters. The markers drawn over
the picture are detection's lime: a yellow-green no other stage uses and far from the grey
picture, so a cross shows on any frame. Red is for faults and refusals only. Type is IBM Plex
Sans, with IBM Plex Mono for every number that changes (`assets/fonts`, SIL Open Font License
1.1, `OFL.txt`).

- **Status bar** (top): the link (Connected, or Disconnected after 1.5 s without an answer)
  and the camera's address; frames per second received whole and presented, Mbit/s of UDP
  payload, frames per second **Detected** (blob frames received) and the **Latency** of the
  markers from the pipeline timing (the start of the exposure to the blobs here; "–" while the
  board does not detect), each with its last minute as a line; the number of faults when there are any
  (frames dropped for a missing chunk and decode failures since the viewer started, the
  board's capture and encoder errors since it booted, a detector fault); "Waiting for an
  answer" while a request is unanswered;
  **Counters** opens the drawer.
- **Keyboard**: Tab moves through the controls; the one with the keyboard focus has a ring
  (only when the keyboard moved the focus, so a clicked control does not look chosen).
- **Rail** (left, 340 points, scrolls). At its top, in red, the board's last refusal (`The
  board refused the camera settings: ...`, with its values) until a request of the same kind
  succeeds, and the last decode failure.
  - **Sensor mode**: format, readout, the **sensor window** (the 1280x800 active area to scale:
    drag the window to move it, its lower right corner to resize it, on the driver's grid),
    width and height, **Centred origin** or the origin, rate and tolerance; the driver's
    verdict on the edited mode (rate, clock, HTS, VTS, PSV, longest exposure, the sizes and
    rates allowed); **Apply mode** sends it (disabled while the local check fails, filled while
    the edit differs from the board's mode). Changing the readout keeps the window's place on
    the sensor (binning halves the size, cropping doubles it). When the stream's encoding cannot
    be made of the edited mode the rail says so and Apply moves the stream to RAW8 first.
  - **Exposure and gain** (applied at once): **Automatic exposure**, exposure (in ms and lines,
    up to the mode's longest), gain, test pattern. The board changes them without restarting
    the stream. With automatic exposure on, the board chooses exposure and gain, the sliders
    are disabled and show the values it has in use ("board").
  - **Stream** (applied at once): **Send frames**; the encoding (**JPEG**, **RAW8**, **RAW10
    packed**; one the board's mode cannot make is disabled and says why); **Automatic JPEG
    quality**; **JPEG quality**; frames per second at most. With automatic quality on, the
    board chooses the quality, up to 90 (sent as the ceiling), and the slider shows the quality
    it has in use. With it off, the slider sets the quality; the viewer keeps that value while
    automatic quality is on and sends it again when it is turned off.
  - **Markers** (applied at once): **Detect markers**; **Automatic threshold** and
    **Threshold** (disabled while automatic, then showing the board's threshold in use, at the
    sensor's depth); **Automatic area filter**, **Min area** and **Max area** (pixels at or
    above the threshold, both bounds kept; automatic keeps from 2 up). A value the board would
    refuse is said in the rail before it is sent. In a mode the board streams as whole frames
    only, it does not detect: the rail, the Markers panel and the Detected figure say so, the
    settings stay editable and are kept for the next mode.
  - **Display**: **Fit**, **1:1** or the zoom, and the display gain (brightness on screen
    only); **Show centroids** (a cross at each blob's centre, a circle of twice its width, its
    ID: the identity the board gives a blob for as long as it is the same marker,
    `docs/protocol.md`, "Identities"), **Show trail** (each marker's centres over **Trail
    length**, joined by ID, fading), **Threshold
    mask** (the pixels at or above the threshold in use, tinted lime) and the **Statistics
    window** of the Markers panel.
  - **PTP** (read-only, at the foot): the board's PTP port (`PTP port`, the **Grandmaster**'s
    clock identity as `ptp4l` prints it, **Offset from master**, **Mean path delay**), the
    offset's min / max and mean over the last 120 states (30 s of polls), the **Frequency
    correction** in ppb, **Clock steps**, the **PTP clock** (source, rollover, increment), the
    **PTP transport**, the event timestamps (sent and received, missing, unclaimed), and the
    PPS: its pad, mode, captures, capture tick and the capture spacing in ticks and ns, of the
    board's last state and over the last states. "The board runs no PTP" when its state has
    none.
- **Picture**: fitted, or zoomed with the wheel about the pointer and moved by dragging; a
  double click fits it again. The pixel under the pointer is shown (x, y and its value at the
  frame's depth). With frames off, an empty canvas of the mode's size with the markers on it
  ("Frames off: the board's blobs only"). Each marker drawn is also an accessible label
  (`Marker ID: x .. y ..`). The marker details list the blobs by ID, and the screen target's
  figures count the identities against the markers the page drew (IDs per marker, ID
  switches, IDs moved to another marker, gaps bridged with the ID kept).
- **Markers** (under the picture): the newest blob frame in one line (number, blobs,
  threshold, detect time). **Show marker details** (collapsed at start) opens each of its
  blobs (x, y, width, flux, area, peak, overflow), and, when the window holds frames with
  exactly one blob, that marker's statistics over the statistics window: mean position, spread
  (sigma x, y), peak, area, width, flux and the detection rate.
- **Pipeline timing** (under the picture): the ribbon (next section) and its key.
- **Counters** (drawer, right): everything the board and the viewer count, by stage. Sensor:
  the mode as applied (HTS, VTS, PSV, rate and its error, line time, longest exposure, bytes per
  frame, exposure and gain), frames captured, capture errors. Encoder: quality in use, encode
  time, last JPEG, errors, frames it could not take. Link: received, Mbit/s, compressed frame
  size and ratio, frames sent and skipped by the board, datagrams, frames dropped for a missing
  chunk or cut by the board (a mode or encoding change, or frames turned off: the frame in
  flight is not a fault), the request round trip, the addresses and the receive buffer.
  Decode: frames per second, time, failures. Display: presented, replaced before shown, the
  frame shown, the UI frame time. Board: generation, uptime, stream. Detector: the settings,
  frames detected and skipped (busy), detect time mean and max, the threshold in use and the
  background (median, sigma).

Every control has its own accessible name (an option of a choice is `name: option`, e.g.
`Readout: 2x2 binned`), so the `egui` MCP tools find it.

## Pipeline timing

Where a frame's time goes, from the start of its exposure to its markers arriving here and its
picture's hand-off to the GPU, as the typical frame of the last 2 s, redrawn once a second (a
new figure, and a new axis length, glide into place in 150 ms), so it can be read while frames
come at hundreds per second. While the pointer is on the diagram it holds still ("Paused while
hovering"), so its figures and tooltips can be read, and a cursor line follows the pointer with
its time on the axis in ms. After the sensor a frame goes two ways, the two lanes: the **image**
and the **markers**.

| Lane | Stage | Source |
|---|---|---|
| Sensor | Exposure | Computed: exposure lines x line time, right before the readout |
| Sensor | Readout | Computed: output lines x line time, ending at the frame's capture time |
| Image | Encode (JPEG) | The board (`State::timing`, protocol version 7): from the encoder taking the frame's first rows to the file's end. In the board's strip modes it is fed during the readout and starts before the capture; a line in its bar marks the last rows handed to it, and what follows is the encode's tail |
| Image | Send | From the board taking the frame to its last chunk arriving here |
| Image | Decode (JPEG) | Here, every frame presented |
| Image | Draw | Here: the pass that took the picture, to the end of its texture upload |
| Markers | Detect | The board (`FrameBlobs::timing`, protocol version 6): core 1's detector on the frame's strips, from its start on the first strip, during the readout, to the release of the last |
| Markers | Measure | The board: closing the frame and measuring its blobs on the assembled frame, to the result's hand-off to core 0 (the next frame's strips go first) |
| Markers | Send | From the board queuing the blobs to their arrival here |
| Markers | Draw | Here: the first pass that drew the blobs (with frames on, over their picture), to the renderer's hand-off |

The image's board times come with the state, 4 times a second, so they are a sample of the
frames; the network thread joins each with the frame's arrival here. The markers' come with
every blob frame. The smallest "arrival minus board time" of the window, over the frame chunks
and the blob frames alike, places the board's clock on this PC's (with frames off, the blob
frames alone); what stays unknown is the smallest transit of one datagram, by which this PC's
stages sit too early. The gaps between stages are waits: for the encoder, for the link, for the
decoding stage (it decodes the newest frame once the window took the picture before), for core
0 (it takes core 1's results every millisecond), for the window's next pass, and with frames on
for the markers' picture. What follows the upload or the hand-off (vsync, the compositor,
scan-out) is not measured: a dotted tail after each draw. Each stage shows its median and, as a
whisker, its slowest sample of the window (an arrow where it leaves the axis); measured stages
are solid, computed ones hatched, waits grey bands, all square-cornered; a key under the
diagram says so. Every figure is in ms with two decimals under 10 ms and one above ("<0.01" for
what would round to nothing).

The samples are of one configuration: the board's generation (mode and encoding) and which
ways are on (frames sent, detection). When it changes the window starts again and the heading
says "Collecting data" until it is full; a sample from before the change is never taken (the
board's state names its last timed frame for ever with frames off, and that frame is taken
once). A way that is off keeps its row and says why ("Frames off", "Detection off", "No
detection in this mode", "Waiting for ...").

The ribbon has three rows on one time axis in ms: the sensor (exposure, readout), the image and
the markers, each starting where the readout feeds it. Each stage is a bar with its name and
median above it, or below it where the names would collide, and a leader to the bar; waits are
named "wait" where they are wide enough. On the right each way's latency: the capture, the
picture sent to the GPU (or its last stage measured so far), the markers received here and when
they were drawn. Under the axis, the frames that start meanwhile (numbered, one per sensor
period) and the way's latency in frame periods. The axis is a round length (ticks of 1, 2 or 5)
a twentieth longer than the content: it grows at once and shrinks only after three snapshots in
a row would fit four fifths of it.

Every bar and wait has a short tooltip (what the stage is, its median, slowest and start; for
Detect, core 1's strip figures, in red when not zero or over), and is a node of its own for the
screen reader and the `egui` tools (`Image: Send`, `Wait before Image: Draw`).

Measured 2026-11-11 on this desktop (as below, 119.88 Hz, vsync on) against the board,
`--selftest 8`, exposure 200 lines; ms, median of the last 2 s, stages in order with the
waits between them folded into the next start:

| Stream | Exposure | Readout | Encode | Send | Decode | Draw | Exposure to GPU | UI frame time mean / p99 |
|---|---|---|---|---|---|---|---|---|
| crop 1280x800 JPEG q90, 120.049 Hz | 1.82 | 7.28 | 5.99 | 1.27 | 0.40 | 0.38 | 26.2 | 0.42 / 0.64 |
| crop 1280x800 JPEG q90, 153.984 Hz | 1.52 | 6.07 | 5.99 | 1.20 | 0.38 | 0.38 | 26.7 | 0.42 / 0.65 |
| binned 640x400 RAW8, 250.105 Hz (link-bound, 41.7 fps) | 1.82 | 3.64 | | 22.02 | | 0.25 | 28.4 | 0.27 / 0.48 |

In the JPEG runs about 8 ms of the latency is the decoded picture waiting for the window's next
pass: the decoding stage decodes the newest frame as soon as the window took the previous
picture, so a picture is shown one display refresh after it is ready.

Measured 2026-11-21 on the headless compositor (software rendering, so the draw and the waits
for it say nothing about the desktop) against the board, crop 1280x800 RAW8 at 120.049 Hz,
automatic exposure (19 lines), one IR marker; ms after the start of the exposure, from the
diagram's summary:

| Stream | Detect | Measure | Markers here | Image to GPU | Core 1 per strip, longest |
|---|---|---|---|---|---|
| JPEG q90 | 0.65 to 7.53 | to 8.19 | 8.8 | 37.3 | 17 strips of 48 lines; detect 0.21, held 0.24 of 1.53 |
| frames off | 0.63 to 7.52 | to 8.18 | 8.8 | | detect 0.19, held 0.21 of 1.53 |

The markers are here about 1.3 ms after the end of the readout (7.45 ms). Of that, 0.7 ms is the
measure on the assembled frame, and the rest is the wait for core 0's next millisecond and the
send. With detection on, the image's encode starts about 0.5 ms later than with it off, because
core 0 gets the frame at the same hand-off, after the measure.

## Screen target

A screen (an iPad) held in front of the camera shows a page that draws simulated markers:
Gaussian spots, white on black. The viewer calibrates where the screen lands on the sensor,
then compares the board's blobs with what the page drew, frame by frame, live.

```sh
cargo run -p poc-viewer --release -- --target      # or the "Serve screen target" switch
sudo tailscale serve --bg --https=443 http://127.0.0.1:8765   # reach it from the tailnet
```

The viewer serves the page on `127.0.0.1:8765` only (`--target-listen ADDR`). Another device
reaches it through a reverse proxy: `tailscale serve` gives
`https://<host>.<tailnet>.ts.net/` on the tailnet only (not Funnel). HTTPS also gives the page a
secure context for its screen wake lock. `tailscale serve --https=443 off` stops it. The page
connects back on its WebSocket (`/ws`, JSON messages, `src/screen_target/link.rs`) and reconnects
by itself. One page at a time: a new one replaces the old.

**The page.** A black full-window canvas at the device's pixel ratio. **Double tap toggles
full screen** (double click on a desktop). It holds a screen wake lock where the browser has
one. It shows a small status line (connection, viewport, frame rate) only until the viewer
first shows something, and while it is disconnected. Spots are drawn in linear light (the
Gaussian's profile, gamma-encoded), so the light the screen emits is Gaussian. It reports
every frame it draws: its markers in screen (CSS) pixels and the animation frame's time. Its
clock is mapped to the viewer's by the fastest ping of the last 20 s. On iPadOS, Safari draws
at 60 Hz even on a 120 Hz screen unless Settings > Apps > Safari > Advanced > Feature Flags >
"Prefer Page Rendering Updates near 60fps" is off (and not in Low Power Mode); the rail shows
the rate the page measures.

**Calibration** (`Calibrate`; frames and detection on). First the Gray code: the camera is set
to the mode's longest exposure at gain 1, automatic exposure off, so each frame integrates whole
refreshes of a backlight driven by PWM (a short exposure shows the PWM as bands through the
rolling shutter). The page shows white, black, then each bit of the Gray code of the screen's
columns and rows with its inverse, coarsest first, each the mean of 4 frames whose exposure
starts 150 ms after the page drew it. Every sensor pixel that sees the screen (white above black
by 24 levels) decodes the bits it resolves, from the top down to the first unclear one: stripes
of one or two CSS pixels blur to grey through a lens. Each axis keeps the bits 60 % of those
pixels resolve, and a pixel then sees the middle of a band of screen pixels. A homography
fitted to them (outliers dropped) is the coarse model: the bands' quantisation averages out
over thousands of pixels. Then the dots: the camera's settings back as they were, detection on
a manual threshold of 32 (8-bit) and an area of at least 4 pixels, which the dimmest dot at the
lens's edge still clears. The page shows a grid of Gaussian dots (FWHM 8 sensor pixels, at most
96) over the visible area in groups of 8, each spread over the view. The board measures every
blob of a frame on core 1 after the frame, and with many it falls behind the next frame's
strips. The detector measures each group over 20 frames (after 1.5 s for the first, 0.25 s for
the next); a dot found in 15 of them counts. Once the first group has settled, the exposure and
gain are held (automatic exposure off) so that the dots' flux compares from group to group. The
model, a homography then radial distortion
(k1, k2) about the sensor's centre, is fitted to the dots by Levenberg–Marquardt. The
distortion is fitted only when the dots reach 0.55 of the half-diagonal from the centre. A
second fit drops the dots off by more than max(0.5 px, 4 x the median). The **vignetting** is
fitted from the same dots, all drawn alike: `ln(flux)` as a smooth function of the place on the
sensor (1, x, y, x², xy, y², r⁴ about the centre; at least 20 dots). It is the lens's
vignetting and the screen's falloff with the viewing angle together. Then the camera and
detection settings go back as they were and the page goes dark, as they do when the calibration
fails. The rail shows the dots fitted and shown, where the model holds (the farthest dot), the
residual, the share of the sensor that sees the screen and that decoded the Gray code (and the
bands' size), the scale, the rotation, the distortion and the brightest over the dimmest dot. A
change of the page's viewport (entering full screen does) or of the sensor window makes it
stale: calibrate in full screen.

**Compensate vignetting** (on by default, applies at the next start): a screen can only dim,
so the page draws each marker at the level (linear light) that brings it down to what the
sensor sees where the light falls off most, the 5th percentile of the fit over the calibrated
area; a marker where it falls off more stays white. The page reports each marker's level.

**Scenes** (sizes are the FWHM on the sensor, speeds in sensor pixels per second; the page
places them through the model): **Static** (N markers on a grid), **Lissajous** (N markers,
each in its own column, up to the speed set), **Speed sweep** (one marker back and forth, 50
to 6000 px/s over 30 s on a log scale, again and again) and **Random walk** (2 to 10 markers,
the count drifting; smoothed random-walk velocities and sizes from 2 to 20 px; a marker that
leaves the view is replaced by one entering at another place of its edge).

**The check.** A detected frame's exposure (its middle, on the viewer's clock through the
board's clock offset) saw the page's latest frame drawn at least the **delay** before. The delay
is the display's latency plus what the clocks do not see. It is fitted once a second over the
last 4 s while markers move (0 to 300 ms); a still scene needs none. Markers are matched to
blobs nearest first within a gate (twice the FWHM, at least 6 px, plus a frame period's
motion). A marker within 3 sigma of the sensor's edge is counted apart. The rail shows, over
the last 10 s: frames compared and exact (every marker found, no extra blob), markers found
and missed, extra blobs, markers at the edge found, the position error (RMS, p95, max, mean
offset), the blob's width over the drawn sigma, the **blob brightness spread** (the coefficient
of variation of each blob's flux over its marker's drawn sigma squared, relative to its frame's
mean, so the exposure's changes drop out), the delay and, for the sweep, the figures per
speed (pixels per frame period). Totals since the scene started follow. With **Show screen
target** the picture shows the outline of the page's viewport on the sensor and each drawn
marker as a ring of twice its sigma joined to its blob; a missed one is red, one at the edge
dashed. Each is an accessible label (`Drawn marker N: ...`).

**Without a screen.** `--fake --fake-screen`: the fake camera films a simulated screen
(`target::sim`) instead of its markers scene. It shows whatever the connected page reports,
each frame lit 40 ms after the page drew it, seen upside down at about 4.5 sensor pixels per
CSS pixel through a barrel-distorting lens that vignettes (`exp(-q²)`, `q` the distance from
the centre over the half-diagonal: 0.37 in the corners). Its CSS pixels from about (300, 270)
to (595, 460) on a 1280x800 window. Open the page in any browser at a viewport of at least
600x470 CSS pixels. Measured that way on 2026-11-22 (headless, the page in headless Chromium):
the calibration recovers the model to 0.001 px RMS over 60 dots (k1 -0.0400, k2 0.0100 against
-0.04, 0.01); a random walk finds 99.7 % of the markers, no extra blob, error RMS 0.2 px
(markers crossing one another merge into one blob), and the blob widths match the drawn sigma
(0.99). With the vignette, a static row of 3 markers spreads 24.0 % in brightness
uncompensated and 2.7 % compensated.

## Measured on the real camera

2026-11-10, this desktop (NVIDIA RTX 3080, 3840x2160 at 119.88 Hz, native Wayland, vsync on),
the board running `poc-p4-stream` on `eth0`, `--selftest 8` (measured over the last 6 s),
every window at its fastest rate (96 MHz), gain 8x, display gain 8 (screenshots and logs in
`/tmp/poc-p4-eth/stream/desktop2/`):

| Stream | Received fps | Presented fps | Mbit/s | Dropped / cut / replaced | Board skipped | UI frame time mean / p99 | Limit |
|---|---|---|---|---|---|---|---|
| crop 1280x800 RAW8, 153.984 Hz | 11.2 | 11.2 | 92.2 | 0 / 0 / 0 | 860 | 0.43 / 0.80 ms | link |
| crop 1280x720 RAW8, 169.851 Hz | 12.1 | 12.1 | 91.1 | 0 / 0 / 0 | 947 | 0.37 / 0.74 ms | link |
| crop 640x480 RAW8, 245.850 Hz | 36.6 | 36.6 | 91.5 | 0 / 0 / 0 | 1257 | 0.43 / 0.84 ms | link |
| binned 640x400 RAW8, 302.189 Hz | 44.1 | 44.1 | 91.9 | 0 / 0 / 0 | 1550 | 0.40 / 0.72 ms | link |
| binned 320x200 RAW8, 557.874 Hz | 181.1 | 119.9 | 94.3 | 0 / 0 / 367 | 2262 | 0.37 / 0.60 ms | link (received), display refresh (presented) |
| crop 1280x800 RAW10, 131.781 Hz | 8.9 | 8.9 | 91.5 | 0 / 0 / 0 | 738 | 0.41 / 0.77 ms | link |
| binned 640x400 RAW10, 302.189 Hz | 35.8 | 35.8 | 93.1 | 0 / 0 / 0 | 1600 | 0.42 / 0.77 ms | link |

The board reported 0 capture errors in every run; the request round trip read 3.9 to 5.3 ms.
The UI never limits: under 1 ms per pass at p99 (one pass of 3.2 ms in the 640x480 run).

## Measured against the fake camera (JPEG)

2026-11-11, this desktop (as above), the fake camera in the viewer (`--fake`, loopback),
`--selftest 8` (10 for the last three), JPEG at quality 90 with automatic quality unless said;
logs and screenshots in `/tmp/poc-p4-eth/viewer-jpeg/desktop/`. The fake's frames are its
synthetic picture (about 71 kB at 1280x800 q90, more than the camera's 45 to 50 kB):

| Stream | Received fps | Decoded fps | Presented fps | Decode mean / max | Mean JPEG | Mbit/s | UI frame time mean / p99 | Limit |
|---|---|---|---|---|---|---|---|---|
| 1280x800, 120.049 Hz | 120.1 | 119.6 | 119.6 | 0.80 / 1.82 ms | 71 098 B | 69.5 | 0.44 / 0.76 ms | sensor rate |
| 1280x800, 153.984 Hz | 154.0 | 119.6 | 119.6 | 0.78 / 1.71 ms | 71 074 B | 89.0 | 0.41 / 0.60 ms | display refresh (presented); sensor rate (received) |
| binned 640x400, 302.189 Hz | 302.2 | 119.9 | 119.9 | 0.23 / 0.48 ms | 18 736 B | 46.1 | 0.32 / 0.51 ms | display refresh; sensor rate |
| binned 320x200, 557.874 Hz | 557.8 | 119.8 | 119.8 | 0.08 / 0.15 ms | 5 304 B | 24.1 | 0.30 / 0.47 ms | display refresh; sensor rate |
| 1280x800, 120.049 Hz, link 95 Mbit/s | 120.0 | 119.7 | 119.7 | 0.77 / 1.73 ms | 71 098 B | 69.4 | 0.40 / 0.54 ms | sensor rate (the frames fit) |
| 1280x800, 153.984 Hz, link 95 Mbit/s | 154.0 | 119.5 | 119.5 | 0.76 / 1.66 ms | 62 406 B | 78.2 | 0.54 / 0.81 ms | display; sensor rate (received): automatic quality settled at 88, the line 87 % busy (computed), no frame skipped |
| 1280x800, 153.984 Hz, link 95 Mbit/s, set 100 | 153.9 | 119.6 | 119.6 | 0.74 / 2.72 ms | 64 840 B | 81.2 | 0.47 / 0.79 ms | display; sensor rate (received): automatic quality settled at 89, no frame skipped |
| the same, automatic quality off | 66.5 | 66.5 | 66.5 | 1.28 / 2.44 ms | 165 472 B | 89.6 | 0.35 / 0.58 ms | link: 700 frames skipped by the fake |

No frame was dropped for a missing chunk and nothing failed to decode in any run. Decoding
never limits: it runs once per presented frame, under 2.5 ms at worst. The display shows at
most one new frame per refresh (119.88 Hz); faster sources are received whole and the
frames between two refreshes are replaced without being decoded.

## Self-test switch

`--selftest SECONDS` runs that long, measures over the last two thirds (at most 2 s of warm-up),
prints the statistics (received and presented frames per second, Mbit/s, dropped and replaced
frames, UI frame time mean / p50 / p99 / max, texture upload time, JPEG frames and their mean
size, decoded frames per second and the decode time, the board's counters and encoder over
the window, the detector (settings, frames detected and skipped, detect time, blob frames
received per second) and the one marker's statistics, round trip, the pipeline timing's last
snapshot), saves a screenshot
(`--screenshot PATH`, default `/tmp/poc-p4-eth/viewer/selftest.png`) and exits. `--no-vsync`
presents without vsync.

```sh
cargo run -p poc-viewer --release -- --selftest 8 --screenshot /tmp/shot.png \
  --size 640x400 --binned --rate 250
```

## Tests

- `cargo test -p poc-viewer`: the fake camera, the network layer and the decoding stage over
  loopback (`tests/e2e.rs`: raw frames bit-exact; JPEG frames bit-exact against the fake's
  encoder and within the codec's error of the picture; quality and automatic quality; the
  refusals; switching encodings; loss with variable-length frames; chunks that disagree with
  their frame; a board that restarts its frame numbers; only the frames taken are decoded; a
  frame that does not decode; the state's timing of the last frame sent and its join with the
  frame's arrival; the markers: blobs within 0.1 px of the true centres with a mean error under
  0.02 px per axis, each blob with its marker's ID in every frame whatever the blobs' order
  and new IDs after a generation change, detection and automatic exposure on at start, blobs
  with frames off and
  none with detection off, a manual threshold and area filter applied and echoed, the
  automatic threshold following its rule, frames cut under a threshold inside the background's
  noise lifting the automatic threshold out of it, automatic exposure bringing the brightest
  peak into its band, and the detection refusals), the checks, the JPEG header check, the address
  parsing, the markers scene, the marker statistics and the pipeline timing (unit tests: the
  image's steps chained in order, the clock offset from the fastest datagram of either kind, raw
  streams, the markers' lane with frames off and its first draw, the cut frames of the window,
  the window and the interval, the axis); the blob frames' timing in order and on the board's
  clock. `tests/target.rs`: the screen target end to end (the fake filming the simulated
  screen, the tests' page in Rust): the calibration recovers the simulated model within
  0.25 px over the sensor and turns automatic exposure back on, and the check of a Lissajous
  scene finds every marker within 0.3 px RMS and the screen's delay; still markers keep one
  ID each, and through a Lissajous scene and a random walk the IDs hold at least 10 times
  better than the blobs' place in their frame. `tests/ids.rs` (`filmed`): a camera in code
  (rendered frames on its own clock through the board's detector, measure and tracker, the
  same every run) films random walks, with frames missing and markers blinking too, and
  bounds the ID switches, the IDs moved to another marker and the gaps bridged; its ignored
  `replay` runs the tracker again over scenes recorded on the board
  (`POC_IDS_LOG=DIR` with the board test `ids`, which measures the same four scenes on the
  real board with the screen target as the known answer). No board needed. The
  throughput tests (link limit, automatic quality, missing chunks, decoding only the frames
  taken) need a quiet machine.
- `tests/board.rs`, against a real board, ignored by default. Written for
  `poc-p4-stream`. `ids` and `lens` need only the camera stream. `soak` and some
  sections of `settings` (`rtt`, `faults`, `garbage`, `jpeg_check`) use test hooks on UDP 5010
  that `cam-p4` doesn't have, and other sections ask for modes it refuses: those need the old
  firmware (its README names the commit). The board is found as the viewer finds it
  (`POC_CAMERA` overrides the address):

  ```sh
  cargo test -p poc-viewer --release --test board -- --ignored --nocapture --test-threads=1 settings
  POC_ONLY=refusals,raw10 cargo test ...   # only these sections
  POC_SOAK_SECS=600 cargo test -p poc-viewer --release --test board -- --ignored --nocapture soak
  ```

  `settings` has the sections `sizes`, `rates`, `refusals`, `brightness`, `patterns`, `raw10`,
  `stream`, `jpeg`, `quality`, `auto`, `jpeg_refusals`, `switching`, `agreement`, `rtt`,
  `faults`, `garbage`, `timeout`, `markers` and `threshold_cut`: it applies each setting, checks
  the answer against the `ov9281` driver run here (the state, or the refusal with its values),
  and for each
  accepted mode the frames: right size and layout, whole, numbers increasing, the rate at the
  host against the sensor rate and the link rate for that frame size, no capture error on the
  board; for JPEG every frame taken decodes as a baseline greyscale JPEG of the mode's size,
  the quality is applied and reported (larger files for higher quality), automatic quality
  lowers and raises the quality, the refusals carry their values, and a JPEG frame agrees with
  a raw frame of the same scene (`POC_ONLY=jpeg,quality,auto,jpeg_refusals,switching,agreement`
  runs only those). It prints one line per step and fails at the end with every failed check.
  `markers` (`POC_ONLY=markers`) needs one IR source in the camera's view: everything
  automatic settles within 5 s, then every frame has exactly one blob and the brightest peak is
  in the automatic exposure's band; every blob frame's timing is consistent (detected on strips
  that cover the frame, starting before the capture; strips' end, publication and queueing in
  that order) and its medians are printed; a manual threshold and area filter are applied; detection
  off sends nothing; with frames off the blobs come at the sensor rate less the skipped frames;
  per mode the coverage (frames detected / captured) and the detect time; and it prints the
  source's jitter (sigma x, y) over 10 s. `threshold_cut` (`POC_ONLY=threshold_cut`, any
  scene): at 1280x800 and the highest gain, a manual threshold inside the background's noise
  cuts nearly every frame; turned automatic, the frames are detected again within half a
  second (the cut frames' background lifts the threshold).
  `ids` (its own test: `... --test-threads=1 ids`) needs the screen target's page on a screen
  in front of the camera (it serves the page on `POC_TARGET_LISTEN`, default
  `127.0.0.1:8765`, and calibrates): it shows a static scene of 9 markers, 6 on Lissajous
  paths at 600 px/s, the speed sweep and `POC_IDS_SECS` (90) of the random walk
  (`POC_IDS_SEED`), and prints for each the identity figures by the board's IDs and by each
  blob's place in its frame. It fails if a still marker changes ID, if the sweep's marker
  does below 2500 px/s, or if the board's IDs are not 10 times better than the place in the
  frame elsewhere. `POC_IDS_LOG=DIR` records the matched frames for `tests/ids.rs` `replay`.
  Measured on 2026-11-22: `firmware/poc-p4-stream/README.md`, "Measured: the blobs'
  identities".
  `lens` (its own test: `POC_GO=/tmp/go ... --exact lens`) measures the lens's focal length:
  it serves and calibrates the screen target at a fixed 2.7 ms exposure (once the file
  `POC_GO` names appears, so the screen can be put in place first), then prints the
  homography and the focal length a tilted screen gives (Zhang's planar constraints with the
  principal point at the centre; CSS pixels are square, so no size or distance is needed).
  `POC_LENS_VIEWS` carries earlier views' equations to solve them together. Measured on
  2026-12-01: `host/espion-sim/README.md`, "Optics".
  `soak`
  streams for `POC_SOAK_SECS` with a mode change every 20 s, dropping and restarting the client
  and sending malformed datagrams in between. The test hooks: the CPU report, fault
  injection, a sensor stall.

## Driving it as an agent (`inspection`)

```sh
cargo build -p poc-viewer --release --features inspection
egui-headless -s 1600x1000 -p 5719 target/release/poc-viewer --fake
```

`egui-headless` (dev shell) runs it in a headless compositor with software rendering and sets
`EGUI_INSPECTION` to `127.0.0.1:PORT`; the inspection server listens there only with the
feature built in. Then the `egui` MCP tools attach to that port. Frame rates measured there say
nothing about the real display.
