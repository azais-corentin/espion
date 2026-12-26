# espion-vision

Marker blob detector for the espion camera: it finds the bright blobs in RAW8 or packed
MIPI CSI-2 RAW10 mono frames and returns, per blob, the centroid of its light above the threshold
in 1/256 pixel, that light, the area, the bounding box and the peak value; `refine` gives each
blob's spots from it (centre, width and flux: a bright one's from those sums, a dim one's measured on
the frame; two for markers that touch, none for light that is no spot), and `track` gives
each measured blob an ID that it keeps from frame to frame for as long as it is the same
marker (`Tracker::update` with the frame's capture time; constant-velocity prediction, gated
nearest-first association, coasting through missed frames, markers merged into one blob
kept apart; integer arithmetic, about 8 KB for `DefaultTracker`'s 96 tracks; the module's
documentation has the rules, `docs/protocol.md` "Identities" what a host can rely on). It
also holds `synth`, the deterministic synthetic frame generator that the tests use, and
that the board benchmark used (`firmware/poc-p4-eth/README.md`).

- `no_std`, no heap, no dependency by default: it builds and tests on the host.
- Fixed capacities as const generics: `Detector<RUNS, COMPS, BLOBS>`. `DefaultDetector` is
  `Detector<256, 256, 256>` (256 runs per row, 256 live components, 256 blobs per frame).
- `Detector::new` is a `const fn`, so the detector can live in a static (`DefaultDetector`
  takes about 31 KB, too much for most task stacks).
- `Blob::ends_within(rows)` says whether a frame whose detection stopped after `rows` rows holds the whole
  blob: one that reaches the last of them may go on below, and its centre is then its upper part's.

## Usage

```rust
use espion_vision::{Blob, DefaultDetector};

fn detect(det: &mut DefaultDetector, frame: &[u8], width: u16) -> usize {
    let mut out = [Blob::default(); 256];
    // Whole frame at once:
    let n = det.process_frame(frame, width, 128, &mut out);
    // Or strips of whole rows as they arrive (same blobs, same order):
    det.begin_frame(width, 128);
    for (i, strip) in frame.chunks(64 * width as usize).enumerate() {
        det.push_rows(strip, (i * 64) as u16);
    }
    assert_eq!(det.finish(&mut out), n);
    n
}
```

RAW10 frames use `begin_frame_raw10` / `process_frame_raw10` with a 10-bit threshold;
`raw10` holds the packing.

`Detector::set_split(Some(Split { background, min_area }))` splits the blobs of the frames
begun next by their peaks. The frame is also cut at up to 5 higher thresholds, each twice as
far above `background` as the one before. A blob that holds two or more blobs of the next
threshold that count as peaks (peak at least 5/4 of that threshold above the background, at
least 3 pixels and `min_area`) is replaced by them, each cut the same way in turn. Two
markers whose light touches come out as two blobs when the dip between them is below 2/5 of
the lower peak, and never when it is above 4/5. Each blob's centroid, area, peak and
`sigma` are those of its own component. A blob that holds a single such peak is that peak alone
when it stands on a dim patch, as a marker on a shiny floor does: the peak at least 4 times
the blob's threshold above the background, and the blob's `sigma` more than 5/4 of the peak's or
its area more than 3 times the peak's. The higher thresholds read a row's bright runs
again, at most the row's pixels in all: a run past that counts whole for the next
threshold, so in a row with that much light peaks may stay together. Their runs share the
row's run capacity with the frame's own.

`Blob::sigma` (1/32 pixel) is the blob's size as a Gaussian's: `sigma² = light / (2π ×
height)`, with the light the sum of its pixels above the background and the height its
peak above its threshold (`spot_sigma`). For a Gaussian spot it is the spot's sigma
whatever the threshold cut off.

The dark skip is a trait, `Skip`, passed to each call (`push_rows_with`,
`process_frame_with`, `process_frame_raw10_with`) rather than stored in the detector, so a
vector skip can hold a per-core token that is not `Send` while the detector lives in a
static. `Scalar` is the portable skip and the reference; the calls without `_with` use it.
Any skip that keeps the contract in `skip.rs` gives the same blobs.

`push_rows_until(skip, rows, first_row, stop)` is `push_rows_with` that can stop early, at a
row boundary, for a caller with a deadline (core 1 must give each strip back to the DMA in
time). It asks `stop()` before each row it scans and before each jump of the skip over dark
rows, returns at the first `true`, and says how many rows it did (those the skip passed
included). Between two questions it does at most one row (scan, labelling, end of row) or one
skip jump over at most the rest of `rows`, so the work after the last `false` is bounded by
one row's worst case (every other pixel bright) or one skip over `rows`, whatever the pixels.
Pushing the remaining rows afterwards continues exactly where it stopped (bit-identical blobs
and `Stats`); rows never pushed count as dark, as any gap does. With a `stop` that never
answers `true` it is `push_rows_with`, which is built on it.

## Automatic threshold

`auto` picks the threshold of the next frame from the current one, integer math only:

- `sample_raw8` / `sample_raw10` add every 4th pixel (`x % 4 == 0`) of every 16th row
  (`row % 16 == 0`) to a `Histogram` (256 bins, 8-bit units; RAW10 on the top 8 bits).
  Strips of whole rows give the same histogram as the whole frame; pass each strip's first
  frame row. A 1280 x 800 frame gives 16 000 samples.
- `Background::from_histogram` gives the median and `sigma = p84 - p50`, a robust spread
  taken on the bright side; the few marker samples barely move either.
- `threshold_raw8(bg)` is `median + max(6 * sigma, 12)` in `1..=255`: the noise floor.
  `threshold_raw10` is 4 times it (`4..=1020`), which selects the same pixels on their top
  8 bits. It does not follow the brightest blob: a marker's peak depends on its size, and
  a threshold at half the brightest peak loses every marker less than half as bright
  (`firmware/poc-p4-stream/README.md`, "Measured: the noise-floor threshold and the split
  by peaks"). The split by peaks (`set_split` with `bg.median`) keeps a bright marker's
  skirt from joining its neighbours instead.

## Order

`order::Brightest` gives a frame's blobs the brightest first, for a caller that may run out of time while
measuring them: in the detector's order the markers low in the picture would be left out.
`order::same_light` tells whether a measured spot is one measured before (centres less than a pixel apart): the
measure of a dim blob next to a marker can move onto the marker.

## Refinement

`refine_raw8` / `refine_raw10` turn a blob into its spots (`Spots`, a slice of none, one or two
`Spot`): centre in 1/256 pixel (pixel centres at integer coordinates), `width` (the spot's
sigma, 1/256 pixel) and `flux` (light above the background, frame units). Integer math only, so the
board and the host agree bit for bit. The frame is in PSRAM on the board, and core 1 cannot
stop in the middle of a blob, so as little of it is read as the blob needs:

| Blob | Measure | Pixels read |
|---|---|---|
| Bright: its peak at least 8 times its threshold above the background, or saturated | The detector's sums | None if it is round; its bounding box two or three times if not (at most 96 a side and 4096 in all), to see whether it is two markers |
| Dim, `sigma` up to 4 px | Gaussian-weighted on the frame (below), if it stands out | A square of 8 `sigma` + 3 px, at most 35 × 35 |
| Dim, wider | The detector's sums, if it stands out | 64 |

**The sums.** Each pixel weighs 1 at the threshold and one more for each level above it, so a pixel
that crosses the threshold does not jump the centroid. What the threshold cuts off a spot of 8
times its height is a ring of little light, and a saturated spot says no more in its middle than its
edge does. They take nothing from a neighbour's light, which a window reaches. `width` is then
`Blob::sigma`: a disc of radius `R` gives about `R / √2`.

**Two markers that touch** (`touching`). Saturated discs that touch have no dip between them for the
split by peaks, but their shape has a waist. Of a bright blob that is not round by its bounding
box (longer than wide by a quarter, or less than 3/4 of the box filled), the pixels at half the peak
or more are laid along their principal axis, and the width across it is counted for each pixel of
length. At a waist of 5/6 or less of the widest place on either side, and at least a pixel
narrower, the blob is two spots if each part is at least 3/4 as long as it is wide. The halves of one
marker behind a finger or a cable are shorter, so it stays one. Three markers in a row come out
as two spots.

**Light that is no spot.** Where a glow (a lamp's light on the floor, a flare in the lens) lifts the
picture close to the threshold, its crests pass it. A dim blob must therefore be above what is around
it by what the threshold asks above the frame's background: the median of the window's
perimeter, or for a wide blob of 64 pixels 3 px outside its bounding box. A peak split off
another has shown itself by the dip around it, and is not asked.

**On the frame.**

1. Window sigma `s` from the blob: `Blob::sigma`, 0.75 to 4 px. The square of half-size
   `ceil(4s) + 1` around the blob's centroid is read from the frame once into a
   stack buffer; the rest works on it.
2. Background: the median of the pixels on the perimeter of that square, selected with
   two 32-bin counts (no sort).
3. From the blob's centroid, iterated Gaussian-weighted centroid over the square of
   half-size `ceil(4s)`: weight `(value − background) × exp(−d² / 2s²)`, not clipped. Each
   step moves twice the weighted mean offset (at most 1 px): one step lands on a Gaussian
   spot of width `s`, and the centre of any symmetric spot is the fixed point whatever `s`.
   At most 8 steps, until a step is below 1/512 px.
4. `width`, from the last step's pass (its estimate is within 1/512 px of the result):
   the Gaussian-weighted second moment `m = Σ w d² / Σ w` (same weights `w`, unclipped,
   x and y averaged). A Gaussian spot of sigma σ under the window gives
   `m = σ² s² / (σ² + s²)`, so `σ² = m s² / (s² − m)`, less the 1/12 px² of the pixel's own
   width. For any other profile it is the sigma of the Gaussian with the
   same weighted moment. `m ≤ 0` gives 0, `m ≥ s²` (far wider than the window) or a width
   past 255 px `u16::MAX`. `flux`: the unweighted sum of value − background over that
   window, at least 0.

The weights are separable (`gx(dx) · gy(dy)`, built once per step from an
`exp` table), so a step is one pass over the window with four `i32` multiply-adds per
pixel (15 RV32 instructions in the loop), plus about 45 instructions per column and 90 per
row; divisions are 32-bit (two per step); no `i128`, no 64-bit division, no sort.

Every window is clipped to the frame (a spot within 4 widths of the edge may be biased
towards the inside), to the rows given, and to the buffer (an estimate that moves more than
1 px from the blob's centroid loses the far columns).

Measured by the tests, at 64 sub-pixel phases each, noise-free: the sums, for Gaussians of σ 1 to
4 px, one clipped at 255 and discs of radius 2.5 to 24 px, within 0.012 px; on the frame, Gaussians
of σ 1 to 4 px within 1/256 px (the output step) and `width` within 0.4 %. With 2 DN read noise
and shot noise at σ 1.5 px, peak 220: 0.020 px rms per axis by the sums, 0.021 on the frame. Touching
saturated discs of radius 3 to 12 px, in 24 directions: each centre within 0.5 px; the smallest
(3 and 4 px) are told apart in most directions, the others in all.

On recorded pictures of three cameras (640 × 400, a wand of four balls in a room with a shiny floor,
450 pictures, on the host): the median frame has 310 to 5510 pixels read for its blobs, where
measuring every blob on the frame read 2620 to 23 790; the costliest blob 3182 against
33 856; the measure takes a fifth of the time or less in most views, a third at most. Not timed on the
board yet.

## Cargo features

| Feature | What |
|---|---|
| `pie` | `impl Skip for esp32p4_pie::Pie` (crate `firmware/esp32p4-pie`): the PIE dark skip of the ESP32-P4, 16 bytes per load. The impl is compiled for `target_arch = "riscv32"` only; on the host the feature builds the dependency's encoders and adds nothing, so `cargo test --features pie` runs the same tests. The token comes from `Pie::enable()` on the core that runs the detector; pass `&pie` to the `_with` calls |
| `ram` | The hot functions (`push_rows_with` and `push_rows_until` with the strip loop, `link`, `end_row`, `emit`, `finish`, the centroid division; every function of `refine`) in `.rwtext`, which esp-hal's linker script places in internal RAM; with `pie`, the PIE kernels too (`esp32p4-pie/ram`). No effect on the host. Every linked instance of the generic functions moves (one strip loop per `stop` closure type): about 9.3 KB for the Pie path (measured before `push_rows_until`). `Scalar`'s skip methods stay in flash: beside PIE they are only the fallback of a chip without it. Measured on the ESP32-P4 in `firmware/poc-p4-eth/README.md`, "Hot code in RAM and Zb/Zcb" |

## Algorithm

- A pixel is foreground when its value is `>= threshold`. Foreground pixels are grouped into
  8-connected components: each row is scanned into runs of foreground pixels, each run is
  linked to the runs it touches in the row above, and touching components are merged with
  union-find. A component whose runs stop is finished at once and its slot reused, so only
  the components crossing the current row are held.
- With no run open, the scan asks the skip where the next bright pixel can be: an offset
  with no bright pixel before it and one within the next 64 bytes (RAW10: 80 bytes, 64
  pixels), unless the row ends. From there it reads exactly (a SWAR test on aligned words
  that tells whether any byte of a `u32` is `>= threshold`, then pixel by pixel in the
  words that pass) until a dark word with no run open once a bright pixel or the window
  was passed, then asks the skip again. `Scalar` tests 64 bytes at a time on the OR of
  their 16 words, then each word of a block that passes (the OR of dark bytes can pass).
  RAW10 runs the same test on the top 8 bits (low-bit bytes masked out), 80 bytes at a
  time, and the scan tests each group of four pixels exactly.
- While no component crosses the row above, dark rows change nothing but the row counter,
  so the skip runs once over the rest of the strip (the rows of one `push_rows` call are
  contiguous) and row by row work resumes in the row of its answer, from the answer. A
  dark strip costs only the skip; there is no work per dark row.
- One `push_rows` call runs one strip loop, built per pixel format and threshold class (no
  format test per row), with the scan state in locals and the two run buffers swapped by
  reference. A row with no run, under a row with no run, skips the labelling.
- Blobs come out in the order in which their last row was seen, the same for a whole frame
  and for any split into strips.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets
cargo test
# For the ESP32-P4:
cargo build --release --target riscv32imafc-unknown-none-elf
cargo build --release --target riscv32imafc-unknown-none-elf --features pie
```

`cargo test` runs the detector's unit tests, the `synth`, `auto` and `refine` tests, the
skip's tests against a byte-wise statement of its contract, and a randomised equivalence test
(`src/equivalence.rs`): fixed seeds, widths 4, 36, 64, 72, 320, 640, 1280 and 1288,
heights 1 to 24, 0 to 64 blobs of radius 1 to 12 anywhere in the frame, thresholds over
the whole range, RAW8 and RAW10, random buffer alignments and random strip splits, and
skips that answer as `Scalar` does, at the start of the window-sized block holding the
bright pixel (as a vector skip does) or as early as the contract allows; each frame is
compared with an 8-connected flood fill (`src/reference.rs`) blob for blob and in order.
The same strips also go through `push_rows_until`, stopped after a random number of
answers and resumed until done, and must give the unbounded `Stats` and blobs. On rows of
1280 pixels where every other pixel is bright (shifted by one each row), `push_rows_until`
must do exactly one row per `false` (two questions before the first row) and resume to the
same result.

## Measured

The timings on the ESP32-P4 (synthetic and live frames, whole frames in PSRAM and strips in
internal RAM) are in `firmware/poc-p4-eth/README.md`.
