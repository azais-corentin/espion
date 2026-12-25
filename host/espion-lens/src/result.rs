//! A measured lens as a file: TOML, one a measurement, in the user's data directory.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::{Deserialize, Serialize};

use crate::{camera::short, lens::Lens, session::Outcome};

const ABOUT: &str = "\
# A camera's lens, measured by espion-lens from video of a screen. Visible light: at the 850 nm of
# the tracking the focal length can differ slightly. Not a rig file: it holds no pose.
# Radial factor: 1 + k1 r^2 + k2 r^4 + ..., all terms together; leaving one out spoils the others.

";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct File {
    /// The camera's MAC address.
    pub camera: String,
    /// When, UTC.
    pub date: String,
    pub frames: usize,
    pub frames_left_out: usize,
    /// Root mean square error on the frames left out of the fit, pixels at full resolution, with
    /// the terms used and with three.
    pub error_px: f64,
    pub error_three_terms_px: f64,
    pub distortion: Distortion,
    pub full: Window,
    pub binned: Window,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Distortion {
    pub k: Vec<f64>,
    pub p1: f64,
    pub p2: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub width: u16,
    pub height: u16,
    pub fx: f64,
    pub fy: f64,
    pub cx: f64,
    pub cy: f64,
}

impl Window {
    fn of(l: &Lens) -> Self {
        Self {
            width: l.width,
            height: l.height,
            fx: l.fx,
            fy: l.fy,
            cx: l.cx,
            cy: l.cy,
        }
    }
}

impl File {
    pub fn new(mac: [u8; 6], o: &Outcome, now: SystemTime) -> Self {
        let l = &o.lens;
        Self {
            camera: mac.map(|b| format!("{b:02x}")).join(":"),
            date: espion_server::take::date(now),
            frames: o.frames,
            frames_left_out: o.left_out,
            error_px: o.error(),
            error_three_terms_px: o.errors[0],
            distortion: Distortion {
                k: l.k[..o.terms].to_vec(),
                p1: l.p1,
                p2: l.p2,
            },
            full: Window::of(l),
            binned: Window::of(&l.binned()),
        }
    }

    /// Writes it into `folder`; its name is the camera's and the date.
    pub fn save(&self, folder: &Path) -> io::Result<PathBuf> {
        fs::create_dir_all(folder)?;
        let name = format!("{}-{}", self.camera, self.date).replace(':', "");
        let path = folder.join(format!("{name}.toml"));
        let text = toml::to_string(self).map_err(io::Error::other)?;
        fs::write(&path, format!("{ABOUT}{text}"))?;
        Ok(path)
    }
}

/// Where the results go by default.
pub fn folder() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share");
    data.unwrap_or_else(home).join("espion/lens")
}

/// The result in a few lines.
pub fn report(mac: [u8; 6], o: &Outcome) -> String {
    let (l, b) = (&o.lens, o.lens.binned());
    let k: Vec<String> = l.k[..o.terms].iter().map(|k| format!("{k:.4}")).collect();
    let field = l.field().map_or(String::new(), |[w, h, d]| {
        format!("\n  field of view   {w:.1}° across, {h:.1}° high, {d:.1}° corner to corner")
    });
    let three = match o.three_terms {
        Some(a) if o.terms > 3 => format!(
            "\n  with k1..k3 only: error {:.2} px, off by {:.2} px in the median, {:.1} px in a corner",
            o.errors[0], a.median, a.corner
        ),
        _ => String::new(),
    };
    format!(
        "camera {}: {} frames, {} left out\n  \
         focal length    {:.1} / {:.1} px ({:.1} / {:.1} binned)\n  \
         optical centre  {:.1}, {:.1} ({:.1}, {:.1} binned){field}\n  \
         distortion      k {}, p {:.5}, {:.5}\n  \
         error           {:.2} px on the frames left out{three}",
        short(mac),
        o.frames,
        o.left_out,
        l.fx,
        l.fy,
        b.fx,
        b.fy,
        l.cx,
        l.cy,
        b.cx,
        b.cy,
        k.join(", "),
        l.p1,
        l.p2,
        o.error(),
    )
}
