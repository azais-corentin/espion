//! The times of a triggered frame, and what has to hold between them. Each relation is an assertion
//! the compiler checks: a time that no longer fits the others, one of the protocol's too, fails the
//! build.
//!
//! | After `XVS` | What happens |
//! |---|---|
//! | 0 | The timer's alarm raises `XVS`, and `LED_EN` in a lit frame |
//! | [`LATENCY_MIN_NS`] to [`LATENCY_MAX_NS`] | `STROBE` rises: the exposure starts, and the LEDs' pulse |
//! | [`SAMPLE_LEAD_NS`] before the pulse's end | `LED_K` is read |
//! | at most [`PULSE_MAX_NS`] after `STROBE` rose | `STROBE` falls: the pulse ends, `LED_EN` drops |
//! | [`READ_FROM_NS`] to [`READ_TO_NS`] | Software reads the time of `STROBE`'s edge |
//! | [`READOUT_MIN_NS`] or more after `STROBE` rose | `STROBE` rises again; `LED_EN` is low |
//! | [`BETWEEN_NS`] | `LED_K` is read between the pulses |
//! | [`WRITE_FROM_NS`] to [`WRITE_TO_NS`] | The next frame's exposure may be written to the sensor |
//! | [`PERIOD_NS`] | The next `XVS` |

pub use espion_proto::cam::{LED_PULSE_MIN_NS, LED_SPARE_LINES};

use espion_proto::cam::AUTO_EXPOSURE_CAP_NS;

/// Triggered frames per second (docs/timing.md, section 3).
pub const FRAME_HZ: u64 = 120;
/// From one trigger to the next.
pub const PERIOD_NS: u32 = (1_000_000_000 / FRAME_HZ) as u32;

/// How often software looks at the timers: often enough to find each PPS edge and to set each
/// alarm in time.
pub const LOOK_NS: u32 = 1_000_000;
/// The longest another task keeps the executor, so that a look comes this much later: statime's
/// longest call (docs/timing.md, section 1). `cam-p4`'s README has one of 1.7 ms: beyond the
/// margin, a pulse's time goes unread, and nothing else is lost.
pub const STALL_NS: u32 = 1_400_000;
/// An alarm is set at least this far ahead: longer than working out what the frame needs takes.
pub const ARM_AHEAD_NS: u32 = 1_000_000;
/// Two triggers farther apart than this: at least one was left out between them.
pub const LEFT_OUT_NS: u32 = 12_500_000;

/// The sensor's latency, from `XVS` to `STROBE`'s rise. The shortest is worked out for the windows
/// that need the 96 MHz sensor clock (1024×800: 16388 XVCLK and 12 rows of 7.58 µs)...
pub const LATENCY_MIN_NS: u32 = 774_000;
/// ...the longest is measured, on three boards at 80 MHz (docs/timing.md, section 3).
pub const LATENCY_MAX_NS: u32 = 792_350;
/// Shortest readout of a triggered frame; a shorter window runs free. `STROBE` rises again a
/// readout after the exposure's start, and only the time tells the two pulses, and a frame's end
/// from the next one's.
pub const READOUT_MIN_NS: u32 = 3_400_000;
/// When the time of `STROBE`'s edge is read: from here...
pub const READ_FROM_NS: u32 = 1_500_000;
/// ...to here. The timer's latch holds the last edge: later it may be the second pulse's.
pub const READ_TO_NS: u32 = 4_000_000;
/// A frame's last line arrives at least this long after its trigger, and at most this long after
/// the next one.
pub const FRAME_END_MIN_NS: u32 = 2_000_000;
/// When the sensor's exposure may be written, for the next frame: from here... Written in the first
/// millisecond after a trigger, some of its registers count for the frame it started (measured).
pub const WRITE_FROM_NS: u32 = 1_500_000;
/// ...to here: the registers take up to [`WRITE_NS`].
pub const WRITE_TO_NS: u32 = PERIOD_NS - WRITE_NS;
/// Exposure, pulse and gain over SCCB: 1.4 ms at most (measured), and room for other tasks.
pub const WRITE_NS: u32 = 2_500_000;
/// Longest time from a trigger to its frame's end that is believed.
pub const FRAME_END_MAX_NS: u32 = 15_000_000;

/// The LEDs' longest pulse (FW-9).
pub const PULSE_MAX_NS: u32 = 500_000;
/// How much longer than set `STROBE` may last (FW-9's assumption, checked at boot).
pub const PULSE_TOLERANCE_NS: u32 = 50_000;
/// A pulse longer than this is a fault (FW-9).
pub const PULSE_FAULT_NS: u32 = PULSE_MAX_NS + PULSE_TOLERANCE_NS;
/// `LED_K`'s conversion starts this long before the pulse's end (FW-22: within its last 50 µs).
pub const SAMPLE_LEAD_NS: u32 = 50_000;
/// A conversion started closer than this to the pulse's end is not used: at 10 µs some caught
/// `LED_K` rising after the pulse.
pub const SAMPLE_HOLD_NS: u32 = 25_000;
/// Nor is one started sooner than this after the pulse's start: `LED_K_SENSE` needs 0.1 ms to
/// settle (FW-22), to within the 5 µs [`LED_PULSE_MIN_NS`] leaves.
pub const SAMPLE_SETTLE_NS: u32 = 95_000;
/// When `LED_K` is read between the pulses: the bank has recovered (led.md, Recovery).
pub const BETWEEN_NS: u32 = 5_500_000;

// Following the triggers.

// After an alarm fired, the next one is set in time, even when the look that finds it comes late.
const _: () = assert!(LOOK_NS + STALL_NS + ARM_AHEAD_NS < PERIOD_NS);
// One frame left out is told from none.
const _: () = assert!(PERIOD_NS < LEFT_OUT_NS && LEFT_OUT_NS < 2 * PERIOD_NS);
// A frame's end is after its own trigger's earliest...
const _: () = assert!(FRAME_END_MIN_NS < LATENCY_MIN_NS + READOUT_MIN_NS);
// ...and still believed as late after the next trigger as it may come.
const _: () = assert!(FRAME_END_MAX_NS > PERIOD_NS + FRAME_END_MIN_NS);

// The exposure is written once the longest one the LEDs light is over, and one look at least finds
// the time for it.
const _: () = assert!(WRITE_FROM_NS > LATENCY_MAX_NS + PULSE_FAULT_NS);
const _: () = assert!(WRITE_TO_NS - WRITE_FROM_NS > LOOK_NS + STALL_NS);

// Timing STROBE.

// The longest pulse that is no fault has ended when it is first looked at. 158 µs to spare: the
// sensor's latency sets it, which grows with the line time.
const _: () = assert!(READ_FROM_NS > LATENCY_MAX_NS + PULSE_FAULT_NS);
// The second pulse has not begun when it is last looked at. 174 µs to spare: the shortest readout
// sets it.
const _: () = assert!(READ_TO_NS < LATENCY_MIN_NS + READOUT_MIN_NS);
// One look falls between the two, after the longest stall as well. 0.1 ms to spare: statime's
// longest call sets it (a stall of 1.5 ms is the limit).
const _: () = assert!(READ_TO_NS - READ_FROM_NS > LOOK_NS + STALL_NS);

// The LEDs' pulse and LED_K.

// The host's automatic exposure and the board mean the same longest pulse.
const _: () = assert!(PULSE_MAX_NS == AUTO_EXPOSURE_CAP_NS);
// The exposure outlasts the pulse by at least 3 lines (FW-9).
const _: () = assert!(LED_SPARE_LINES >= 3);
// The conversion may start late. 25 µs to spare: how long interrupts may be masked, or served
// before the one that starts it, without losing the reading.
const _: () = assert!(SAMPLE_LEAD_NS > SAMPLE_HOLD_NS);
// LED_K_SENSE has settled in the shortest pulse. 5 µs to spare: the protocol's shortest pulse
// sets it.
const _: () = assert!(LED_PULSE_MIN_NS - SAMPLE_LEAD_NS >= SAMPLE_SETTLE_NS);
// The reading between the pulses is started at one look and taken at the next, before the next
// trigger. 833 µs to spare: the time the bank gets to recover sets it.
const _: () = assert!(BETWEEN_NS + 2 * LOOK_NS < PERIOD_NS);
