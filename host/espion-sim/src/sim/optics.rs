//! What a camera makes of a marker: its spot (centre through the true lens, width from the
//! projected sphere and the lens blur, flux from the LED ring's light coming back), whether
//! it is seen at all (in front, in the window, not behind an occluder; a sphere is seen from
//! any side), and the analytic blob path: the spots measured as the board's detector would,
//! without a frame.
//!
//! Brightness: a marker's image has a radiance (8-bit level above the background) of
//! [`OpticsConfig::radiance_1m`] at 1 m on the optical axis, falling with the square of the
//! distance and with `cos^n` of the angle off the LED ring's axis (the lens's); its flux is
//! that radiance over the sphere's projected disc. The spot is a Gaussian of that flux whose
//! σ combines the disc's (radius / 2) and the lens blur, integrated over each pixel: the
//! analytic and the rendered paths share [`pixel_weights`].

use espion_calib::Camera;
use espion_proto::cam::{Blob, DetectSettings, SUBPIXEL};
use espion_vision::auto::{self, Background};
use nalgebra::{Point3, Vector2};

use super::{
    config::{OpticsConfig, Resolution},
    noise::{self, key},
    scene::{MarkerId, Occluder},
};

/// What made a spot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Marker(MarkerId),
    /// Ambient spot `i` of the camera (static ones first, then flickering ones).
    Ambient(u16),
}

/// A light spot on a camera's window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub source: Source,
    /// Centre, px (pixel centres at integer coordinates).
    pub x: f64,
    pub y: f64,
    /// Gaussian σ, px.
    pub sigma: f64,
    /// Light above the background summed over the spot, 8-bit units, before saturation.
    pub flux: f64,
}

impl Spot {
    /// Height of the continuous Gaussian at its centre.
    pub fn amplitude(&self) -> f64 {
        self.flux / (std::f64::consts::TAU * self.sigma * self.sigma)
    }

    /// How far from its centre the spot adds half a level or more, px.
    pub fn reach(&self) -> f64 {
        self.sigma * (2.0 * (2.0 * self.amplitude()).max(1.0).ln()).sqrt()
    }

    /// Radius of its core above `level`, px (0 if it does not reach it).
    fn core(&self, level: f64) -> f64 {
        let a = self.amplitude();
        if a > level {
            self.sigma * (2.0 * (a / level).ln()).sqrt()
        } else {
            0.0
        }
    }
}

/// The error function (Abramowitz and Stegun 7.1.26, within 1.5e-7).
pub fn erf(x: f64) -> f64 {
    let s = x.signum();
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-x * x).exp();
    s * y
}

/// The share of a 1D Gaussian of `centre` and `sigma` falling on each pixel from `first` on,
/// into `out` (one per element).
pub fn pixel_weights(centre: f64, sigma: f64, first: i32, out: &mut [f64]) {
    let k = 1.0 / (sigma * std::f64::consts::SQRT_2);
    let mut lo = erf((f64::from(first) - 0.5 - centre) * k);
    for (i, w) in out.iter_mut().enumerate() {
        let hi = erf((f64::from(first) + i as f64 + 0.5 - centre) * k);
        *w = 0.5 * (hi - lo);
        lo = hi;
    }
}

/// Whether the segment from `eye` to `p` passes through occluder `o` (a solid cylinder from
/// the floor to its height).
pub fn occluded(eye: &Point3<f64>, p: &Point3<f64>, o: &Occluder) -> bool {
    let d = p - eye;
    let e = Vector2::new(eye.x - o.centre.x, eye.y - o.centre.y);
    let dxy = Vector2::new(d.x, d.y);
    let a = dxy.norm_squared();
    let c = e.norm_squared() - o.radius * o.radius;
    let (u0, u1) = if a < 1e-18 {
        if c > 0.0 {
            return false;
        }
        (0.0, 1.0)
    } else {
        let b = 2.0 * e.dot(&dxy);
        let disc = b * b - 4.0 * a * c;
        if disc < 0.0 {
            return false;
        }
        let r = disc.sqrt();
        (
            ((-b - r) / (2.0 * a)).max(0.0),
            ((-b + r) / (2.0 * a)).min(1.0),
        )
    };
    if u0 > u1 {
        return false;
    }
    let (z0, z1) = (eye.z + u0 * d.z, eye.z + u1 * d.z);
    z0.min(z1) <= o.height && z0.max(z1) >= 0.0
}

/// The optics of the rig's cameras in the streamed window.
#[derive(Debug, Clone, Copy)]
pub struct Optics {
    /// Lens blur σ in the window's pixels.
    pub blur: f64,
    pub radiance_1m: f64,
    pub ring_exponent: f64,
    /// Background level, 8-bit.
    pub background: u8,
    /// The detection threshold of a frame of this background (8-bit, the board's automatic
    /// one).
    pub threshold: u8,
}

impl Optics {
    /// The optics of `cfg` in a window of `resolution`.
    pub fn new(cfg: &OpticsConfig, resolution: Resolution) -> Self {
        let bg = Background {
            median: cfg.background,
            sigma: cfg.background_sigma.round().clamp(0.0, 255.0) as u8,
        };
        Self {
            blur: cfg.blur_px * 0.5 / resolution.scale(),
            radiance_1m: cfg.radiance_1m,
            ring_exponent: cfg.ring_exponent,
            background: cfg.background,
            threshold: auto::threshold_raw8(bg),
        }
    }

    /// The spot of a sphere of `radius` centred at `p` in `cam`, or `None` when the camera
    /// cannot see it: behind the camera, beyond the lens model's monotonic range (`max_r2`,
    /// the camera's [`Distortion::max_r2`](espion_calib::Distortion::max_r2), given since it
    /// is a search), its centre outside the window, or behind an occluder.
    pub fn marker(
        &self,
        cam: &Camera,
        max_r2: f64,
        source: Source,
        p: &Point3<f64>,
        radius: f64,
        occluders: &[Occluder],
    ) -> Option<Spot> {
        let c = cam.to_camera(p);
        if c.z <= radius {
            return None;
        }
        let k = &cam.intrinsics;
        let n = Vector2::new(c.x / c.z, c.y / c.z);
        if n.norm_squared() >= max_r2 {
            return None;
        }
        let px = k.pixel(n);
        if !k.contains(px) {
            return None;
        }
        let eye = cam.centre();
        if occluders.iter().any(|o| occluded(&eye, p, o)) {
            return None;
        }
        // The disc's radius through the lens: the pinhole's, scaled by the distortion's local
        // magnification.
        let j = k.distortion.jacobian(n);
        let magnification = (j[0][0] * j[1][1] - j[0][1] * j[1][0]).abs().sqrt();
        let d2 = c.coords.norm_squared();
        let r = (k.fx * k.fy).sqrt() * magnification * radius / (d2 - radius * radius).sqrt();
        let sigma = (self.blur * self.blur + r * r / 4.0).sqrt();
        let cos = c.z / d2.sqrt();
        let radiance = self.radiance_1m / d2 * cos.powf(self.ring_exponent);
        Some(Spot {
            source,
            x: px.x,
            y: px.y,
            sigma,
            flux: radiance * std::f64::consts::PI * r * r,
        })
    }
}

/// No blob.
pub const NONE: u32 = u32::MAX;

/// Spots closer than this many of their mean σ come out as one blob: the board's detector
/// splits two equal Gaussians when the dip between them falls below 2/5 of their peaks, at
/// about 3.6 σ.
pub const MERGE_SIGMAS: f64 = 3.5;

/// The analytic blob path: the spots of a frame measured as the board would, from their
/// pixel-integrated profiles without a frame or noise but on the centres.
#[derive(Debug, Clone, Default)]
pub struct Analytic {
    parent: Vec<usize>,
    order: Vec<(usize, usize)>,
    wx: Vec<f64>,
    wy: Vec<f64>,
    perm: Vec<usize>,
    renumber: Vec<u32>,
    /// Scratch of [`merged`].
    row: Vec<(f64, f64)>,
    /// Prefix sums of a lone spot's column weights.
    pre: Vec<f64>,
    /// Each spot's saturated core plus its σ: a pair closer than the sum of theirs merges.
    core: Vec<f64>,
    found: Vec<Blob>,
    group: Vec<u32>,
}

/// What a frame's detection gave besides its blobs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Detected {
    /// Blobs found before the area filter.
    pub found: usize,
    /// Blobs the area filter dropped.
    pub filtered: usize,
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Area, peak and flux (8-bit, above the background `bg`) of one spot of `flux` whose
/// pixel weights are `wx` and `wy`, at threshold `thr`: per row, the pixels above any level
/// are one run around the column of the largest weight (the weights are unimodal), found by
/// bisection, and the light of a run is a difference of prefix sums. So a large spot costs its
/// rows, not its pixels. The flux is not rounded pixel by pixel.
fn lone(
    flux: f64,
    wx: &[f64],
    wy: &[f64],
    pre: &mut Vec<f64>,
    bg: f64,
    thr: f64,
) -> (u32, f64, f64) {
    pre.clear();
    pre.push(0.0);
    let mut sum = 0.0;
    let (mut c, mut wc) = (0, 0.0);
    for (i, &w) in wx.iter().enumerate() {
        sum += w;
        pre.push(sum);
        if w > wc {
            (c, wc) = (i, w);
        }
    }
    // The run of columns whose weight is at least `a`; empty: (c, c).
    let run = |a: f64| {
        let l = wx[..=c].partition_point(|&w| w < a);
        let r = c + wx[c..].partition_point(|&w| w >= a);
        if l < r { (l, r) } else { (c, c) }
    };
    let saturation = 255.0 - bg;
    let (mut area, mut peak, mut light) = (0u32, 0.0f64, 0.0);
    for &w in wy {
        let rf = flux * w;
        if rf * wc < 0.5 {
            continue;
        }
        // A pixel's level, round(bg + v), reaches `thr` from v ≥ thr − bg − 0.5.
        let (l, r) = run((thr - bg - 0.5) / rf);
        area += (r - l) as u32;
        let (lo, hi) = run(0.5 / rf);
        let (sl, sr) = run((saturation - 0.5) / rf);
        light += saturation * (sr - sl) as f64 + rf * (pre[sl] - pre[lo] + pre[hi] - pre[sr]);
        peak = peak.max((bg + rf * wc).round().min(255.0));
    }
    (area, peak, light)
}

/// Area, peak and flux of a cluster of `members` (in the order of their weights in `wx` and
/// `wy`) on its `w` × `h` window, pixel by pixel, at background `bg` and threshold `thr`; rows
/// no member lifts by half a level are skipped. `row`: scratch.
fn merged(
    row: &mut Vec<(f64, f64)>,
    wx: &[f64],
    wy: &[f64],
    spots: &[Spot],
    members: &[(usize, usize)],
    (w, h): (usize, usize),
    (bg, thr): (f64, f64),
) -> (u32, f64, f64) {
    // Per member: its light on the present row, and its largest column weight.
    row.clear();
    for m in 0..members.len() {
        let most = wx[m * w..(m + 1) * w].iter().fold(0.0f64, |a, &b| a.max(b));
        row.push((0.0, most));
    }
    let (mut area, mut peak, mut flux) = (0u32, 0.0f64, 0.0);
    for y in 0..h {
        let mut most = 0.0;
        for (m, &(_, i)) in members.iter().enumerate() {
            let f = spots[i].flux * wy[m * h + y];
            row[m].0 = f;
            most += f * row[m].1;
        }
        if most < 0.5 {
            continue;
        }
        for x in 0..w {
            let v: f64 = row
                .iter()
                .enumerate()
                .map(|(m, r)| r.0 * wx[m * w + x])
                .sum();
            let level = (bg + v).round().min(255.0);
            area += u32::from(level >= thr);
            peak = peak.max(level);
            flux += (level - bg).max(0.0);
        }
    }
    (area, peak, flux)
}

impl Analytic {
    /// The blobs of `spots` in a `width` × `height` window of `optics`, after the area filter
    /// of `detect`, in the detector's (raster) order, into `blobs` (cleared), with ID 0.
    /// Spots too close to split merge into one when `merge`. Each centre gets Gaussian noise
    /// of σ `noise_px` from seed hash `h`. `group[i]` is the index in `blobs` of the blob spot
    /// `i` went into, or [`NONE`].
    #[expect(clippy::too_many_arguments, reason = "one frame's whole context")]
    pub fn detect(
        &mut self,
        spots: &[Spot],
        optics: &Optics,
        (width, height): (u16, u16),
        detect: &DetectSettings,
        merge: bool,
        noise_px: f64,
        h: u64,
        blobs: &mut Vec<Blob>,
        group: &mut Vec<u32>,
    ) -> Detected {
        let n = spots.len();
        let bg = f64::from(optics.background);
        let saturation = 255.0 - bg;
        self.parent.clear();
        self.parent.extend(0..n);
        if merge {
            self.core.clear();
            self.core
                .extend(spots.iter().map(|s| s.core(saturation) + s.sigma));
            for i in 0..n {
                for j in i + 1..n {
                    let (a, b) = (&spots[i], &spots[j]);
                    let mean = (a.sigma + b.sigma) / 2.0;
                    let limit = (MERGE_SIGMAS * mean).max(self.core[i] + self.core[j]);
                    let d2 = (a.x - b.x).powi(2) + (a.y - b.y).powi(2);
                    if d2 < limit * limit {
                        let (ra, rb) = (root(&mut self.parent, i), root(&mut self.parent, j));
                        self.parent[ra.max(rb)] = ra.min(rb);
                    }
                }
            }
        }
        self.order.clear();
        for i in 0..n {
            let r = root(&mut self.parent, i);
            self.order.push((r, i));
        }
        self.order.sort_unstable();
        self.found.clear();
        self.group.clear();
        self.group.resize(n, NONE);
        let thr = f64::from(optics.threshold);
        let mut start = 0;
        while start < n {
            let r = self.order[start].0;
            let end = start + self.order[start..].partition_point(|o| o.0 == r);
            let members = &self.order[start..end];
            start = end;
            // The members' window, clipped to the frame.
            let (mut x0, mut x1, mut y0, mut y1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
            for &(_, i) in members {
                let s = &spots[i];
                let reach = s.reach().min(64.0) + 1.0;
                x0 = x0.min((s.x - reach).floor() as i32);
                x1 = x1.max((s.x + reach).ceil() as i32);
                y0 = y0.min((s.y - reach).floor() as i32);
                y1 = y1.max((s.y + reach).ceil() as i32);
            }
            let (x0, y0) = (x0.max(0), y0.max(0));
            let (x1, y1) = (x1.min(i32::from(width) - 1), y1.min(i32::from(height) - 1));
            if x0 > x1 || y0 > y1 {
                continue;
            }
            let (w, hh) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
            self.wx.clear();
            self.wx.resize(w * members.len(), 0.0);
            self.wy.clear();
            self.wy.resize(hh * members.len(), 0.0);
            for (m, &(_, i)) in members.iter().enumerate() {
                let s = &spots[i];
                pixel_weights(s.x, s.sigma, x0, &mut self.wx[m * w..(m + 1) * w]);
                pixel_weights(s.y, s.sigma, y0, &mut self.wy[m * hh..(m + 1) * hh]);
            }
            let (area, peak, flux) = if let [(_, i)] = members {
                lone(spots[*i].flux, &self.wx, &self.wy, &mut self.pre, bg, thr)
            } else {
                merged(
                    &mut self.row,
                    &self.wx,
                    &self.wy,
                    spots,
                    members,
                    (w, hh),
                    (bg, thr),
                )
            };
            if area == 0 {
                continue;
            }
            // The flux-weighted centre and second moment of the members.
            let total: f64 = members.iter().map(|&(_, i)| spots[i].flux).sum();
            let (mut cx, mut cy) = (0.0, 0.0);
            for &(_, i) in members {
                cx += spots[i].x * spots[i].flux / total;
                cy += spots[i].y * spots[i].flux / total;
            }
            let var: f64 = members
                .iter()
                .map(|&(_, i)| {
                    let s = &spots[i];
                    let d2 = (s.x - cx).powi(2) + (s.y - cy).powi(2);
                    s.flux / total * (s.sigma * s.sigma + d2 / 2.0)
                })
                .sum();
            let first = members[0].1 as u64;
            let cx = cx + noise_px * noise::gauss(key(h, &[first, 0]));
            let cy = cy + noise_px * noise::gauss(key(h, &[first, 1]));
            let sub = f64::from(SUBPIXEL);
            let index = self.found.len() as u32;
            for &(_, i) in members {
                self.group[i] = index;
            }
            self.found.push(Blob {
                id: 0,
                x: (cx.max(0.0) * sub).round() as u32,
                y: (cy.max(0.0) * sub).round() as u32,
                width: (var.sqrt() * sub).round().min(f64::from(u16::MAX)) as u16,
                flux: flux.round() as u32,
                area: area.min(u32::from(u16::MAX)) as u16,
                peak: peak as u8,
            });
        }
        // Raster order, then the area filter.
        self.perm.clear();
        self.perm.extend(0..self.found.len());
        self.perm
            .sort_by_key(|&b| (self.found[b].y >> 8, self.found[b].x));
        blobs.clear();
        self.renumber.clear();
        self.renumber.resize(self.found.len(), NONE);
        let mut filtered = 0;
        for &b in &self.perm {
            let blob = self.found[b];
            if detect.keeps(blob.area) {
                self.renumber[b] = blobs.len() as u32;
                blobs.push(blob);
            } else {
                filtered += 1;
            }
        }
        group.clear();
        group.extend(self.group.iter().map(|&g| {
            if g == NONE {
                NONE
            } else {
                self.renumber[g as usize]
            }
        }));
        Detected {
            found: self.found.len(),
            filtered,
        }
    }
}

#[cfg(test)]
mod tests {
    use espion_calib::{Intrinsics, Mac};
    use nalgebra::{Isometry3, Point2};

    use super::*;

    fn optics() -> Optics {
        Optics::new(&OpticsConfig::default(), Resolution::Binned)
    }

    #[test]
    fn pixel_weights_add_up_and_centre() {
        let mut w = [0.0; 21];
        pixel_weights(10.3, 1.2, 0, &mut w);
        let sum: f64 = w.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
        let mean: f64 = w.iter().enumerate().map(|(i, w)| i as f64 * w).sum();
        assert!((mean - 10.3).abs() < 1e-6, "{mean}");
    }

    #[test]
    fn occluders_block_what_passes_through_them() {
        let o = Occluder {
            centre: Point2::new(0.0, 0.0),
            radius: 0.2,
            height: 1.8,
        };
        let eye = Point3::new(2.0, 0.0, 2.4);
        assert!(occluded(&eye, &Point3::new(-1.0, 0.0, 1.0), &o));
        // Over its head.
        assert!(!occluded(&eye, &Point3::new(-1.0, 0.0, 2.3), &o));
        // Beside it.
        assert!(!occluded(&eye, &Point3::new(-1.0, 0.5, 1.0), &o));
        // Short of it.
        assert!(!occluded(&eye, &Point3::new(0.5, 0.0, 1.0), &o));
        // From above, straight down onto its head.
        assert!(occluded(
            &Point3::new(0.0, 0.1, 2.4),
            &Point3::new(0.0, 0.1, 1.0),
            &o
        ));
    }

    #[test]
    fn a_spot_brightens_and_grows_as_it_nears() {
        let cam = Camera {
            mac: Mac::default(),
            intrinsics: Intrinsics::pinhole(640, 400, 489.5),
            pose: Isometry3::identity(),
        };
        let o = optics();
        let at = |p: Point3<f64>| o.marker(&cam, f64::INFINITY, Source::Ambient(0), &p, 0.007, &[]);
        let near = at(Point3::new(0.0, 0.0, 1.5)).unwrap();
        let far = at(Point3::new(0.0, 0.0, 3.0)).unwrap();
        assert!(near.sigma > far.sigma && far.sigma > o.blur);
        // Flux falls with the fourth power: the radiance and the disc each with the square.
        assert!((near.flux / far.flux - 16.0).abs() < 0.01);
        assert!(at(Point3::new(0.0, 0.0, -1.0)).is_none());
        assert!(at(Point3::new(3.0, 0.0, 1.0)).is_none());
    }

    #[test]
    fn points_beyond_the_lens_models_range_are_not_folded_back_in() {
        let mut intrinsics = Intrinsics::pinhole(640, 400, 489.5);
        intrinsics.distortion.k1 = 0.093;
        intrinsics.distortion.k2 = -0.18;
        let cam = Camera {
            mac: Mac::default(),
            intrinsics,
            pose: Isometry3::identity(),
        };
        let o = optics();
        // 56° off the axis: the polynomial folds it to about 220 px from the centre.
        let p = Point3::new(1.5, 0.0, 1.0);
        let max_r2 = intrinsics.distortion.max_r2();
        assert!(
            o.marker(&cam, f64::INFINITY, Source::Ambient(0), &p, 0.007, &[])
                .is_some()
        );
        assert!(
            o.marker(&cam, max_r2, Source::Ambient(0), &p, 0.007, &[])
                .is_none()
        );
    }

    #[test]
    fn close_spots_merge_into_one_flux_weighted_blob() {
        let spot = |x: f64, flux: f64| Spot {
            source: Source::Ambient(0),
            x,
            y: 100.0,
            sigma: 1.0,
            flux,
        };
        let o = optics();
        let mut a = Analytic::default();
        let (mut blobs, mut group) = (Vec::new(), Vec::new());
        let d = DetectSettings::DEFAULT;
        let spots = [spot(100.0, 300.0), spot(102.0, 200.0), spot(120.0, 300.0)];
        let r = a.detect(
            &spots,
            &o,
            (640, 400),
            &d,
            true,
            0.0,
            1,
            &mut blobs,
            &mut group,
        );
        assert_eq!(r.found, 2);
        assert_eq!(group, vec![0, 0, 1]);
        assert!(
            (blobs[0].x_px() - 100.8).abs() < 0.01,
            "{}",
            blobs[0].x_px()
        );
        assert!(blobs[0].width_px() > 1.0);
        assert!((blobs[1].x_px() - 120.0).abs() < 0.01);
        // Without merging every spot is its own blob.
        a.detect(
            &spots,
            &o,
            (640, 400),
            &d,
            false,
            0.0,
            1,
            &mut blobs,
            &mut group,
        );
        assert_eq!(blobs.len(), 3);
        // A spot below the threshold gives no blob.
        a.detect(
            &[spot(50.0, 10.0)],
            &o,
            (640, 400),
            &d,
            true,
            0.0,
            1,
            &mut blobs,
            &mut group,
        );
        assert!(blobs.is_empty());
        assert_eq!(group, vec![NONE]);
    }
}
