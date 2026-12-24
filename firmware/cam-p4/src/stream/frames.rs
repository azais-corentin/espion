//! The frame buffers in PSRAM that core 1 assembles the frames in, and a captured frame held by the
//! send task (raw encodings). Each frame has one holder; dropping it gives the buffer back to
//! core 1's free set.

use core::ops::Deref;

use espion_core1::{FrameBuffers, give_frame};

use super::camera::BUFFER_LEN;

/// One being assembled by core 1 and one waiting for its refined measure, one being sent (raw)
/// or held by the live encode (JPEG), and two spares, so core 1 nearly always finds a free one at
/// a frame's start.
pub const BUFFERS: usize = 5;
const _: () = assert!(BUFFERS <= espion_core1::MAX_FRAME_BUFFERS);

/// The frame buffers ([`BUFFERS`] x [`BUFFER_LEN`]).
#[derive(Clone, Copy)]
pub(super) struct Pool {
    base: usize,
}

impl Pool {
    /// The pool on `mem` (at least [`BUFFERS`] x [`BUFFER_LEN`] bytes, 128-byte aligned, given
    /// for good); every buffer goes to core 1's free set.
    pub fn new(mem: &'static mut [u8]) -> Self {
        debug_assert!(mem.len() >= BUFFERS * BUFFER_LEN);
        let base = mem.as_mut_ptr() as usize;
        for i in 0..BUFFERS {
            give_frame(i as u8);
        }
        Self { base }
    }

    /// The buffers, as core 1's stream job takes them (`frame_bytes` set per run).
    pub const fn buffers(&self) -> FrameBuffers {
        FrameBuffers {
            base: self.base,
            stride: BUFFER_LEN,
            count: BUFFERS as u8,
            frame_bytes: 0,
        }
    }

    /// Frame buffer `index`, holding a frame of `len` bytes core 1 handed over.
    pub fn frame(&self, index: u8, len: usize) -> FrameBuf {
        assert!(usize::from(index) < BUFFERS && len <= BUFFER_LEN);
        // SAFETY: core 1 handed the buffer over with its result (its copies complete, its lines
        // invalidated); nobody writes it until this holder gives it back.
        let data = unsafe {
            core::slice::from_raw_parts(
                (self.base + usize::from(index) * BUFFER_LEN) as *const u8,
                len,
            )
        };
        FrameBuf { index, data }
    }
}

/// One captured frame; derefs to its bytes. Dropping it gives the buffer back.
pub(super) struct FrameBuf {
    index: u8,
    data: &'static [u8],
}

impl Deref for FrameBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data
    }
}

impl Drop for FrameBuf {
    fn drop(&mut self) {
        give_frame(self.index);
    }
}
