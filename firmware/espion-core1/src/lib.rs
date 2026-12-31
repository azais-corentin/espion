//! The blob detector and the frame copy on the second HP core of the ESP32-P4, started bare: no
//! scheduler, no interrupts, no critical section, no logging on core 1. `README.md` has the
//! rules for code on core 1 and the API.
//!
//! - [`start`] (core 0, once) starts core 1 on its own stack with the detector, its PIE token,
//!   its trap vector and the DMA channel of the strip copies; it returns the [`Core1`] handle,
//!   which lives for ever.
//! - Strips: core 0 builds a `CsiStrips` and gives it to [`Core1::hand_over`], which splits it,
//!   posts the `StripReader` to core 1 and returns the `StripControl`. Before each run (strip
//!   path stopped): [`Core1::set_stream`].
//! - Core 1 polls the reader and does the stream job: per strip the detector and the background
//!   sample (detection on, [`Core1::set_detect`]), a DMA copy of the strip into a frame buffer
//!   in PSRAM taken from a free set ([`give_frame`]), and the copied rows fed to the live JPEG
//!   encode ([`live_frame`]); a detector that cannot keep up with the strips goes on from the frame
//!   buffer ([`rows`]); per frame the refined measure of the kept blobs on the assembled
//!   frame (one blob per loop turn, between strips) and the [`FrameResult`], which hands the
//!   frame buffer to core 0. [`Core1::abort_stream`] and [`Core1::stream_idle`]: core 1 drops
//!   what it holds, between two strips or two blobs.
//! - Results go through an overwrite-never single-producer single-consumer queue ([`spsc`]),
//!   drained with [`Core1::pop_with`]; [`result_ready`] waits for the next one. [`health`] and
//!   [`Core1::turns`] check core 1's trap record and heartbeat.

#![no_std]

mod monitor;
pub mod rows;
mod runner;
pub mod spsc;

pub use monitor::{Health, health, report_dead, report_trap, result_ready, watch_results};
pub use runner::{
    Core1, FrameBuffers, FrameResult, LiveFrame, MAX_BLOBS, MAX_FRAME_BUFFERS, MAX_SPOTS,
    NO_BUFFER, Stalled, StreamDetect, StreamRun, Trap, copy_counts, give_frame, heartbeat,
    live_frame, now_cycles, release_encoder, stall, start, trap,
};

/// The dark skip of the detector on core 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipChoice {
    /// The portable skip (`espion_vision::Scalar`).
    Scalar,
    /// PIE (`esp32p4_pie::Pie`), enabled by core 1 for itself; the scalar skip if it refuses.
    Pie,
}
