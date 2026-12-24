//! Who each camera is and how it is doing, the same everywhere in the window.
//!
//! Cameras are numbered by MAC order among every camera the view knows (the rig's, the
//! boards', the simulation's), so "Cam 3" is the same board in the 3D view, its panel, the
//! health list and the simulation's buttons, from run to run. Each has a colour too, but its
//! number is always beside it: colour is never the only cue.

use eframe::egui::Color32;
use espion_calib::{Mac, drift::Status};
use espion_proto::cam::{LedFault, LedStatus, LedWait, PtpPort};
use espion_server::{calibrate::BoardDrift, pipeline::BoardHealth, session::LinkStatus};

use crate::{
    fmt,
    history::Rates,
    theme::{CAMERA_COLOURS, Tone},
    worker::View,
};

/// A board's reprojection error above which its camera is off its calibration, px.
pub const REPROJECTION_FLAG_PX: f64 = 0.3;

/// The cameras the view knows, in MAC order.
pub struct Ident {
    macs: Vec<Mac>,
}

impl Ident {
    pub fn new(view: &View) -> Self {
        let mut macs: Vec<Mac> = view
            .rig
            .cameras
            .iter()
            .map(|c| c.mac)
            .chain(view.boards.iter().map(|b| b.mac))
            .chain(view.truth.iter().flat_map(|t| {
                t.boards
                    .iter()
                    .copied()
                    .chain(t.rig.cameras.iter().map(|c| c.mac))
            }))
            .collect();
        macs.sort();
        macs.dedup();
        Self { macs }
    }

    /// Every camera, in order.
    pub fn macs(&self) -> &[Mac] {
        &self.macs
    }

    /// The camera's number, from 1.
    pub fn number(&self, mac: Mac) -> usize {
        self.macs.binary_search(&mac).map_or(0, |i| i + 1)
    }

    pub fn name(&self, mac: Mac) -> String {
        format!("Cam {}", self.number(mac))
    }

    pub fn colour(&self, mac: Mac) -> Color32 {
        let n = self.number(mac).max(1);
        CAMERA_COLOURS[(n - 1) % CAMERA_COLOURS.len()]
    }

    /// The camera's name with its MAC's tail, for messages: "Cam 3 (ae:17:02)".
    pub fn long_name(&self, mac: Mac) -> String {
        format!("{} ({})", self.name(mac), fmt::short_mac(mac))
    }

    /// `text` with every known camera's MAC written as its name ("Cam 3 (ae:17:02)"), so
    /// the pipeline's messages speak the window's language.
    pub fn rename(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for &m in &self.macs {
            let s = m.to_string();
            if out.contains(&s) {
                let name = self.long_name(m);
                for prefix in ["camera ", "Camera "] {
                    out = out.replace(&format!("{prefix}{s}"), &name);
                }
                out = out.replace(&s, &name);
            }
        }
        out
    }
}

/// A camera's condition in one word, and what it means for the operator.
#[derive(Debug, Clone, PartialEq)]
pub struct CamStatus {
    pub tone: Tone,
    pub label: &'static str,
    pub detail: String,
}

impl CamStatus {
    fn new(tone: Tone, label: &'static str, detail: impl Into<String>) -> Self {
        Self {
            tone,
            label,
            detail: detail.into(),
        }
    }

    /// The camera needs attention (a warning or an error).
    pub fn flagged(&self) -> bool {
        matches!(self.tone, Tone::Warn | Tone::Error)
    }
}

/// The MAC a PTP clock identity is made from: a board's is the MAC and two zeros (statime), a
/// simulated board's or ptp4l's has ff:fe in its middle. `None` for any other.
pub fn clock_mac(id: [u8; 8]) -> Option<Mac> {
    match id {
        [a, b, c, 0xff, 0xfe, d, e, f] | [a, b, c, d, e, f, 0, 0] => Some(Mac([a, b, c, d, e, f])),
        _ => None,
    }
}

/// The clock's state in words.
pub fn clock_text(port: PtpPort) -> &'static str {
    match port {
        PtpPort::Initializing => "starting",
        PtpPort::Faulty => "faulty",
        PtpPort::Disabled => "off",
        PtpPort::Listening => "looking for the reference",
        PtpPort::PreMaster => "becoming the reference",
        PtpPort::Master => "reference clock",
        PtpPort::Passive => "passive",
        PtpPort::Uncalibrated => "locking",
        PtpPort::Slave => "locked",
    }
}

/// What the IR LEDs do, in words.
pub fn led_text(s: LedStatus) -> (Tone, &'static str) {
    match s {
        LedStatus::Off => (Tone::Neutral, "off"),
        LedStatus::Starting => (Tone::Neutral, "starting"),
        LedStatus::On => (Tone::Ok, "on"),
        LedStatus::Waiting(w) => match w {
            LedWait::Usb => (Tone::Warn, "off: on USB power, they need PoE"),
            LedWait::PowerLost => (
                Tone::Warn,
                "off: the PoE power dropped out, restart the camera",
            ),
            LedWait::NotTriggered => (Tone::Neutral, "waiting for the camera"),
            LedWait::ShortExposure => (Tone::Warn, "off: the exposure is too short"),
        },
        LedStatus::Stopped(f) => (
            Tone::Error,
            match f {
                LedFault::Hot => "stopped: the camera is too hot",
                LedFault::NoSupply => "stopped: no supply voltage, or a broken LED",
                LedFault::NoCurrent => "stopped: no current flows",
                LedFault::NoReading => "stopped: their voltage can't be read",
                LedFault::LongPulse => "stopped: a flash was too long",
                LedFault::LowSupply => "stopped: they need more voltage than there is",
                LedFault::Shorted => "stopped: an LED is shorted",
            },
        ),
    }
}

/// The link's set-up in words, and whether it is usable.
pub fn link_text(s: &LinkStatus) -> (Tone, String) {
    if let Some(v) = s.version {
        return (
            Tone::Error,
            format!(
                "speaks protocol {v}, this viewer {}: update one of them",
                espion_proto::VERSION
            ),
        );
    }
    if let Some(e) = s.refused {
        return (Tone::Error, format!("refused its settings ({e:?})"));
    }
    match (s.answered, s.ready) {
        (false, _) => (Tone::Error, "not answering".to_owned()),
        (true, false) => (Tone::Neutral, "being set up".to_owned()),
        (true, true) => (Tone::Ok, "ready".to_owned()),
    }
}

/// How a camera is doing: its link, a knock, its calibration, its clock.
pub fn status(
    b: Option<&BoardHealth>,
    link: Option<&LinkStatus>,
    drift: Option<&BoardDrift>,
    calibrated: bool,
    rates: Option<&Rates>,
    drift_limit_px: f64,
) -> CamStatus {
    if let Some(s) = link {
        if s.version.is_some() {
            return CamStatus::new(Tone::Error, "Wrong protocol", link_text(s).1);
        }
        if s.refused.is_some() {
            return CamStatus::new(Tone::Error, "Refused set-up", link_text(s).1);
        }
        if !s.answered {
            return CamStatus::new(
                Tone::Error,
                "Not answering",
                "No answer on the network: check its power and cable",
            );
        }
        if !s.ready {
            return CamStatus::new(Tone::Neutral, "Setting up", "Its settings are being sent");
        }
    }
    let Some(b) = b else {
        return CamStatus::new(Tone::Neutral, "Waiting", "No frame from it yet");
    };
    if b.bumped || drift.is_some_and(|d| d.status == Status::Bumped) {
        return CamStatus::new(
            Tone::Error,
            "Bumped",
            "It was knocked and may have moved. Check it, then refine the camera positions or \
             run a new wand session; or clear the knock if it did not move. It stays flagged \
             until then.",
        );
    }
    if let Some(d) = drift
        && let Status::Drift { rms_px } = d.status
    {
        return CamStatus::new(
            Tone::Warn,
            "Drifting",
            format!(
                "Its blobs are {} off the tracked markers, over the {} limit: refine the camera \
                 positions",
                fmt::px(rms_px),
                fmt::px(drift_limit_px)
            ),
        );
    }
    if calibrated && b.reprojection_px > REPROJECTION_FLAG_PX {
        return CamStatus::new(
            Tone::Warn,
            "Off calibration",
            format!(
                "Reprojection error {}, over the {} limit: refine the camera positions",
                fmt::px(b.reprojection_px),
                fmt::px(REPROJECTION_FLAG_PX)
            ),
        );
    }
    let locked = b
        .ptp()
        .is_some_and(|p| matches!(p.port, PtpPort::Slave | PtpPort::Master));
    let unlocked_now = rates.is_some_and(|r| r.frames > 0 && r.unlocked * 2 > r.frames);
    if !locked || unlocked_now {
        let what = b.ptp().map_or("no clock", |p| clock_text(p.port));
        return CamStatus::new(
            Tone::Warn,
            "Clock not locked",
            format!("Clock {what}: its frames cannot be matched to the others'"),
        );
    }
    if let Some(l) = b.state.and_then(|s| s.leds) {
        let (tone, text) = led_text(l.status);
        if matches!(tone, Tone::Warn | Tone::Error) {
            return CamStatus::new(
                tone,
                "LEDs off",
                format!("Its infrared LEDs are {text}: it sees no markers"),
            );
        }
    }
    if !calibrated {
        return CamStatus::new(
            Tone::Neutral,
            "Uncalibrated",
            "Not in the rig's calibration: run a wand session",
        );
    }
    CamStatus::new(Tone::Ok, "Healthy", "Locked, calibrated, nothing unusual")
}
