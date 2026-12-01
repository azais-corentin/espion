//! espion-server: the host's tracking pipeline. It finds the camera boards and talks to them
//! over the camera stream of `espion-proto` (`docs/protocol.md`), groups their blobs by frame,
//! triangulates the markers with the rig's calibration and tracks them in 3D.
//!
//! - [`link`]: board addresses, interfaces and discovery.

pub mod link;
