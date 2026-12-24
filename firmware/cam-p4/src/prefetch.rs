//! Manual L1 data preload for core 0's reads of PSRAM: the body copy of every datagram sent beside
//! smoltcp ([`crate::net::chunk`]). The bytes read are preloaded, and while the sender waits, the
//! next ones: the fastest mode measured (`firmware/poc-p4-stream/README.md`, "Measured: plan step
//! 6.2").
//!
//! **No stale line.** A preload loads lines whether or not a DMA still writes them. Here it only
//! ever loads lines of the buffer being read: a frame core 1 assembled or a JPEG file, whose
//! lines were invalidated after the DMA's last write and which its holder keeps until it calls
//! [`settle`]; nobody writes or invalidates it in between.
//!
//! **Beside core 1.** The chip has one set of each prefetch register group. The manual preload is
//! this side's; the L1 data autoload is core 1's (`espion-core1` sets it around every strip).
//! Nothing on core 0 may write the autoload registers.

use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use esp32p4_cache::prefetch;

/// The first line of the range preloaded last, which may still be in flight (0: none since the
/// last [`settle`]).
static AHEAD: AtomicUsize = AtomicUsize::new(0);

/// The 128-byte line of the L2 cache in PSRAM, the larger of the two levels' lines.
const LINE: usize = 128;

/// The lines of `src`: the first one's address and the length, or `None` for nothing to
/// preload (empty, or in internal RAM).
fn lines(src: &[u8]) -> Option<(usize, usize)> {
    let addr = src.as_ptr() as usize;
    if src.is_empty() || esp32p4_cache::in_l2mem(addr, src.len()) {
        return None;
    }
    let start = addr & !(LINE - 1);
    let len = (addr + src.len()).next_multiple_of(LINE) - start;
    Some((start, len.min(prefetch::L1D_PRELOAD_MAX & !(LINE - 1))))
}

/// Runs `f`, which reads `src`, with `src` preloaded (by the [`ahead`] before, unless the reader
/// moved).
#[inline]
pub fn reading<R>(src: &[u8], f: impl FnOnce() -> R) -> R {
    if let Some((start, len)) = lines(src)
        && AHEAD.load(Relaxed) != start
    {
        prefetch::l1d_preload(start, len);
        AHEAD.store(start, Relaxed);
    }
    f()
}

/// Starts the preload of `next`, what the reader will read next from the buffer it holds, and
/// leaves it running until the next [`reading`] or [`settle`].
pub fn ahead(next: &[u8]) {
    if let Some((start, len)) = lines(next) {
        prefetch::l1d_preload(start, len);
        AHEAD.store(start, Relaxed);
    }
}

/// Waits for a preload left running. Before the buffer read is given back.
pub fn settle() {
    if AHEAD.swap(0, Relaxed) != 0 {
        prefetch::l1d_preload_wait();
    }
}
