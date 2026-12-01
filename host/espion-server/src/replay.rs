//! Replaying a recording through the pipeline: the boards' datagrams at their recorded arrival
//! times, the pipeline polled at each, so the frames close as they did live (as fast as
//! possible, or paced in real time).

use std::{
    io::{self, Read},
    thread,
    time::{Duration, Instant},
};

use crate::{
    pipeline::{Pipeline, TrackedFrame},
    record::{Direction, Reader},
};

/// Feeds the recording to `pipeline`; each frame that closes goes to `on_frame`. With
/// `realtime`, datagrams are fed at their recorded pace. Returns the last arrival time.
pub fn replay<R: Read>(
    reader: &mut Reader<R>,
    pipeline: &mut Pipeline,
    realtime: bool,
    mut on_frame: impl FnMut(&Pipeline, &TrackedFrame),
) -> io::Result<u64> {
    let start = Instant::now();
    let mut out = Vec::new();
    let mut last = 0;
    while let Some(r) = reader.next_record()? {
        if r.direction != Direction::In {
            continue;
        }
        if realtime {
            let due = Duration::from_nanos(r.at_ns);
            if let Some(wait) = due.checked_sub(start.elapsed()) {
                thread::sleep(wait);
            }
        }
        pipeline.poll(r.at_ns, &mut out);
        for f in out.drain(..) {
            on_frame(pipeline, &f);
        }
        pipeline.ingest(r.at_ns, r.board, &r.datagram);
        last = r.at_ns;
    }
    // The sets still open close when their wait ends, as they would have live.
    while let Some(d) = pipeline.deadline() {
        pipeline.poll(d, &mut out);
        for f in out.drain(..) {
            on_frame(pipeline, &f);
        }
    }
    Ok(last)
}
