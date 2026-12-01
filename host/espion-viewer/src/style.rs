//! Colours shared by the 3D view, the camera panels and the health panel.

use eframe::egui::Color32;
use espion_calib::{Mac, drift::Status};
use espion_server::{calibrate::BoardDrift, pipeline::BoardHealth};

use crate::worker::View;

/// Background of the 3D view and the camera panels.
pub const BACKGROUND: Color32 = Color32::from_rgb(16, 18, 22);
/// The floor grid and the room's edges.
pub const GRID: Color32 = Color32::from_rgb(52, 58, 68);
pub const ROOM: Color32 = Color32::from_rgb(90, 98, 112);
/// Markers and their reprojections.
pub const MARKER: Color32 = Color32::from_rgb(255, 214, 92);
/// The ground truth: true markers and true cameras.
pub const TRUTH: Color32 = Color32::from_rgb(190, 194, 204);
/// Blobs masked as ambient light.
pub const AMBIENT: Color32 = Color32::from_rgb(120, 124, 132);
/// A camera that needs attention ([`flagged`]).
pub const FLAGGED: Color32 = Color32::from_rgb(235, 64, 52);
/// Secondary text.
pub const MUTED: Color32 = Color32::from_rgb(150, 156, 168);

/// Camera colours, none of them red (that is [`FLAGGED`]).
const PALETTE: [Color32; 8] = [
    Color32::from_rgb(80, 170, 255),
    Color32::from_rgb(110, 220, 120),
    Color32::from_rgb(200, 120, 255),
    Color32::from_rgb(60, 215, 205),
    Color32::from_rgb(255, 160, 60),
    Color32::from_rgb(240, 110, 200),
    Color32::from_rgb(170, 200, 60),
    Color32::from_rgb(150, 150, 255),
];

/// A board's reprojection error above which its camera is flagged, px.
pub const REPROJECTION_FLAG_PX: f64 = 0.3;

/// The board needs attention: its accelerometer felt a bump, its blobs are off the
/// triangulated points by more than [`REPROJECTION_FLAG_PX`], or the upkeep finds it drifted
/// or bumped (`drift`, with a calibration).
pub fn flagged(b: &BoardHealth, drift: Option<&BoardDrift>) -> bool {
    b.bumped
        || b.reprojection_px > REPROJECTION_FLAG_PX
        || drift.is_some_and(|d| d.status != Status::Ok)
}

/// The upkeep's verdict in words.
pub fn drift_text(d: &BoardDrift) -> String {
    let status = match d.status {
        Status::Ok => "ok".to_owned(),
        Status::Drift { rms_px } => format!("drift ({rms_px:.3} px)"),
        Status::Bumped => "bumped".to_owned(),
    };
    match d.baseline_px {
        Some(b) => format!("{status}, RMS {:.3} px against {b:.3} px", d.rms_px),
        None => format!("{status}, baseline being learnt"),
    }
}

/// Each camera's colour, by its MAC's place among every MAC the view knows (the rig's and
/// the boards'), so a camera has the same colour in the 3D view and in its panel.
pub struct Colours {
    macs: Vec<Mac>,
}

impl Colours {
    pub fn new(view: &View) -> Self {
        let mut macs: Vec<Mac> = view
            .rig
            .cameras
            .iter()
            .map(|c| c.mac)
            .chain(view.boards.iter().map(|b| b.mac))
            .collect();
        macs.sort();
        macs.dedup();
        Self { macs }
    }

    pub fn of(&self, mac: Mac) -> Color32 {
        let i = self.macs.binary_search(&mac).unwrap_or(0);
        PALETTE[i % PALETTE.len()]
    }
}
