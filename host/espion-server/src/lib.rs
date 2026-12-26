//! espion-server: the host's tracking pipeline. It finds the camera boards and talks to them
//! over the camera stream of `espion-proto` (`docs/protocol.md`), groups their blobs by frame,
//! triangulates the markers with the rig's calibration and tracks them in 3D.
//!
//! - [`link`]: board addresses, interfaces and discovery.
//! - [`client`]: one board's camera stream, for a program that shows or measures its pictures.
//! - [`record`]: recordings of every datagram with its arrival time.
//! - [`pipeline`]: datagrams in, tracked markers out, with each board's health.
//! - [`ambient`]: each camera's ambient IR spots, learnt from its dark frames and masked.
//! - [`clock`]: network time placed on the host's clock, for the frames' latency.
//! - [`group`]: the boards' frames grouped by `k`, with a bounded wait.
//! - [`reconstruct`]: a frame set's blobs matched across cameras into 3D points.
//! - [`triangulate`]: one marker from its blobs in two or more cameras.
//! - [`track3d`]: the points tracked over frames into markers with stable IDs.
//! - [`video`]: the boards' live pictures, each with its own frame's blobs.
//! - [`jpeg`]: a picture's file checked and decoded.
//! - [`session`]: the live session with the boards: requests, polls, recording.
//! - [`take`]: recordings kept to be used again: started, checked, exported.
//! - [`replay`]: a recording through the pipeline.
//! - [`calibrate`]: the wand session fed from the pipeline (progress, solve) and the online
//!   upkeep (drift, refinement).
//! - [`score`]: the markers against a simulated session's ground truth.

pub mod ambient;
pub mod assess;
pub mod calibrate;
pub mod client;
pub mod clock;
pub mod group;
pub mod jpeg;
pub mod link;
pub mod pipeline;
pub mod reconstruct;
pub mod record;
pub mod replay;
pub mod score;
pub mod session;
mod socket;
pub mod take;
pub mod track3d;
pub mod triangulate;
pub mod video;
