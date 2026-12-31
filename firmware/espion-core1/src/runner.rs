//! The runner: core 1's entry, trap vector and loop, and core 0's handle on it ([`Core1`]).
//! Measured on the dev board: `firmware/poc-p4-eth/README.md`, "Detector on core 1", and
//! `firmware/poc-p4-stream/README.md`, "Co-load".
//!
//! # How core 1 starts (esp-hal 1.3, `system/multi_core`, `soc/esp32p4/cpu_control.rs`)
//!
//! - [`start`] calls `CpuControl::start_app_core` with a 16 KiB static [`Stack`]. esp-hal moves
//!   the closure to the bottom of that stack, hands the ROM the boot address `start_core1_init`,
//!   enables core 1's clock and releases its reset and its stall.
//! - There core 1 sets `gp`, turns the FPU on (`mstatus.FS`, `fscsr`), loads `sp` from the
//!   stack top, enables the branch predictor (`mhcr`), clears the ROM boot address, writes
//!   the stack guard word 60 bytes above the stack bottom and arms a data watchpoint on it
//!   (`stack-guard-monitoring` is on by default), then sets up its interrupts: `mtvec` = the
//!   shared `_vector_table` in CLIC mode, esp-hal's interrupt between the cores, and
//!   `mstatus.MIE`. `start_app_core` returns once that is done. No peripheral interrupt is mapped
//!   to core 1 (every driver binds on core 0).
//! - Then it runs the closure, which never returns.
//! - The returned `AppCoreGuard` parks core 1 when dropped, through the interrupt between the
//!   cores. Core 1 no longer takes it ("What the entry does", step 1), so the drop would wait for
//!   ever: the guard lives in a `static` ([`Core1`]) and is never dropped. For the same reason
//!   nothing may call esp-hal's `CpuControl::park_core` or let its flash driver park core 1; a
//!   flash write takes [`stall`] instead.
//!
//! # What the entry does before the loop
//!
//! 1. Clears `mstatus.MIE` once, whatever the ROM left: no interrupt is ever taken on core 1.
//! 2. Points `mtvec` at [`core1_trap`] (keeping the CLIC mode bits), its own trap vector. The
//!    default path for an exception is `_vector_table` → `_start_trap` → esp-hal's
//!    `ExceptionHandler`, which `panic!`s; esp-backtrace then formats and prints through
//!    `esp-println` (a lock shared with core 0, 2 Mbaud, interrupts masked on the printing
//!    core) and loops. Worse, on a stack pointer below `_dram_data_start` the entry code of
//!    `esp-riscv-rt` moves `sp` to `_stack_start`, the top of core 0's main stack.
//!    [`core1_trap`] instead stores `mcause`, `mepc` and `mtval` in [`TRAP`], uses no stack,
//!    and waits for ever; core 0 reports it.
//! 3. `esp32p4_perf::init()`: the event counters are per core and count nothing until then.
//! 4. PIE on core 1 if [`start`]'s `skip` asks for it: `Pie::enable` reads the chip revision
//!    from eFuse (a read-only register, through the PAC), reads `mhartid`, swaps this core's
//!    flag in the crate's `IN_USE` table and writes this core's PIE status CSR (0x7F2): no
//!    lock, no logging, no esp-hal call. The token is held for ever, by the loop, the only code
//!    that runs on core 1 (no interrupt, no other thread), so the PIE rule of one user per
//!    core holds. Core 0's token is a different one (its own flag and CSR); a `Pie` is neither
//!    `Send` nor `Sync`, so core 0's cannot reach core 1. If it refuses, core 1 runs the scalar
//!    skip.
//!
//! # The loop
//!
//! Take a new [`StripReader`] from the mailbox if core 0 left one; handle an abort request
//! ([`Core1::abort_stream`]); poll; on a strip, do the stream job and release the strip;
//! without one, detect the rows the detector is behind with ([`catch_up`]), or measure the next
//! blob of a frame waiting for its spots ([`refine_step`]), or wait [`POLL_GAP_CYCLES`]. Every turn
//! it increments [`HEARTBEAT`] and stores its `mcycle` in [`NOW`]; what it is doing is in [`STEP`].
//!
//! # The stream job ([`Core1::set_stream`], [`stream_strip`])
//!
//! - **A frame's first strip:** its detection settings ([`Core1::set_detect`]) and a frame
//!   buffer claimed from [`FREE`] (none free: the frame is detected, not copied,
//!   [`NOT_COPIED`]).
//! - **Each strip:** its hold counts from a lower bound of its block's end ([`strip_bound`]).
//!   The DMA copy of the strip to its rows in the frame buffer is started ([`DmaCopy`], one
//!   block), then the background sample (`espion_vision::auto`) and the detector run on the
//!   strip while the copy does. The detector is one bounded call (`push_rows_until`) that stops at
//!   a row boundary once its next step could end past [`StreamRun::budget_cycles`]. Then the copy
//!   is waited for (at most [`COPY_MAX_CYCLES`]) and the strip released, and the live JPEG encode
//!   gets the rows copied ([`feed_jpeg`]).
//! - **A detector that falls behind** ([`crate::rows`]) goes on from the frame buffer
//!   ([`detect_copied`]): while the next strips are copied, and between them, until it is level with
//!   the strips again; what is left after the last strip, until the next frame's first one. Rows
//!   still left then, or that were not copied, are lost ([`FrameResult::cut`]).
//! - **Release:** a strip whose copy ended while it was intact is released with
//!   `release_copied`: lapped after that, the frame goes on without detection. Any other strip
//!   released `false` abandons the frame and its buffer goes back.
//! - **After the last strip**, once the detector is through ([`stream_end`]): a reserved result
//!   slot, `finish`, the background, the frame buffer's lines invalidated; the kept blobs (area
//!   filter, at most [`StreamDetect::spots`]) are measured on the assembled frame
//!   (`espion_vision::refine`), the brightest first (`espion_vision::order`), without those that the
//!   last row detected cuts ([`Blob::ends_within`]), one per loop turn
//!   between strips, and the result is published after the last, handing the buffer to core 0. A
//!   frame still waiting when the next one ends goes out first, with the spots measured so far.
//! - **An abort request or a new reader** drops the frame being assembled and the one waiting,
//!   with their buffers, once the copy in flight has ended ([`stream_drop`]).
//!
//! # What core 1 may call
//!
//! Atomics, `mcycle`/`minstret`, the strip reader (no critical section, no esp-hal driver
//! call, see `esp32p4-csi`'s README), the copier's register accesses (`DmaCopy::start`, `poll`,
//! `wait`, `abort`, `is_busy`: no critical section, no interrupt), `esp32p4-cache` (the reader's
//! invalidate and the frame buffer's), `esp32p4-perf`, the detector, the background sample, the
//! refined measure and the live JPEG encode's input side (`esp32p4_jpeg::live`), and one write of
//! the register that raises core 0's interrupt ([`publish`]). Never `critical_section`,
//! `log`/`esp-println`, esp-rtos, embassy or an esp-hal driver.
//!
//! No wait here is without a limit but the cache lock's and the ROM's own in it, and those core 0
//! shares. The L1 data autoload is not used: turning it off means waiting for a bit of the cache
//! controller (`prefetch::autoload_disable`), the one wait without a limit where core 1 stopped for
//! good on 2026-12-25 (README, "The stall of 2026-12-25").
//!
//! # A trap inside the cache lock
//!
//! If core 1 traps while it holds the `esp32p4-cache` lock (inside a strip invalidate), the
//! lock stays taken and core 0's next cache operation waits for ever. Core 0 logs the trap
//! before it does any cache operation, so the record still comes out.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering, fence};

use esp_hal::peripherals::CPU_CTRL;
use esp_hal::system::{AppCoreGuard, CpuControl, Stack};
use esp32p4_csi::{CopyError, DmaCopy, Released, StripReader, StripRef};
use esp32p4_perf::{CpuDelta, CpuSample, cycles};
use espion_vision::auto::{self, Background, Histogram};
use espion_vision::order::{self, Brightest};
use espion_vision::refine::{self, Spot};
use espion_vision::{Blob, DefaultDetector, Scalar, Skip, Split, Stats};
use static_cell::{ConstStaticCell, StaticCell};

use crate::SkipChoice;
use crate::rows::Rows;
use crate::spsc::{Consumer, Producer, Spsc};

/// Core 1's stack. The detector state and the result slots are statics, so the loop needs
/// little: 16 KiB leaves room for the watchpoint's guard word and any detector frame.
const STACK_BYTES: usize = 16 * 1024;
/// Blobs per frame: the detector's own capacity (`DefaultDetector`).
pub const MAX_BLOBS: usize = 256;
/// Spots per frame result: more than [`StreamDetect::spots`], as the last blob measured may give two.
/// Every place takes room in each of the queue's results.
pub const MAX_SPOTS: usize = 64;
/// [`FrameResult::buffer`] of a frame that was not copied.
pub const NO_BUFFER: u8 = 0xFF;
/// Most frame buffers of the stream job (one bit each of [`FREE`]).
pub const MAX_FRAME_BUFFERS: usize = 8;
/// Frame results in flight: a few frames (33 ms at 120 fps) of slack for core 0.
const QUEUE_FRAMES: usize = 4;
/// Cycles core 1 waits between two polls that found nothing: 10 us at 400 MHz, a sixtieth of
/// a 1280x800 strip (0.64 ms). Polls share the L2MEM bus with the DMA.
const POLL_GAP_CYCLES: u32 = 4_000;
/// Longest a strip's copy may take before core 1 gives it up (and the frame): 4 ms at
/// 400 MHz. A 100 KiB strip takes under 0.5 ms beside live capture and the JPEG encoder.
const COPY_MAX_CYCLES: u32 = 1_600_000;
/// The stream job's detector's longest step between two of its stop questions
/// (`push_rows_until`), per pixel of a row: one row of the worst case, every other pixel
/// bright (the sensor's colour test patterns on a mono sensor: 324 runs per 1280-pixel row).
/// Measured on the board (2026-11-21, 1280 wide, RAW8 and RAW10, every test pattern): at most
/// 351 us per row (110 cycles per pixel), 387 us (121) with the strip's copy and a lap in
/// flight. The split by peaks reads a row's bright runs again, at most the row's pixels in
/// all (`Detector::set_split`): one more pass over a row that is all light.
const STEP_CYCLES_PER_PIXEL: u32 = 160;
/// The other kind of step, one skip over the dark rest of a strip, per byte of the strip:
/// measured at most 0.6 cycles per byte (152 us for a 1280x64 RAW10 strip of a scene).
const SKIP_CYCLES_PER_BYTE: u32 = 1;
/// What [`catch_up`] leaves for the copy of a strip that arrives during its turn, per byte of the
/// strip: 61 440 B took 156 us mean and 248 us at most beside live capture, the JPEG encoder and the
/// detector (`firmware/poc-p4-stream/README.md`, "Gate A"), 1.6 cycles a byte.
const COPY_CYCLES_PER_BYTE: u32 = 2;
/// And for the end of a frame ([`stream_end`]: `finish`, the background, the frame's lines dropped),
/// 130 us at 400 MHz [INFERENCE: not timed as a whole; the invalidate took at most 31 us].
const FRAME_END_CYCLES: u32 = 52_000;
/// The word [`start`] paints core 1's stack with, for [`Core1::stack_unused`].
const PAINT: u32 = 0x5A5A_C0DE;
/// Bytes at the bottom of core 1's stack the scan skips: esp-hal's closure and guard word.
const PAINT_SKIP: usize = 256;
/// Which of the chip's four interrupts between the cores core 1 raises with each result:
/// `FROM_CPU_INTR2` (esp-rtos has 0, and 1 for a second core).
pub(crate) const RESULT_INTERRUPT: usize = 2;

static STACK: ConstStaticCell<Stack<STACK_BYTES>> = ConstStaticCell::new(Stack::new());
static CORE1: StaticCell<Core1> = StaticCell::new();

/// One finished frame, from core 1 to core 0.
pub struct FrameResult {
    /// The strip path's frame number: frame ends since the receiver's start before this frame
    /// (its own end not included).
    pub frame: u32,
    /// The run number of [`StreamRun::run`].
    pub run: u32,
    /// The frame buffer holding the assembled frame, now core 0's (give it back with
    /// [`give_frame`]); [`NO_BUFFER`] if the frame was not copied.
    pub buffer: u8,
    /// The detector ran on the frame (detection on), and the detection serial its settings
    /// came with ([`StreamDetect::serial`]).
    pub detected: bool,
    pub serial: u32,
    /// Detection was on but did not get every row. `detected` too: the next frame came first, and
    /// the blobs are those of the rows above. Not `detected`: rows were lost that the frame buffer
    /// does not have (no buffer, a failed copy, a strip written over while the detector read it).
    pub cut: bool,
    /// Strips of the frame taken.
    pub strips: u16,
    /// Strips released more than one strip period ([`StreamRun::late_cycles`]) after the end
    /// of their block ([`strip_bound`]): core 1 fell behind the DMA there.
    pub late_strips: u16,
    /// Blobs found, and those of them the area filter keeps ([`StreamDetect::min_area`]).
    pub blob_count: u16,
    pub kept: u16,
    /// The detector's counters for the frame.
    pub stats: Stats,
    /// Core-1 cycles and instructions in the detector (rows, `finish`) and the background
    /// sample.
    pub cycles: u32,
    pub instructions: u32,
    /// Longest time from the end of a strip's block ([`strip_bound`]) to core 1's start on the
    /// strip, in cycles.
    pub start_latency: u32,
    /// From `queued_at` to the publication of this result, in cycles.
    pub ready: u32,
    /// From core 1's start on the frame's first strip (its `mcycle` before the strip's copy
    /// and detector call, detection on or off) to `queued_at`, in cycles; 0 if that start came
    /// after it.
    pub lead: u32,
    /// The last strip's hold, from `queued_at` to its release, in cycles.
    pub last_hold: u32,
    /// The end of the last strip's block ([`strip_bound`]; core 1's `mcycle`, see [`age`]).
    pub queued_at: u32,
    /// Threshold the frame was detected with, in its format's units, and its format.
    pub threshold: u16,
    pub raw10: bool,
    /// The background of the frame's sample, taken over every strip of a frame whose
    /// detection was on at its first strip, a `cut` one's too (`None` for an empty sample and
    /// a frame without detection).
    pub background: Option<Background>,
    /// Copied frames: the kept blobs measured on the assembled frame (`espion_vision::refine`), the
    /// brightest first, until there are [`StreamDetect::spots`] spots: `spots[..spot_count]`. A blob
    /// that is two markers gives two.
    pub spot_count: u16,
    pub spots: [Spot; MAX_SPOTS],
    /// The area and the peak ([`Blob`]) of the blob each spot is of.
    pub spot_area: [u16; MAX_SPOTS],
    pub spot_peak: [u8; MAX_SPOTS],
    /// Kept blobs measured, those that gave no spot of their own included: their light was measured
    /// before (`espion_vision::order`) or does not stand out of what is around it. The other kept ones
    /// are lost: no time or no room was left for them, or a `cut` frame does not have them whole
    /// ([`Blob::ends_within`]).
    pub measured: u16,
    /// Core-1 cycles of the frame's end work after its last strip's release and before the
    /// publication: the frame buffer's invalidate and every loop turn's refined measure
    /// ([`refine_step`]) of this frame (0 when not copied). The detector's `finish` and the
    /// background are in `cycles`.
    pub refine_cycles: u32,
    /// Per strip, cycles from the end of its block ([`strip_bound`]) to its release (total and
    /// longest), of the detector (longest), and spent waiting for the copy after the detector
    /// (total and longest).
    pub hold_total: u32,
    pub hold_max: u32,
    pub detect_max: u32,
    pub copy_wait_total: u32,
    pub copy_wait_max: u32,
    /// Every band of the frame went to the live JPEG encode (`esp32p4_jpeg::live`): its file
    /// comes from that encode ([`live_frame`]).
    pub jpeg: bool,
    /// The longest feed of the live JPEG encode after one of the frame's strips, cycles (after
    /// the strip's release, so outside its hold).
    pub feed_max: u32,
}

impl FrameResult {
    const EMPTY: Self = Self {
        frame: 0,
        run: 0,
        buffer: NO_BUFFER,
        detected: false,
        cut: false,
        serial: 0,
        strips: 0,
        late_strips: 0,
        blob_count: 0,
        kept: 0,
        stats: Stats {
            pixels: 0,
            runs: 0,
            blobs: 0,
            overflow: 0,
        },
        cycles: 0,
        instructions: 0,
        start_latency: 0,
        ready: 0,
        lead: 0,
        last_hold: 0,
        queued_at: 0,
        threshold: 0,
        raw10: false,
        background: None,
        spot_count: 0,
        spots: [Spot {
            x: 0,
            y: 0,
            width: 0,
            flux: 0,
        }; MAX_SPOTS],
        spot_area: [0; MAX_SPOTS],
        spot_peak: [0; MAX_SPOTS],
        measured: 0,
        refine_cycles: 0,
        hold_total: 0,
        hold_max: 0,
        detect_max: 0,
        copy_wait_total: 0,
        copy_wait_max: 0,
        jpeg: false,
        feed_max: 0,
    };
}

/// Frame results, core 1 → core 0. Overwrite-never: a full queue counts a drop.
static RESULTS: Spsc<FrameResult, QUEUE_FRAMES> =
    Spsc::new([const { UnsafeCell::new(FrameResult::EMPTY) }; QUEUE_FRAMES]);

/// The run's geometry and frame buffers. Writer: core 0 ([`Core1::set_stream`]), only while
/// the strip path is stopped (published to core 1 like [`PARAMS`]).
struct StreamParams {
    /// Width (bits 0..16), RAW10 (bit 31).
    format: AtomicU32,
    height: AtomicU32,
    line_bytes: AtomicU32,
    /// Rows of a full strip.
    strip_lines: AtomicU32,
    /// The frame buffers: the first's address, the distance between two, their count, and the
    /// bytes of a frame.
    base: AtomicUsize,
    stride: AtomicUsize,
    count: AtomicU32,
    frame_bytes: AtomicUsize,
    run: AtomicU32,
}

static STREAM: StreamParams = StreamParams {
    format: AtomicU32::new(0),
    height: AtomicU32::new(0),
    line_bytes: AtomicU32::new(0),
    strip_lines: AtomicU32::new(0),
    base: AtomicUsize::new(0),
    stride: AtomicUsize::new(0),
    count: AtomicU32::new(0),
    frame_bytes: AtomicUsize::new(0),
    run: AtomicU32::new(0),
};

/// The detection settings, read by core 1 at each frame's first strip. Writer:
/// core 0 ([`Core1::set_detect`]), any time: the other words first, `serial` last (Release);
/// core 1 loads `serial` first (Acquire).
struct DetectParams {
    /// Threshold (bits 0..10), detection on (bit 31).
    word: AtomicU32,
    /// Minimum area (bits 0..16), maximum area (16..32).
    area: AtomicU32,
    spots: AtomicU32,
    serial: AtomicU32,
}

static DETECT: DetectParams = DetectParams {
    word: AtomicU32::new(0),
    area: AtomicU32::new(0),
    spots: AtomicU32::new(0),
    serial: AtomicU32::new(0),
};

/// The free frame buffers, one bit each: core 1 claims one at a frame's first
/// strip (compare and swap) and gives back those it does not publish; core 0 gives back each
/// frame it was handed once it is done with it ([`give_frame`]).
static FREE: AtomicU32 = AtomicU32::new(0);

/// Frame buffers the live JPEG encode reads (bits 0..8: set by core 1 when it binds a frame
/// to the encode, cleared by core 0 when the encode ended, [`release_encoder`]) and buffers
/// given back while it still did (bits 8..16, [`give_frame`]): the one of the two that comes
/// second puts the buffer in [`FREE`].
static HOLDS: AtomicU32 = AtomicU32::new(0);
const DEFERRED_SHIFT: u32 = 8;

/// The frame bound to the live JPEG encode (`esp32p4_jpeg::live`). Writer: core 1, while it
/// holds the encode's input side (inside `live::begin`'s guard), so core 0 reads it once it
/// took the input side back (the encode's end or its cancel).
struct LiveRecord {
    run: AtomicU32,
    frame: AtomicU32,
    buffer: AtomicU32,
    /// Core 1's `mcycle` at the first band appended, at the last one, and the last strip's
    /// bound ([`strip_bound`]: the frame's capture time) (the last two set with the band that
    /// ends the picture).
    first_feed: AtomicU32,
    last_feed: AtomicU32,
    capture: AtomicU32,
}

static LIVE: LiveRecord = LiveRecord {
    run: AtomicU32::new(0),
    frame: AtomicU32::new(0),
    buffer: AtomicU32::new(NO_BUFFER as u32),
    first_feed: AtomicU32::new(0),
    last_feed: AtomicU32::new(0),
    capture: AtomicU32::new(0),
};

/// Core 0's abort requests ([`Core1::abort_stream`]) and core 1's acknowledgement: the request
/// number it handled, stored once it holds no frame buffer and its copy is idle.
static ABORT_REQ: AtomicU32 = AtomicU32::new(0);
static ABORT_ACK: AtomicU32 = AtomicU32::new(0);

/// Writer: core 1, once per turn of its loop. Core 0 reports core 1 stalled when it stops.
static HEARTBEAT: AtomicU32 = AtomicU32::new(0);
/// Writer: core 1, once per turn of its loop: its `mcycle` then ([`now_cycles`]).
static NOW: AtomicU32 = AtomicU32::new(0);
/// Writer: core 1. What it is doing ([`Step`]), for the report of a stall.
static STEP: AtomicU32 = AtomicU32::new(Step::Poll as u32);
/// Writer: core 1. Frames begun without a free frame buffer (detected, not copied), and copies
/// that failed (the channel's error or [`COPY_MAX_CYCLES`]).
static NOT_COPIED: AtomicU32 = AtomicU32::new(0);
static COPY_ERRORS: AtomicU32 = AtomicU32::new(0);
/// The lowest word of core 1's stack ([`Core1::stack_unused`]).
static STACK_BOTTOM: AtomicUsize = AtomicUsize::new(0);

/// Trap record. Writer: [`core1_trap`] only (words 1 to 3 first, then word 0).
#[repr(C)]
struct TrapRecord([AtomicU32; 4]);

/// Word 0: 1 once core 1 trapped; 1: `mcause`; 2: `mepc`; 3: `mtval`.
static TRAP: TrapRecord = TrapRecord([const { AtomicU32::new(0) }; 4]);

/// The run's cycle limits. Writer: core 0 ([`Core1::set_stream`]), only while
/// the strip path is stopped; the reader's start publishes them to core 1 (they are stored
/// before the start's SeqCst run number, which core 1 loads before it uses them).
struct Params {
    /// A strip released later than this many cycles after the end of its block
    /// ([`strip_bound`]) counts as late.
    late: AtomicU32,
    /// Cycles of sensor time per row, 15/16 of the mode's line time: a block finishes at least
    /// its rows' time after the block before it.
    row: AtomicU32,
    /// Cycles from the end of a strip's block within which the detector ends
    /// ([`StreamRun::budget_cycles`]).
    budget: AtomicU32,
    /// The detector's longest step, cycles (see [`STEP_CYCLES_PER_PIXEL`]): it starts no step
    /// later than `budget - step` after the strip's block ended.
    step: AtomicU32,
    /// What [`catch_up`] leaves for a strip's copy, cycles ([`COPY_CYCLES_PER_BYTE`]).
    copy: AtomicU32,
}

static PARAMS: Params = Params {
    late: AtomicU32::new(u32::MAX),
    row: AtomicU32::new(0),
    budget: AtomicU32::new(u32::MAX),
    step: AtomicU32::new(0),
    copy: AtomicU32::new(0),
};

/// Hands [`StripReader`]s from core 0 to core 1 in place (a reader is 304 bytes; core 1 uses
/// it where it lies, it is never moved through a stack there). Two slots: core 0 writes the
/// next reader into the slot core 1 is not using.
struct Mailbox {
    /// Writer: core 0. Readers posted so far; the newest lies in slot `posted % 2`.
    posted: AtomicU32,
    /// Writer: core 1. The `posted` value of the reader it switched to last.
    taken: AtomicU32,
    slots: [UnsafeCell<MaybeUninit<StripReader>>; 2],
}

// SAFETY: core 0 writes slot `(posted + 1) % 2` only while `taken == posted`, so core 1 then
// uses the other slot, and publishes the write with Release on `posted`; core 1 switches to a
// slot only after loading `posted` with Acquire, and then leaves the old slot for good.
unsafe impl Sync for Mailbox {}

static MAILBOX: Mailbox = Mailbox {
    posted: AtomicU32::new(0),
    taken: AtomicU32::new(0),
    slots: [const { UnsafeCell::new(MaybeUninit::uninit()) }; 2],
};

// ── Core 0 ──────────────────────────────────────────────────────────────────────────────

/// Core 0's end: the result queue, the mailbox and the parameters. Lives in a `static` with
/// the guard that keeps core 1 running.
pub struct Core1 {
    results: Consumer<FrameResult, QUEUE_FRAMES>,
    _guard: AppCoreGuard<'static>,
}

/// What [`core1_trap`] recorded.
#[derive(Clone, Copy, Debug)]
pub struct Trap {
    pub mcause: u32,
    pub mepc: u32,
    pub mtval: u32,
}

/// Starts core 1 with `det` and `blobs` (those of the frame being measured), its detector running the dark skip `skip` ([`SkipChoice::Pie`]: PIE enabled on core 1 by
/// its entry, the scalar skip if `Pie::enable` refuses), and `copy`, the DMA channel of the
/// strip copies (`None`: nothing is copied). Paints core 1's stack first
/// ([`Core1::stack_unused`]). Call once; `None` if core 1 runs already.
#[inline(never)]
pub fn start(
    cpu: CPU_CTRL<'static>,
    det: &'static mut DefaultDetector,
    blobs: &'static mut [Blob; MAX_BLOBS],
    skip: SkipChoice,
    copy: Option<DmaCopy<'static>>,
) -> Option<&'static mut Core1> {
    let (producer, results) = RESULTS.split()?;
    let stack = STACK.try_take()?;
    let bottom = stack.bottom();
    for i in 0..stack.len() / 4 {
        // SAFETY: the stack's words, not in use: core 1 has not started.
        unsafe { bottom.add(i).write_volatile(PAINT) };
    }
    STACK_BOTTOM.store(bottom as usize, Ordering::Relaxed);
    let guard = CpuControl::new(cpu)
        .start_app_core(stack, move || entry(skip, det, blobs, producer, copy))
        .ok()?;
    Some(CORE1.init(Core1 {
        results,
        _guard: guard,
    }))
}

/// The stall code of `PMU_CPU_SW_STALL`, and the one that lets a core run (esp-hal's
/// `soc/esp32p4/cpu_control.rs`, ESP-IDF's `cpu_utility_ll.h`).
const STALL: u8 = 0x86;
const RUN: u8 = 0xFF;

/// Core 1 stands still while this lives ([`stall`]).
#[must_use = "core 1 runs again once this is dropped"]
pub struct Stalled {
    /// It ran before: a core still stalled from before a reset stays so until it starts.
    ran: bool,
}

/// Stalls core 1 in hardware, wherever it is, for a flash erase or write: it must not fetch from
/// the flash meanwhile. Core 0 only, and one at a time. Core 1 must be at rest
/// (no strip reader): stalled inside the `esp32p4-cache` lock it would hold up core 0's next cache
/// operation for ever.
pub fn stall() -> Stalled {
    // SAFETY: a read.
    let code = unsafe { &*esp32p4::PMU::ptr() }
        .cpu_sw_stall()
        .read()
        .hpcore1_sw_stall_code()
        .bits();
    let ran = code != STALL;
    if ran {
        set_stall(STALL);
    }
    Stalled { ran }
}

impl Drop for Stalled {
    fn drop(&mut self) {
        if !self.ran {
            return;
        }
        set_stall(RUN);
        // SAFETY: a read of core 1's state.
        let state = unsafe { &*esp32p4::HP_SYS::ptr() }.cpu_corestalled_st();
        // The hardware lets it go within a few cycles.
        while state.read().reg_core1_corestalled_st().bit_is_set() {}
    }
}

fn set_stall(code: u8) {
    // SAFETY: core 1's field of the register; esp-hal writes it when core 1 starts and before a
    // reset, on core 0 as well, never during one of these calls.
    unsafe { &*esp32p4::PMU::ptr() }
        .cpu_sw_stall()
        .modify(|_, w| unsafe { w.hpcore1_sw_stall_code().bits(code) });
}

impl Core1 {
    /// Core 1 has switched to the last reader posted, so another one can be posted.
    pub(crate) fn can_post(&self) -> bool {
        MAILBOX.taken.load(Ordering::Acquire) == MAILBOX.posted.load(Ordering::Relaxed)
    }

    /// Leaves a copy of `reader` for core 1, which abandons the reader it had and starts
    /// afresh with this one; the caller must drop `reader` without using it again. By
    /// reference so that the 304-byte reader is copied once, straight into the mailbox.
    /// Only after [`Core1::can_post`]; otherwise nothing happens and `false` is returned.
    pub(crate) fn post(&mut self, reader: &StripReader) -> bool {
        // A bitwise copy stands for a move only if dropping the original does nothing.
        const _: () = assert!(!core::mem::needs_drop::<StripReader>());
        if !self.can_post() {
            return false;
        }
        let next = MAILBOX.posted.load(Ordering::Relaxed).wrapping_add(1);
        // SAFETY: core 1 uses slot `posted % 2` (it took `posted`), not this one. The copy
        // replaces a move: the caller drops `reader` unused, and a reader has no drop glue.
        unsafe {
            ptr::copy_nonoverlapping(
                reader,
                (*MAILBOX.slots[next as usize % 2].get()).as_mut_ptr(),
                1,
            );
        }
        MAILBOX.posted.store(next, Ordering::Release);
        true
    }

    /// Hands the oldest frame result to `read`; `None` if there is none.
    pub fn pop_with<R>(&mut self, read: impl FnOnce(&FrameResult) -> R) -> Option<R> {
        self.results.pop_with(read)
    }

    /// Frame results core 1 dropped because the queue was full.
    pub fn dropped(&self) -> u32 {
        self.results.dropped()
    }

    /// The parameters of the next run: per strip the detector (when [`Core1::set_detect`] has
    /// it on), the background sample and the copy into the frame's buffer; per frame the
    /// refined measure of the kept blobs on the assembled frame and one [`FrameResult`]. Only
    /// while the strip path is stopped.
    pub fn set_stream(&mut self, run: &StreamRun) {
        let s = &STREAM;
        s.format.store(
            u32::from(run.width) | u32::from(run.raw10) << 31,
            Ordering::Relaxed,
        );
        s.height.store(u32::from(run.height), Ordering::Relaxed);
        s.line_bytes.store(run.line_bytes, Ordering::Relaxed);
        s.strip_lines
            .store(u32::from(run.strip_lines), Ordering::Relaxed);
        s.base.store(run.frames.base, Ordering::Relaxed);
        s.stride.store(run.frames.stride, Ordering::Relaxed);
        s.count.store(
            u32::from(run.frames.count).min(MAX_FRAME_BUFFERS as u32),
            Ordering::Relaxed,
        );
        s.frame_bytes
            .store(run.frames.frame_bytes, Ordering::Relaxed);
        s.run.store(run.run, Ordering::Relaxed);
        let p = &PARAMS;
        p.late.store(run.late_cycles, Ordering::Relaxed);
        let lines = u32::from(run.strip_lines).max(1);
        p.row
            .store(run.late_cycles / lines / 16 * 15, Ordering::Relaxed);
        p.budget.store(run.budget_cycles, Ordering::Relaxed);
        let row = u32::from(run.width) * STEP_CYCLES_PER_PIXEL;
        let strip = run.line_bytes * u32::from(run.strip_lines);
        p.step
            .store(row.max(strip * SKIP_CYCLES_PER_BYTE), Ordering::Relaxed);
        p.copy
            .store(strip * COPY_CYCLES_PER_BYTE, Ordering::Relaxed);
    }

    /// The detection settings of the stream job's next frames (any time; a frame takes them
    /// at its first strip). The threshold is clamped to the format's range.
    pub fn set_detect(&mut self, d: &StreamDetect) {
        let raw10 = STREAM.format.load(Ordering::Relaxed) >> 31 != 0;
        let max = if raw10 { 0x3FF } else { 0xFF };
        let word = u32::from(d.threshold.clamp(1, max))
            | match d.split {
                Some(bg) => (u32::from(bg) << if raw10 { 12 } else { 10 }) | 1 << 30,
                None => 0,
            }
            | u32::from(d.enabled) << 31;
        let p = &DETECT;
        p.word.store(word, Ordering::Relaxed);
        p.area.store(
            u32::from(d.min_area) | u32::from(d.max_area) << 16,
            Ordering::Relaxed,
        );
        p.spots.store(
            u32::from(d.spots).min(MAX_SPOTS as u32 - 1),
            Ordering::Relaxed,
        );
        p.serial.store(d.serial, Ordering::Release);
    }

    /// Asks core 1 to drop what the stream job holds: the frame being assembled, the frame
    /// waiting for its refined measure (its result is not published), each with its buffer,
    /// after the copy in flight ends (at most [`COPY_MAX_CYCLES`]). Core 1 does it between
    /// two strips or two blobs; [`Core1::stream_idle`] says when it has. Returns the request.
    pub fn abort_stream(&mut self) -> u32 {
        let req = ABORT_REQ.load(Ordering::Relaxed).wrapping_add(1);
        ABORT_REQ.store(req, Ordering::Release);
        req
    }

    /// Core 1 has handled abort request `req` ([`Core1::abort_stream`]): it holds no frame
    /// buffer and its copy is idle until the next run's first strip.
    pub fn stream_idle(&self, req: u32) -> bool {
        ABORT_ACK.load(Ordering::Acquire) == req
    }

    /// Bytes of core 1's stack never written since [`start`] painted it (from its bottom up,
    /// past esp-hal's closure and guard word).
    pub fn stack_unused(&self) -> usize {
        let bottom = STACK_BOTTOM.load(Ordering::Relaxed);
        let words = STACK_BYTES / 4;
        let skip = PAINT_SKIP / 4;
        let painted = (skip..words)
            // SAFETY: words of core 1's stack (a static), read only; a racing write by core 1
            // only ends the count there.
            .take_while(|&i| unsafe { ((bottom + i * 4) as *const u32).read_volatile() } == PAINT)
            .count();
        painted * 4
    }
}

/// Frame buffers of the stream job (PSRAM): `count` buffers of at least `frame_bytes`, the
/// first at `base`, `stride` bytes apart; start and stride multiples of the cache line.
#[derive(Clone, Copy)]
pub struct FrameBuffers {
    pub base: usize,
    pub stride: usize,
    pub count: u8,
    pub frame_bytes: usize,
}

/// The parameters of a stream run ([`Core1::set_stream`]).
#[derive(Clone, Copy)]
pub struct StreamRun {
    /// Row width in pixels, rows, RAW10 or RAW8, bytes per row.
    pub width: u16,
    pub height: u16,
    pub raw10: bool,
    pub line_bytes: u32,
    /// Rows of a full strip.
    pub strip_lines: u16,
    pub frames: FrameBuffers,
    /// Cycles after which a strip counts as late.
    pub late_cycles: u32,
    /// Cycles from the end of a strip's block (as [`strip_bound`] bounds it) within which the
    /// detector must be off the strip: the ring's hold ((strips - 1) strip periods) less a margin
    /// for the copy's end and the release. The detector starts no step later than this less its
    /// longest step ([`STEP_CYCLES_PER_PIXEL`]); stopped short, it goes on from the frame buffer.
    pub budget_cycles: u32,
    /// Core 0's number for the run, echoed in its results ([`FrameResult::run`]).
    pub run: u32,
}

/// The stream job's detection settings ([`Core1::set_detect`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamDetect {
    pub enabled: bool,
    /// Foreground threshold, in the format's units.
    pub threshold: u16,
    /// Blobs are split by their peaks (`espion_vision::Detector::set_split`) above this
    /// background, in 8-bit units (`Background::median`); `None`: connected components.
    pub split: Option<u8>,
    /// Blobs of an area in `min_area..=max_area` are kept: measured on the frame.
    pub min_area: u16,
    pub max_area: u16,
    /// Kept blobs are measured until there are this many spots (below [`MAX_SPOTS`]).
    pub spots: u16,
    /// Echoed in the results of the frames detected with these settings.
    pub serial: u32,
}

/// Core 1's `mcycle` at its last loop turn: late by at most what it does in a turn, 10 us
/// when idle. The counter its times are on ([`FrameResult::queued_at`]).
pub fn now_cycles() -> u32 {
    NOW.load(Ordering::Relaxed)
}

/// Gives frame buffer `index` to the stream job (core 0: every buffer once at the start,
/// then each one a [`FrameResult::buffer`] handed over, once done with it; core 1: the
/// buffers it does not publish). A buffer the live JPEG encode still reads goes back once the
/// encode ended ([`release_encoder`]).
pub fn give_frame(index: u8) {
    if usize::from(index) >= MAX_FRAME_BUFFERS {
        return;
    }
    let (held, deferred) = (1 << index, 1 << (DEFERRED_SHIFT + u32::from(index)));
    if HOLDS.fetch_or(deferred, Ordering::AcqRel) & held == 0 {
        HOLDS.fetch_and(!deferred, Ordering::Relaxed);
        FREE.fetch_or(held, Ordering::Release);
    }
}

/// The live JPEG encode no longer reads frame buffer `index` (core 0, once the encode bound
/// to it ended or was cancelled): it goes back now if it was given back meanwhile.
pub fn release_encoder(index: u8) {
    if usize::from(index) >= MAX_FRAME_BUFFERS {
        return;
    }
    let (held, deferred) = (1 << index, 1 << (DEFERRED_SHIFT + u32::from(index)));
    if HOLDS.fetch_and(!held, Ordering::AcqRel) & deferred != 0 {
        HOLDS.fetch_and(!deferred, Ordering::Relaxed);
        FREE.fetch_or(held, Ordering::Release);
    }
}

/// The frame core 1 bound to the live JPEG encode (core 0, after the encode's input side was
/// taken back).
#[derive(Clone, Copy, Debug)]
pub struct LiveFrame {
    /// [`StreamRun::run`] and the frame's number in it ([`FrameResult::frame`]).
    pub run: u32,
    pub frame: u32,
    /// Its frame buffer, which the encode holds until [`release_encoder`].
    pub buffer: u8,
    /// Core 1's `mcycle` at the first band fed, at the last, and the last strip's bound (the
    /// frame's capture time, as [`FrameResult::queued_at`]); on [`now_cycles`]'s counter.
    pub first_feed: u32,
    pub last_feed: u32,
    pub capture: u32,
}

/// The frame bound to the live JPEG encode last.
pub fn live_frame() -> LiveFrame {
    let l = &LIVE;
    LiveFrame {
        run: l.run.load(Ordering::Acquire),
        frame: l.frame.load(Ordering::Relaxed),
        buffer: l.buffer.load(Ordering::Relaxed) as u8,
        first_feed: l.first_feed.load(Ordering::Relaxed),
        last_feed: l.last_feed.load(Ordering::Relaxed),
        capture: l.capture.load(Ordering::Relaxed),
    }
}

/// What core 1 is doing.
pub(crate) fn step() -> Step {
    use Step::{Detect, End, Feed, Measure, Poll, Release, Strip};
    let steps = [Poll, Strip, Detect, Release, Feed, End, Measure];
    let now = STEP.load(Ordering::Relaxed) as usize;
    steps.get(now).copied().unwrap_or(Poll)
}

/// Core 1's heartbeat (turns of its loop).
pub fn heartbeat() -> u32 {
    HEARTBEAT.load(Ordering::Relaxed)
}

/// Frames detected without a free frame buffer (not copied), and strip copies that failed.
pub fn copy_counts() -> (u32, u32) {
    (
        NOT_COPIED.load(Ordering::Relaxed),
        COPY_ERRORS.load(Ordering::Relaxed),
    )
}

/// The trap core 1 took, if any.
pub fn trap() -> Option<Trap> {
    if TRAP.0[0].load(Ordering::Acquire) == 0 {
        return None;
    }
    Some(Trap {
        mcause: TRAP.0[1].load(Ordering::Relaxed),
        mepc: TRAP.0[2].load(Ordering::Relaxed),
        mtval: TRAP.0[3].load(Ordering::Relaxed),
    })
}

// ── Core 1 ──────────────────────────────────────────────────────────────────────────────

// Core 1's trap vector: no stack, no lock, no return. 256-byte aligned: in CLIC mode every
// exception enters at `mtvec` with its low 6 bits cleared. In RAM (`.rwtext`), like esp-hal's
// own vector table, so a flash or cache fault cannot keep it from running.
global_asm!(
    ".section .rwtext.core1_trap, \"ax\"",
    ".balign 256",
    ".global core1_trap",
    ".type core1_trap, @function",
    "core1_trap:",
    ".option push",
    ".option norelax",
    "la t0, {rec}",
    ".option pop",
    "csrr t1, mcause",
    "sw t1, 4(t0)",
    "csrr t1, mepc",
    "sw t1, 8(t0)",
    "csrr t1, mtval",
    "sw t1, 12(t0)",
    "fence rw, rw",
    "li t1, 1",
    "sw t1, 0(t0)",
    "1:",
    "wfi",
    "j 1b",
    ".size core1_trap, . - core1_trap",
    rec = sym TRAP,
);

unsafe extern "C" {
    /// The trap vector above.
    fn core1_trap() -> !;
}

/// Core 1's entry: interrupts off, its own trap vector, the counters, PIE, then the loop.
fn entry(
    skip: SkipChoice,
    det: &'static mut DefaultDetector,
    blobs: &'static mut [Blob; MAX_BLOBS],
    out: Producer<FrameResult, QUEUE_FRAMES>,
    copy: Option<DmaCopy<'static>>,
) {
    // SAFETY: machine mode on core 1. Clearing MIE only keeps interrupts away; setting
    // `mtvec` changes this core's trap entry only (the CSR is per hart), keeping its mode
    // bits.
    unsafe {
        asm!("csrci mstatus, 8", options(nomem, nostack));
        let old: usize;
        asm!("csrr {0}, mtvec", out(reg) old, options(nomem, nostack));
        let new = (core1_trap as *const () as usize & !0x3F) | (old & 0x3F);
        asm!("csrw mtvec, {0}", in(reg) new, options(nomem, nostack));
    }
    esp32p4_perf::init();
    let pie = match skip {
        SkipChoice::Pie => esp32p4_pie::Pie::enable().ok(),
        SkipChoice::Scalar => None,
    };
    let st = Core1State {
        det,
        blobs,
        out,
        hist: Histogram::new(),
        copy,
        asm: None,
        pending: None,
        bound: None,
    };
    match &pie {
        Some(p) => run(p, st),
        None => run(&Scalar, st),
    }
}

/// The frame the stream job is assembling.
struct Asm {
    frame: u32,
    /// Its frame buffer ([`NO_BUFFER`]: not copied).
    buffer: u8,
    /// Every copy so far completed.
    copy_ok: bool,
    /// Detection on, with these settings ([`DETECT`] at the first strip), and no row lost yet.
    detect: bool,
    /// The rows copied, and those detected.
    rows: Rows,
    /// Detection was on at the first strip: the background sample takes every strip of the
    /// frame, also those after a cut, so a cut frame still has its background.
    sample: bool,
    serial: u32,
    threshold: u16,
    area: (u16, u16),
    spots: u16,
    strips: u16,
    late: u16,
    cycles: u32,
    instructions: u32,
    worst: u32,
    start: u32,
    /// `mcycle` at the detector's start on the frame's first strip (row 0).
    first_start: u32,
    /// The hold of the frame's last strip, from its bound to its release, and that bound.
    last_hold: u32,
    captured: u32,
    hold_total: u32,
    detect_max: u32,
    copy_wait_total: u32,
    copy_wait_max: u32,
    /// Detection was on and was cut short for this frame ([`FrameResult::cut`]).
    cut: bool,
    /// The frame and the live JPEG encode ([`feed_jpeg`]).
    jpeg: Jpeg,
    /// Longest [`feed_jpeg`] call of the frame, cycles.
    feed_max: u32,
}

impl Asm {
    /// The detector's time `d` on some of its rows.
    fn detected(&mut self, d: &CpuDelta) {
        self.cycles = self.cycles.wrapping_add(d.cycles);
        self.instructions = self.instructions.wrapping_add(d.instructions);
        self.detect_max = self.detect_max.max(d.cycles);
    }
}

/// A frame's part in the live JPEG encode (`esp32p4_jpeg::live`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Jpeg {
    /// Not bound: it binds an armed encode at its next strip.
    Unbound,
    /// Bound: its copied rows are fed as they come.
    Bound,
    /// Every band fed: the encode has the whole frame.
    Fed,
    /// Not to be encoded: core 0 took the encode back, or it could not be fed.
    Lost,
}

/// A finished frame of the stream job whose result slot is reserved and filled but for the
/// spots: the kept blobs are measured one per loop turn, between strips.
struct Pending {
    /// Its blobs: the first `count` of [`Core1State::blobs`], and which is next.
    count: u16,
    order: Brightest,
    buffer: u8,
    area: (u16, u16),
    /// The rows detected, if they are not all: a blob that reaches the last of them is not measured
    /// ([`Blob::ends_within`]).
    cut: Option<u16>,
    spots: u16,
    /// The assembled frame, and its geometry.
    frame: &'static [u8],
    width: u16,
    height: u16,
    raw10: bool,
}

/// Core 1's state between strips.
struct Core1State<'a> {
    det: &'a mut DefaultDetector,
    /// The blobs of the frame in `pending`, the only one that needs them. Free when a frame ends: no
    /// other waits then ([`pending_out`]).
    blobs: &'a mut [Blob; MAX_BLOBS],
    out: Producer<FrameResult, QUEUE_FRAMES>,
    /// The background sample of the frame being detected.
    hist: Histogram,
    /// The strip copies.
    copy: Option<DmaCopy<'static>>,
    asm: Option<Asm>,
    pending: Option<Pending>,
    /// The last strip's lower bound of the end of its block ([`strip_bound`]).
    bound: Option<u32>,
}

/// Core 1's loop with the dark skip `skip`. Never returns.
#[inline(never)]
fn run<S: Skip>(skip: &S, mut st: Core1State<'_>) -> ! {
    let mut reader: Option<&'static mut StripReader> = None;
    let mut current = 0;
    let mut abort_seen = 0;
    loop {
        HEARTBEAT.fetch_add(1, Ordering::Relaxed);
        NOW.store(cycles(), Ordering::Relaxed);
        let posted = MAILBOX.posted.load(Ordering::Acquire);
        if posted != current {
            current = posted;
            // SAFETY: core 0 wrote this slot before publishing `posted` (Acquire above) and
            // writes only the other one until `taken` says this one was taken; from here on
            // core 1 never touches the slot it used before.
            reader = Some(unsafe { (*MAILBOX.slots[posted as usize % 2].get()).assume_init_mut() });
            MAILBOX.taken.store(posted, Ordering::Release);
            stream_drop(&mut st);
            st.bound = None;
        }
        let abort = ABORT_REQ.load(Ordering::Acquire);
        if abort != abort_seen {
            abort_seen = abort;
            stream_drop(&mut st);
            ABORT_ACK.store(abort, Ordering::Release);
        }
        at(Step::Poll);
        let strip = match reader.as_mut() {
            Some(r) => r.poll(),
            None => None,
        };
        match strip {
            Some(s) => stream_strip(skip, &mut st, s),
            // Rows before blobs: a row lost may hold a marker, a blob not measured is a dim one.
            None if catch_up(skip, &mut st) => {}
            None if st.pending.is_some() => refine_step(&mut st),
            None => pause(),
        }
    }
}

/// What core 1 is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Step {
    /// Its loop, or a look for the next strip.
    Poll,
    /// A strip: its copy started, sampled.
    Strip,
    /// The detector, on a strip or on the frame buffer.
    Detect,
    /// Waiting for a strip's copy, releasing the strip.
    Release,
    /// Feeding the JPEG encoder.
    Feed,
    /// Closing a frame.
    End,
    /// Measuring a blob.
    Measure,
}

/// Notes that core 1 begins `step`.
#[inline(always)]
fn at(step: Step) {
    STEP.store(step as u32, Ordering::Relaxed);
}

/// Waits [`POLL_GAP_CYCLES`].
fn pause() {
    let t0 = cycles();
    while cycles().wrapping_sub(t0) < POLL_GAP_CYCLES {
        core::hint::spin_loop();
    }
}

/// Adds `n` to a counter only core 1 writes.
#[inline(always)]
fn bump(a: &AtomicU32, n: u32) {
    a.store(a.load(Ordering::Relaxed).wrapping_add(n), Ordering::Relaxed);
}

/// Claims a free frame buffer of the stream run (the lowest), or [`NO_BUFFER`].
fn claim_buffer() -> u8 {
    let count = STREAM.count.load(Ordering::Relaxed);
    let mask = (1u32 << count.min(MAX_FRAME_BUFFERS as u32)) - 1;
    let mut v = FREE.load(Ordering::Acquire);
    loop {
        let avail = v & mask;
        if avail == 0 {
            return NO_BUFFER;
        }
        let bit = avail.isolate_lowest_one();
        match FREE.compare_exchange_weak(v, v & !bit, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => return bit.trailing_zeros() as u8,
            Err(now) => v = now,
        }
    }
}

/// Gives frame buffer `b` back to [`FREE`] ([`NO_BUFFER`]: nothing).
fn return_buffer(b: u8) {
    if b != NO_BUFFER {
        give_frame(b);
    }
}

/// The address of frame buffer `b`.
fn buffer_addr(b: u8) -> usize {
    STREAM.base.load(Ordering::Relaxed) + usize::from(b) * STREAM.stride.load(Ordering::Relaxed)
}

/// Drops what the stream job holds, after the copy in flight ends: the frame being assembled
/// and the frame waiting for its spots (unpublished), with their buffers. On an abort request
/// and when core 0 posts a new reader.
#[inline(never)]
fn stream_drop(st: &mut Core1State<'_>) {
    if let Some(c) = st.copy.as_mut()
        && c.is_busy()
        && c.wait(COPY_MAX_CYCLES).is_err()
    {
        bump(&COPY_ERRORS, 1);
    }
    if let Some(a) = st.asm.take() {
        drop_frame(&a);
    }
    if let Some(p) = st.pending.take() {
        st.out.cancel();
        return_buffer(p.buffer);
    }
}

/// Lets go of frame `a`, which is not published: the live JPEG encode bound to it, if its
/// bands did not all come, is abandoned (core 0 stops it and releases the buffer's hold), and
/// the buffer goes back (once that encode no longer reads it).
fn drop_frame(a: &Asm) {
    if a.jpeg == Jpeg::Bound {
        esp32p4_jpeg::live::abandon(a.frame);
    }
    return_buffer(a.buffer);
}

/// The first strip of stream frame `frame`: its detection settings, a free frame buffer (if
/// any; else the frame is detected but not copied), the detector and the background sample
/// begun. The frame before, if the detector is still behind with it, ends with the rows detected;
/// one whose strips did not all come is abandoned.
fn stream_begin(st: &mut Core1State<'_>, frame: u32) {
    if st.asm.as_ref().is_some_and(|a| a.rows.whole()) {
        stream_end(st);
    }
    if let Some(a) = st.asm.take() {
        drop_frame(&a);
    }
    let d = &DETECT;
    let serial = d.serial.load(Ordering::Acquire);
    let word = d.word.load(Ordering::Relaxed);
    let area = d.area.load(Ordering::Relaxed);
    let spots = d.spots.load(Ordering::Relaxed) as u16;
    let format = STREAM.format.load(Ordering::Relaxed);
    let (width, raw10) = (format as u16, format >> 31 != 0);
    let detect = word >> 31 != 0;
    let threshold = if raw10 {
        word as u16 & 0x3FF
    } else {
        (word as u16 & 0x3FF).min(0xFF)
    };
    let buffer = match st.copy {
        Some(_) => claim_buffer(),
        None => NO_BUFFER,
    };
    if buffer == NO_BUFFER {
        bump(&NOT_COPIED, 1);
    }
    if detect {
        // The background in the format's units, bits 10..20.
        st.det.set_split((word >> 30 & 1 != 0).then_some(Split {
            background: (word >> 10) as u16 & 0x3FF,
            min_area: area as u16,
        }));
        if raw10 {
            st.det.begin_frame_raw10(width, threshold);
        } else {
            st.det.begin_frame(width, threshold as u8);
        }
        st.hist.clear();
    }
    st.asm = Some(Asm {
        frame,
        buffer,
        copy_ok: true,
        detect,
        rows: Rows::new(
            STREAM.height.load(Ordering::Relaxed) as u16,
            STREAM.strip_lines.load(Ordering::Relaxed) as u16,
        ),
        sample: detect,
        serial,
        threshold,
        area: (area as u16, (area >> 16) as u16),
        spots,
        strips: 0,
        late: 0,
        cycles: 0,
        instructions: 0,
        worst: 0,
        start: 0,
        first_start: 0,
        last_hold: 0,
        captured: 0,
        hold_total: 0,
        detect_max: 0,
        copy_wait_total: 0,
        copy_wait_max: 0,
        cut: false,
        jpeg: Jpeg::Unbound,
        feed_max: 0,
    });
}

/// When the detector stops taking rows ([`detect`]).
struct Until<'a, 's> {
    /// The `mcycle` its time counts from, and how long after it the last row may be started.
    since: u32,
    limit: u32,
    /// The strip being copied, by whom, and how long after `since` its end is worth a look (a
    /// register read).
    copy: Option<(&'a mut DmaCopy<'static>, &'a StripRef<'s>)>,
    look: u32,
    /// It stops when the copy ends, too.
    copy_only: bool,
    /// The copy's end, once seen, and whether the strip was intact right after: then the frame
    /// buffer holds the strip's rows whatever the DMA writes into the strip later.
    end: Option<Result<(), CopyError>>,
    intact: bool,
}

impl Until<'_, '_> {
    /// Asked before each row.
    #[inline(always)]
    fn now(&mut self) -> bool {
        let age = cycles().wrapping_sub(self.since);
        if self.end.is_none()
            && age > self.look
            && let Some((c, s)) = self.copy.as_mut()
        {
            self.end = c.poll();
            self.intact = self.end == Some(Ok(())) && s.intact();
        }
        age > self.limit || self.copy_only && self.end.is_some()
    }
}

/// The detector on `rows` (whole rows, the first being row `first`) until `until`; returns the
/// rows it took. The one place that calls it: each other one would have the detector once more in RAM.
#[inline(never)]
fn detect<S: Skip>(
    skip: &S,
    det: &mut DefaultDetector,
    rows: &[u8],
    first: u16,
    until: &mut Until<'_, '_>,
) -> u16 {
    at(Step::Detect);
    det.push_rows_until(skip, rows, first, || until.now()) as u16
}

/// The detector on the rows of frame `a` it is behind with, from the frame buffer, at most `most`,
/// one strip's and until `until`. `false` if it is not behind.
fn detect_copied<S: Skip>(
    skip: &S,
    det: &mut DefaultDetector,
    a: &mut Asm,
    most: u16,
    until: &mut Until<'_, '_>,
) -> bool {
    let Some((first, rows)) = a.rows.behind() else {
        return false;
    };
    let row = STREAM.line_bytes.load(Ordering::Relaxed) as usize;
    let base = buffer_addr(a.buffer);
    if let Some((from, n)) = a.rows.refresh() {
        // The copies wrote PSRAM behind the caches. Whole cache lines: one that also holds the
        // first bytes of a row not copied yet is dropped again with that row.
        let line = esp32p4_cache::line_size(base);
        let start = (base + usize::from(from) * row) & !(line - 1);
        let end = (base + usize::from(from + n) * row + line - 1) & !(line - 1);
        esp32p4_cache::invalidate(start, end - start);
    }
    // SAFETY: rows of the frame buffer claimed for this frame (`FREE`), their copies complete
    // (`Rows::copied_to`) and their lines dropped since; nobody writes them until it is given back.
    let data = unsafe {
        core::slice::from_raw_parts(
            (base + usize::from(first) * row) as *const u8,
            usize::from(rows.min(most)) * row,
        )
    };
    let taken = detect(skip, det, data, first, until);
    a.rows.took(taken);
    true
}

/// How long after a strip's block ended the detector may still start a row on it: its next step
/// (one row's worst case, or one skip over the rest of the strip) then ends within the budget.
fn last_start() -> u32 {
    let budget = PARAMS.budget.load(Ordering::Relaxed);
    budget.saturating_sub(PARAMS.step.load(Ordering::Relaxed))
}

/// Between two strips: the detector on the rows it is behind with ([`detect_copied`]), and the
/// frame's end once it is through a whole one. `false` if it is not behind. At least one row, then
/// as many as leave time for a strip that comes meanwhile ([`Rows::turn_limit`]): its copy starts
/// only after this turn.
#[inline(never)]
fn catch_up<S: Skip>(skip: &S, st: &mut Core1State<'_>) -> bool {
    let Some(a) = st.asm.as_mut().filter(|a| a.detect) else {
        return false;
    };
    let t0 = CpuSample::now();
    let mut until = Until {
        since: t0.cycles,
        limit: u32::MAX,
        copy: None,
        look: 0,
        copy_only: false,
        end: None,
        intact: false,
    };
    if !detect_copied(skip, st.det, a, 1, &mut until) {
        return false;
    }
    let copy = PARAMS.copy.load(Ordering::Relaxed);
    until.limit = a.rows.turn_limit(last_start(), copy, FRAME_END_CYCLES);
    detect_copied(skip, st.det, a, u16::MAX, &mut until);
    a.detected(&CpuSample::now().since(&t0));
    if a.rows.whole() && a.rows.done() {
        stream_end(st);
    }
    true
}

/// One strip of the stream job: the copy into the frame's buffer started, the background sample and
/// the detector meanwhile (on the strip, or on the rows it is behind with), the copy waited for, the
/// release check, and after the last strip the frame's end ([`stream_end`]) unless the detector
/// is still behind.
#[inline(never)]
fn stream_strip<S: Skip>(skip: &S, st: &mut Core1State<'_>, s: StripRef<'_>) {
    let queued_at = strip_bound(&mut st.bound, &s);
    if s.first_row() == 0 {
        stream_begin(st, s.frame());
    }
    let Core1State {
        det,
        hist,
        copy,
        asm,
        ..
    } = st;
    let Some(a) = asm.as_mut().filter(|a| a.frame == s.frame()) else {
        // Not part of a frame begun here: give it back unused.
        let _ = s.release();
        return;
    };
    at(Step::Strip);
    let t0 = CpuSample::now();
    a.start = a.start.max(t0.cycles.wrapping_sub(queued_at));
    if s.first_row() == 0 {
        a.first_start = t0.cycles;
    }
    // The copy first: the DMA reads the strip while the detector does.
    let mut copying = false;
    if a.buffer != NO_BUFFER
        && a.copy_ok
        && let Some(c) = copy.as_mut()
    {
        let off = usize::from(s.first_row()) * STREAM.line_bytes.load(Ordering::Relaxed) as usize;
        if off + s.len() <= STREAM.frame_bytes.load(Ordering::Relaxed) {
            // SAFETY: the strip is the DMA's again only once released, after the copy ends
            // (or the release reports it written over and the frame is dropped); the frame
            // buffer was claimed from `FREE` for this frame: nobody else touches it until
            // its result is published.
            copying = unsafe { c.start(s.as_ptr() as usize, buffer_addr(a.buffer) + off, s.len()) }
                .is_ok();
        }
        if !copying {
            a.copy_ok = false;
            bump(&COPY_ERRORS, 1);
        }
    }
    // The background sample goes on over the rest of a cut frame (cheap: a sparse sample), so the
    // automatic threshold sees its background too.
    if a.sample {
        sample_strip(&s, hist);
    }
    let mut copy_end = None;
    let mut copy_intact = false;
    // The detector reads the strip itself.
    let direct = a.detect && a.rows.at_strip(s.first_row());
    if a.detect {
        let mut until = Until {
            since: queued_at,
            limit: last_start(),
            copy: copy.as_mut().filter(|_| copying).map(|c| (c, &s)),
            // On the strip, no lap before the budget: its copy's end is worth a look only for a
            // detector that might still overrun.
            look: if direct {
                PARAMS.budget.load(Ordering::Relaxed) / 2
            } else {
                0
            },
            copy_only: !direct,
            end: None,
            intact: false,
        };
        if direct {
            let rows = detect(skip, det, &s, s.first_row(), &mut until);
            a.rows.took(rows);
        } else if copying {
            detect_copied(skip, det, a, u16::MAX, &mut until);
        }
        (copy_end, copy_intact) = (until.end, until.intact);
    }
    at(Step::Release);
    let d = CpuSample::now().since(&t0);
    let w0 = cycles();
    if copying
        && copy_end.is_none()
        && let Some(c) = copy.as_mut()
    {
        copy_end = Some(c.wait(COPY_MAX_CYCLES));
        copy_intact = copy_end == Some(Ok(())) && s.intact();
    }
    if copying && copy_end != Some(Ok(())) {
        a.copy_ok = false;
        bump(&COPY_ERRORS, 1);
    }
    // Rows of the frame in its buffer once this strip's copy is in (the strip is gone after
    // its release).
    let copied = s.first_row() + s.rows();
    if copying && a.copy_ok {
        a.rows.copied_to(copied);
    }
    if a.detect && a.rows.lost(copied) {
        a.detect = false;
        a.cut = true;
    }
    let wait = cycles().wrapping_sub(w0);
    let last = s.is_last();
    let kept = if copy_intact {
        match s.release_copied() {
            Released::Intact => true,
            Released::Lapped => {
                // The copy is the strip's, the detector's reads after its check may not be:
                // the frame goes on without detection.
                if direct && a.detect {
                    a.detect = false;
                    a.cut = true;
                }
                true
            }
            Released::Stopped => false,
        }
    } else {
        s.release()
    };
    let hold = cycles().wrapping_sub(queued_at);
    a.strips = a.strips.wrapping_add(1);
    if a.detect {
        a.detected(&d);
    }
    a.worst = a.worst.max(hold);
    a.hold_total = a.hold_total.wrapping_add(hold);
    a.copy_wait_total = a.copy_wait_total.wrapping_add(wait);
    a.copy_wait_max = a.copy_wait_max.max(wait);
    if hold > PARAMS.late.load(Ordering::Relaxed) {
        a.late = a.late.wrapping_add(1);
    }
    if !kept {
        // Lapped or stopped: neither the copy nor the detector read this frame's rows.
        drop_frame(a);
        *asm = None;
        return;
    }
    if matches!(a.jpeg, Jpeg::Unbound | Jpeg::Bound) {
        at(Step::Feed);
        let t = cycles();
        feed_jpeg(a, copied, last, queued_at);
        a.feed_max = a.feed_max.max(cycles().wrapping_sub(t));
    }
    if last {
        (a.last_hold, a.captured) = (hold, queued_at);
        let behind = a.detect && !a.rows.done();
        if pending_out(st) && !behind {
            stream_end(st);
        }
    }
}

/// The next frame ended: the frame still waiting for its spots goes out with those measured so far,
/// the rest counted as dropped by core 0. Measuring them all first would hold the strips to come
/// past their budget. `false` if core 0 asks for an abort, which drops both frames.
fn pending_out(st: &mut Core1State<'_>) -> bool {
    if st.pending.is_some() {
        if ABORT_REQ.load(Ordering::Acquire) != ABORT_ACK.load(Ordering::Relaxed) {
            return false;
        }
        st.pending = None;
        publish(st);
    }
    true
}

/// Feeds the live JPEG encode (`esp32p4_jpeg::live`) frame `a`'s rows copied so far (up to
/// row `copied`), in whole 8-row bands, and the rest of the frame with its last strip;
/// binds an armed encode first if the frame has none yet. `capture`: the strip's bound, the
/// frame's capture time when `last`. Called after the strip's release: never part of its
/// hold. A frame without its buffer or with a failed copy is not encoded (an encode bound to
/// it is abandoned).
#[inline(never)]
fn feed_jpeg(a: &mut Asm, copied: u16, last: bool, capture: u32) {
    use esp32p4_jpeg::live;
    if a.buffer == NO_BUFFER || !a.copy_ok {
        if a.jpeg == Jpeg::Bound {
            live::abandon(a.frame);
        }
        a.jpeg = Jpeg::Lost;
        return;
    }
    let Some(mut f) = live::begin(a.frame) else {
        if a.jpeg == Jpeg::Bound {
            // Core 0 took the encode back (an error, a timeout, the stream moved on).
            a.jpeg = Jpeg::Lost;
        }
        return;
    };
    let format = STREAM.format.load(Ordering::Relaxed);
    let (width, height) = (format as u16, STREAM.height.load(Ordering::Relaxed) as u16);
    let now = cycles();
    if a.jpeg == Jpeg::Unbound {
        let ok = f.geometry() == (width, height) && format >> 31 == 0;
        let l = &LIVE;
        l.run
            .store(STREAM.run.load(Ordering::Relaxed), Ordering::Relaxed);
        l.frame.store(a.frame, Ordering::Relaxed);
        l.first_feed.store(now, Ordering::Relaxed);
        if !ok {
            // Armed for another picture, not this run's: abandoned (core 0 takes it back),
            // with no buffer held.
            l.buffer.store(u32::from(NO_BUFFER), Ordering::Relaxed);
            drop(f);
            live::abandon(a.frame);
            a.jpeg = Jpeg::Lost;
            return;
        }
        HOLDS.fetch_or(1 << a.buffer, Ordering::AcqRel);
        l.buffer.store(u32::from(a.buffer), Ordering::Relaxed);
        a.jpeg = Jpeg::Bound;
    }
    let fed = f.fed_rows();
    let target = if last { height } else { copied & !7 };
    if target <= fed || (!last && f.bands_left() <= 1) {
        return;
    }
    if target == height {
        LIVE.capture.store(capture, Ordering::Relaxed);
    }
    LIVE.last_feed.store(now, Ordering::Relaxed);
    let line = STREAM.line_bytes.load(Ordering::Relaxed) as usize;
    match f.append(
        buffer_addr(a.buffer) + usize::from(fed) * line,
        target - fed,
    ) {
        Ok(()) if target == height => a.jpeg = Jpeg::Fed,
        Ok(()) => {}
        Err(_) => {
            drop(f);
            live::abandon(a.frame);
            a.jpeg = Jpeg::Lost;
        }
    }
}

/// The lower bound of the end of strip `s`'s block that its hold counts from: the reader's
/// ([`StripRef::queued_at_cycles`]: its last look that found the block unfinished), or, if
/// later, the bound of the strip before (`prev`) plus `s`'s rows of sensor time: the sensor
/// sends `s`'s rows after the rows of every block before it, and a block ends after its last
/// row arrived. Never later than now. Updates `prev`.
fn strip_bound(prev: &mut Option<u32>, s: &StripRef<'_>) -> u32 {
    let q = s.queued_at_cycles();
    let now = cycles();
    let b = match *prev {
        // Bounds more than a second apart (2^28 cycles at 400 MHz) are not compared.
        Some(p) if (q.wrapping_sub(p) as i32).unsigned_abs() < 1 << 28 => {
            let min = p.wrapping_add(u32::from(s.rows()) * PARAMS.row.load(Ordering::Relaxed));
            if (min.wrapping_sub(q) as i32) > 0 && (now.wrapping_sub(min) as i32) >= 0 {
                min
            } else {
                q
            }
        }
        _ => q,
    };
    *prev = Some(b);
    b
}

/// The end of a stream frame whose last strip was released, with every row detected or no time left
/// for the others: a result slot, `finish`, the background, the copied frame's lines invalidated,
/// and the spots measured one per loop turn ([`refine_step`]) or the result published at once
/// (nothing to measure). No other frame waits for its spots ([`pending_out`]).
#[inline(never)]
fn stream_end(st: &mut Core1State<'_>) {
    let Some(a) = st.asm.take() else {
        return;
    };
    at(Step::End);
    let queued_at = a.captured;
    let buffer = if a.copy_ok {
        a.buffer
    } else {
        drop_frame(&a);
        NO_BUFFER
    };
    if !st.out.reserve() {
        // Counted as dropped by the queue; the detector still has to close the frame. Its
        // live encode, if every band was fed, still ends (the buffer goes back after it).
        if a.detect {
            st.det.finish(st.blobs);
        }
        if buffer != NO_BUFFER {
            drop_frame(&a);
        }
        return;
    }
    let Some(r) = st.out.reserved() else {
        return;
    };
    let t0 = CpuSample::now();
    let (n, kept, stats) = if a.detect {
        let n = st.det.finish(st.blobs);
        let found = st.blobs.get(..n).unwrap_or(&[]);
        let kept = found.iter().filter(|b| in_area(b, a.area)).count();
        (n as u16, kept as u16, st.det.stats())
    } else {
        (
            0,
            0,
            Stats {
                pixels: 0,
                runs: 0,
                blobs: 0,
                overflow: 0,
            },
        )
    };
    // A cut frame's too: its sample went on over every strip.
    let background = if a.sample {
        Background::from_histogram(&st.hist)
    } else {
        None
    };
    let d = CpuSample::now().since(&t0);
    let format = STREAM.format.load(Ordering::Relaxed);
    r.frame = a.frame;
    r.run = STREAM.run.load(Ordering::Relaxed);
    r.buffer = buffer;
    r.detected = a.detect && a.rows.detected() > 0;
    r.cut = a.cut || a.detect && !a.rows.done();
    r.serial = a.serial;
    r.strips = a.strips;
    r.late_strips = a.late;
    r.blob_count = n;
    r.kept = kept;
    r.stats = stats;
    r.jpeg = a.jpeg == Jpeg::Fed;
    r.feed_max = a.feed_max;
    r.cycles = a.cycles.wrapping_add(if a.detect { d.cycles } else { 0 });
    r.instructions = a
        .instructions
        .wrapping_add(if a.detect { d.instructions } else { 0 });
    r.start_latency = a.start;
    r.queued_at = queued_at;
    let lead = queued_at.wrapping_sub(a.first_start);
    r.lead = if (lead as i32) < 0 { 0 } else { lead };
    r.last_hold = a.last_hold;
    r.threshold = a.threshold;
    r.raw10 = format >> 31 != 0;
    r.background = background;
    r.spot_count = 0;
    r.measured = 0;
    r.refine_cycles = 0;
    r.hold_total = a.hold_total;
    r.hold_max = a.worst;
    r.detect_max = a.detect_max;
    r.copy_wait_total = a.copy_wait_total;
    r.copy_wait_max = a.copy_wait_max;
    if buffer != NO_BUFFER {
        // The copies wrote PSRAM behind the caches: drop the buffer's lines (both cores
        // share the L1 data cache and the L2), so the measure here and core 0 read the frame.
        let base = buffer_addr(buffer);
        let bytes = STREAM.frame_bytes.load(Ordering::Relaxed);
        let line = esp32p4_cache::line_size(base);
        let t = cycles();
        esp32p4_cache::invalidate(base, bytes.wrapping_add(line - 1) & !(line - 1));
        r.refine_cycles = cycles().wrapping_sub(t);
        if a.detect && n > 0 && a.spots > 0 {
            st.pending = Some(Pending {
                count: n,
                order: Brightest::new(),
                buffer,
                area: a.area,
                cut: (!a.rows.done()).then(|| a.rows.detected()),
                spots: a.spots,
                // SAFETY: the frame buffer is this frame's until its result is published
                // (claimed from `FREE`); its copies are complete and its lines invalidated.
                frame: unsafe { core::slice::from_raw_parts(base as *const u8, bytes) },
                width: format as u16,
                height: STREAM.height.load(Ordering::Relaxed) as u16,
                raw10: format >> 31 != 0,
            });
            return;
        }
    }
    publish(st);
}

/// Publishes the reserved result, and raises core 0's interrupt for it ([`crate::result_ready`]):
/// one register write. esp-hal's `raise` would wait for the interrupt to show, which core 0 may
/// already have cleared.
fn publish(st: &mut Core1State<'_>) {
    let now = cycles();
    if let Some(r) = st.out.reserved() {
        r.ready = now.wrapping_sub(r.queued_at);
    }
    st.out.commit();
    fence(Ordering::SeqCst);
    // SAFETY: the register only raises this interrupt, which is this crate's alone
    // (`monitor::watch_results`).
    unsafe { &*esp32p4::HP_SYS::ptr() }
        .cpu_intr_from_cpu(RESULT_INTERRUPT)
        .write(|w| w.cpu_intr().set_bit());
}

/// The area filter ([`StreamDetect::min_area`]).
fn in_area(b: &Blob, (min, max): (u16, u16)) -> bool {
    b.area >= min && b.area <= max
}

/// The brightest kept blob left of the frame waiting for its spots measured on the frame
/// (`espion_vision::refine`), at most one per call; the result published after the last.
#[inline(never)]
fn refine_step(st: &mut Core1State<'_>) {
    let Core1State {
        blobs,
        out,
        pending,
        ..
    } = st;
    let (Some(p), Some(r)) = (pending.as_mut(), out.reserved()) else {
        *pending = None;
        return;
    };
    at(Step::Measure);
    let t0 = cycles();
    let n = usize::from(r.spot_count);
    let blobs = blobs.get(..usize::from(p.count)).unwrap_or(&[]);
    let next = if n < usize::from(p.spots) {
        p.order.next(blobs, |b| {
            in_area(b, p.area) && p.cut.is_none_or(|rows| b.ends_within(rows))
        })
    } else {
        None
    };
    let blob = next.and_then(|i| blobs.get(usize::from(i)));
    if let Some(b) = blob {
        let measured = if p.raw10 {
            refine::refine_raw10(p.frame, p.width, p.height, b)
        } else {
            refine::refine_raw8(p.frame, p.width, p.height, b)
        };
        // One spot, two for markers that touch, or none.
        for spot in measured.iter() {
            let n = usize::from(r.spot_count);
            if order::same_light(r.spots.get(..n).unwrap_or(&[]), spot) {
                continue;
            }
            if let (Some(s), Some(area), Some(peak)) = (
                r.spots.get_mut(n),
                r.spot_area.get_mut(n),
                r.spot_peak.get_mut(n),
            ) {
                (*s, *area, *peak) = (*spot, b.area, b.peak);
                r.spot_count += 1;
            }
        }
        r.measured += 1;
    }
    r.refine_cycles = r.refine_cycles.wrapping_add(cycles().wrapping_sub(t0));
    if blob.is_none() {
        *pending = None;
        publish(st);
    }
}

/// The background sample (`espion_vision::auto`) of one strip of the stream run's format into
/// `hist`.
#[inline(always)]
fn sample_strip(s: &StripRef<'_>, hist: &mut Histogram) {
    let format = STREAM.format.load(Ordering::Relaxed);
    if format >> 31 != 0 {
        auto::sample_raw10(s, format as u16, s.first_row(), hist);
    } else {
        auto::sample_raw8(s, format as u16, s.first_row(), hist);
    }
}
