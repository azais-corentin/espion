# espion-core1

The blob detector and the frame copy on the second HP core of the ESP32-P4, started bare: no
scheduler, no interrupts, no critical section and no logging on core 1. `no_std`, no heap.
RISC-V only (`riscv32imafc-unknown-none-elf`). Used by `cam-p4`.

Core 1 polls the strip reader of `esp32p4-csi` (`StripReader`) and does the stream job on each
strip: it runs the detector of `espion-vision`, copies the strip into a frame buffer in PSRAM
(`esp32p4_csi::DmaCopy`), feeds the copied rows to the hardware JPEG encoder while the frame
comes in (`esp32p4_jpeg::live`), and measures the frame's blobs once it is assembled. It
publishes one result per frame through a lock-free queue.
Core 0 keeps the strip receiver's control half, the network and everything else, and watches
core 1 through atomics.

## Rules for code on core 1

Everything reachable from core 1's entry (`runner::entry`, run by esp-hal's
`start_core1_run`) must keep to these:

- **No `critical_section`.** esp-hal's critical section on this chip is one spinlock shared
  by both cores: a core 1 that traps or is parked while holding it freezes core 0 at its next
  critical section.
- **No `log`, `esp-println`, esp-rtos, embassy or esp-hal driver call.** The logger takes a
  lock with core 0 and prints at 2 Mbaud with interrupts masked; esp-rtos and embassy-time
  take the scheduler lock; esp-hal's `SoftwareInterrupt::raise` spins on a bit the other core
  may already have cleared.
- **No interrupts.** The entry clears `mstatus.MIE` once; no peripheral interrupt is bound to
  core 1 (every driver is created on core 0).
- **Cache maintenance only through `esp32p4-cache`**, whose cross-core lock serialises the
  ROM's cache-sync calls of both cores.
- **Allowed:** atomics, `mcycle`/`minstret` and the event counters (`esp32p4-perf`), the
  strip reader (`poll`, `intact`, `release`, `release_copied`), the copier (`DmaCopy::start`,
  `poll`, `wait`, `abort`, `is_busy`: register accesses only), `esp32p4-cache` (the strip's
  invalidate, the frame buffer's invalidate, the L1 data autoload registers), the detector,
  the background sample (`espion_vision::auto`) and the refined measure
  (`espion_vision::refine`), the live JPEG encode's input side (`esp32p4_jpeg::live`: `begin`,
  `Feeding::append`, `abandon`: atomics, descriptor writes through the non-cacheable alias,
  2D-DMA and JPEG register writes), and PIE through core 1's own token.
- **Traps** go to the crate's own vector (`core1_trap`, in RAM, no stack): it stores
  `mcause`, `mepc` and `mtval` and waits for ever; core 0 reports them. esp-hal's default
  path would `panic!` and print from core 1.
- **PIE:** core 1 enables its own token at its entry (`Pie::enable`: per-core flag, per-hart
  CSR 0x7F2). A `Pie` is neither `Send` nor `Sync`, so core 0's token cannot reach core 1.
- **Check every build:** walk the call graph from the entry (below); it must reach no
  reference to `CRITICAL_SECTION`, `SCHEDULER`, `esp_println`, `raise`, `log::`, esp-rtos or
  embassy, no indirect call, and no ROM cache call outside `esp32p4_cache`.

## API

| Item | Side | What |
|---|---|---|
| `start(cpu, det, scratch, skip, copy) -> Option<&'static mut Core1>` | core 0, once | Paints core 1's 16 KiB static stack, then starts core 1 (`CpuControl::start_app_core`) with the detector `det`, a blob scratch for frames whose result could not be queued, the dark skip (`SkipChoice::Pie` or `Scalar`) and `copy`, the `DmaCopy` of the strip copies (`None`: nothing is copied). The `AppCoreGuard` lives in a static and is never dropped (dropping it parks core 1, possibly inside the cache lock) |
| `Core1::hand_over(CsiStrips) -> Option<StripControl>` | core 0 | Splits the strip receiver, copies the `StripReader` into core 1's two-slot mailbox (core 1 uses it in place) and returns the control half. `Core1::wait_mailbox(timeout)` (async) before a second one |
| `Core1::set_stream(&StreamRun)` | core 0, strip path stopped | The next run: width, height, format, row bytes, rows of a full strip, the frame buffers (`FrameBuffers`: base, stride, count up to `MAX_FRAME_BUFFERS` = 8, bytes per frame), late-strip limit (one strip period), `budget_cycles`, the L1 data autoload, a run number echoed in the results |
| `Core1::set_detect(&StreamDetect)` | core 0, any time | The detection settings, taken at each frame's first strip: on or off, threshold (clamped to the format), the background its blobs are split above by their peaks (or none: connected components), area bounds, most blobs measured (up to `MAX_SPOTS` = 128), a serial echoed in the results |
| `give_frame(index)` | core 0 | Puts a frame buffer in the free set: each buffer once at the start, then each one a result handed over, once core 0 is done with it. A buffer the live JPEG encode still reads goes back once that encode ended too |
| `release_encoder(index)`, `live_frame() -> LiveFrame` | core 0 | The live JPEG encode's hold on the frame buffer core 1 bound to it, ended once the encode ended or was cancelled; the bound frame: run, frame number, buffer, and in core 1's cycles its first and last feed and its capture (the last strip's bound) |
| `Core1::abort_stream() -> u32`, `Core1::stream_idle(req)` | core 0 | Asks core 1 to drop what it holds (below); `stream_idle` says it has: no buffer held, no copy running |
| `FrameResult`, `Core1::pop_with`, `Core1::dropped` | core 0 | One frame's result, read in place: frame and run number, the frame buffer handed over (`NO_BUFFER` if not copied), `detected`, `cut`, the detection serial, threshold and format; the blobs (up to `MAX_BLOBS` = 256), the detector's counters, the background (`Option<Background>`) and each kept blob's refined measure (`spots`, `spot_blob`); the detector's cycles and instructions, the refine cycles (the frame end's invalidate and every blob's measure, over all its loop turns), late strips, the longest start latency, per strip the hold, the detector's time and the wait for the copy, the lead (core 1's start on the first strip to the last strip's bound, 0 if later), the last strip's hold; whether the live JPEG encode got every row (`jpeg`) and its longest feed after a strip (`feed_max`). `dropped`: results lost to a full queue |
| `age(then)` | core 0 | Cycles since a core-1 `mcycle` reading, as of core 1's last loop turn |
| `Core1::stack_unused()` | core 0 | Bytes of core 1's stack never written since `start` painted it |
| `health(&mut last_heartbeat) -> Health` | core 0, about once a second | Core 1's trap record, then whether its heartbeat moved since the last call; a trap or a stall is logged (`Alive`, `Trapped`, `Stalled`) |
| `heartbeat`, `trap`, `report_trap`, `report_dead` | core 0 | What `health` is made of: the turns of core 1's loop, its trap record (`Trap`), and the log line of a trap and of a stall |
| `copy_counts` | core 0 | Frames not copied (no free buffer) and failed copies |
| `spsc` | both | Single-producer single-consumer queue on two atomic indices, overwrite-never (a full queue counts a drop), items filled and read in place (`push_with`, `pop_with`); a slot can be reserved, filled over several steps and published later (`reserve`, `reserved`, `commit`) or given up (`cancel`) |

Core 1's loop: take a new reader from the mailbox if core 0 posted one (the frame in work is
dropped), handle an abort request, poll; on a strip do the stream job and release the strip;
without one, measure the next blob of a frame waiting for its measure, or wait 10 us (polls
share the L2MEM bus with the DMA). Its heartbeat counts the turns.

### The stream job

- **First strip of a frame** (row 0): the detection settings of `set_detect`, a buffer
  claimed from the free set (none free, or no copier: the frame is detected but not copied,
  `NO_BUFFER`), the detector and the background sample begun. A frame still open is
  abandoned.
- **Strip age** counts from a lower bound of the end of the strip's block (`strip_bound`):
  the reader's (`StripRef::queued_at_cycles`), or, if later, the previous strip's bound plus
  this strip's rows at 15/16 of the line time (from the late-strip limit). Time the strip lay
  done before core 1 took it counts against its budget.
- **Each strip:** the copy of the strip to its rows in the frame buffer started first (one DMA
  block). With detection on, the background sample over the whole strip, then the detector in
  one bounded call (`push_rows_until`, `espion-vision` README) while the copy runs: it stops
  at a row boundary once the strip's age passes `budget_cycles` less the detector's longest
  step, the larger of one worst-case row (width x 160 cycles) and one skip over the strip (1
  cycle a byte). Stopped short, detection stops for the rest of the frame; the frame is still
  copied, the background sample still takes its other strips (so the result has the whole
  frame's background, for core 0's automatic threshold) and its result says `cut`. Once the
  strip is past half its budget the detector's stop check also polls the copy. Then the wait
  for the copy (at most 4 ms; a failed copy counts in `copy_counts` and the frame goes out as
  not copied) and the release.
- **JPEG feed**, after the release (never inside the hold): if core 0 armed a live encode
  (`esp32p4_jpeg::Encoder::arm`) and the frame has its buffer and no failed copy, core 1
  binds the encode to the frame at whichever strip it is on (`live::begin`; a frame of
  another size or RAW10 is given up at once) and appends every whole 8-row band copied so
  far, then each strip's; the last strip appends the rest of the frame. One band slot is kept
  for the end: with one left, bands wait for the last strip. While the encode is bound its
  buffer has two holders, core 0's result and the encode: the second to let go puts it back
  in the free set (`give_frame`, `release_encoder`).
- **Release:** a strip whose copy ended while it was still intact (`StripRef::intact`) is
  released with `release_copied`. If the DMA lapped it after that (`Released::Lapped`), the
  frame goes on, without detection for the rest of it (`cut`). Any other strip released
  `false` (lapped, or the run stopped) abandons the frame and its buffer goes back; a live
  JPEG encode bound to it is abandoned too (`live::abandon`), and core 0 counts the frame as
  skipped by the encoder.
- **Last strip:** a result slot reserved in the queue (a full queue: counted as dropped, the
  buffer goes back), the detector's `finish`, the background, the frame buffer's cache lines
  invalidated. If the frame was detected and has blobs, the kept ones (area bounds, at most
  the settings' limit) are measured on the frame (`espion_vision::refine`), one per loop turn
  between strips; the result is published after the last, else at once. Publishing hands the
  buffer to core 0.
- **A frame still being measured when the next frame ends** is published first, with the
  blobs measured so far: measuring the rest there would hold the new frame's strips past
  their budget. Core 0 counts the rest as dropped.
- **Abort** (`abort_stream`, and a new reader): between two strips or two blobs core 1 waits
  for the copy in flight (at most 4 ms), drops the frame being assembled and the one being
  measured (its reserved slot given up, a live encode bound to it abandoned), gives their
  buffers back, then acknowledges.

The L1 data autoload registers exist once for the chip (the L1 data cache is shared): while a
run has the autoload on, core 1 owns them and the firmware on core 0 must not write them.
Core 1 sets one section over the strip it reads and turns it off (waiting until no fetch is
in flight) before it releases the strip.

## Build and test

```sh
cargo build --release && cargo clippy --release     # in this directory (target in .cargo/config.toml)
rustc --edition 2024 --test src/spsc.rs -o /tmp/spsc-test && /tmp/spsc-test   # host tests of the queue
```

The call-graph walk of a firmware that uses the crate, after `cargo build --release` in `firmware/cam-p4`:

```sh
export LLVM_OBJDUMP=$(nix build --no-link --print-out-paths nixpkgs#llvm)/bin/llvm-objdump
tools/walk.py ../cam-p4/target/riscv32imafc-unknown-none-elf/release/cam-p4   # --list: every function
```

It follows every call from core 1's entry and fails if one reaches what the rules forbid, or its
variables. It names the ROM functions called: `memset` (0x4fc00268), `memcpy` (0x4fc0026c), and from
`esp32p4-cache` `Cache_Get_L2_Cache_Line_Size` (0x4fc003cc) and `Cache_Invalidate_Addr` (0x4fc003e4).

## Measurements

On the dev board, in the READMEs of the two proofs of concept: `firmware/poc-p4-eth/README.md`
("Detector on core 1": detector timing, traps, stalls, laps, cache contention) and
`firmware/poc-p4-stream/README.md` ("Detection on core 1", "Co-load", "Encoding during the
readout").
