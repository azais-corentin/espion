//! The calibration wand: four retroreflective spheres, three on a bar and one off its axis
//! (a T), rigid and of known size, so it gives the rig its scale; laid on the floor it gives
//! the world's origin and heading.
//!
//! Wand frame (metres): the bar along x, the 0 marker at the origin, the off-axis marker along
//! +y; z = x × y. Laid on the floor (marker centres one radius above it), the wand frame is
//! the world frame raised by the radius: +x towards the short end of the bar, +y towards the
//! off-axis marker, +z up.

use std::{fmt, fs, io, path::Path};

use nalgebra::Point3;
use serde::Deserialize;

/// A wand file's lengths, mm.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Size {
    long: f64,
    short: f64,
    side: f64,
    diameter: f64,
}

/// Why a wand file was refused.
#[derive(Debug)]
pub enum WandError {
    Io(io::Error),
    Parse(toml::de::Error),
    /// Not the T the search looks for.
    Shape,
}

impl fmt::Display for WandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Parse(e) => e.fmt(f),
            Self::Shape => f.write_str(
                "not the T the search looks for (long 1.4 to 2 times short, side 0.5 to 1 \
                 times long + short, all longer than the diameter; in mm)",
            ),
        }
    }
}

impl std::error::Error for WandError {}

/// A T wand's geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wand {
    /// The marker centres in the wand frame, in label order: [`Wand::LONG`], [`Wand::ORIGIN`],
    /// [`Wand::SHORT`] (the bar, in order along it) and [`Wand::SIDE`].
    pub markers: [Point3<f64>; 4],
    /// Sphere diameter, metres.
    pub diameter: f64,
}

impl Wand {
    /// Label of the bar's far marker on the long side of the origin.
    pub const LONG: usize = 0;
    /// Label of the bar's marker at the origin, where the off-axis marker stands square.
    pub const ORIGIN: usize = 1;
    /// Label of the bar's marker on the short side.
    pub const SHORT: usize = 2;
    /// Label of the off-axis marker (along +y).
    pub const SIDE: usize = 3;

    /// The espion wand (decided 2026-12-01): the bar's markers at −250, 0 and +150 mm, the
    /// off-axis marker 300 mm square to the bar at the 0 marker, spheres of 14 mm. The unequal
    /// bar tells its two ends apart.
    pub const ESPION: Self = Self::t(0.250, 0.150, 0.300, 0.014);

    /// A T of these lengths, metres: the bar's two halves, the off-axis marker's distance from
    /// ORIGIN, and the spheres' diameter.
    pub const fn t(long: f64, short: f64, side: f64, diameter: f64) -> Self {
        Self {
            markers: [
                Point3::new(-long, 0.0, 0.0),
                Point3::new(0.0, 0.0, 0.0),
                Point3::new(short, 0.0, 0.0),
                Point3::new(0.0, side, 0.0),
            ],
            diameter,
        }
    }

    /// The wand's size as the file [`Wand::load`] reads.
    pub fn to_toml(&self) -> String {
        let mm = |m: f64| (m * 1e6).round() / 1e3;
        let [long, _, short, side] = self.markers;
        format!(
            "long = {:?}\nshort = {:?}\nside = {:?}\ndiameter = {:?}\n",
            mm(-long.x),
            mm(short.x),
            mm(side.y),
            mm(self.diameter)
        )
    }

    /// Reads a wand's measured size (TOML, mm):
    ///
    /// ```toml
    /// # Between the spheres' centres: LONG to ORIGIN, ORIGIN to SHORT, ORIGIN to SIDE.
    /// long = 62.5
    /// short = 37.5
    /// side = 75.0
    /// # The spheres, with their film.
    /// diameter = 14.0
    /// ```
    pub fn load(path: &Path) -> Result<Self, WandError> {
        Self::parse(&fs::read_to_string(path).map_err(WandError::Io)?)
    }

    /// [`load`](Self::load) from the file's text.
    pub fn parse(text: &str) -> Result<Self, WandError> {
        let Size {
            long,
            short,
            side,
            diameter,
        } = toml::from_str(text).map_err(WandError::Parse)?;
        let fits = diameter > 0.0
            && short > diameter
            && side > diameter
            // The search tells the bar's ends apart by this ratio.
            && (1.4..=2.0).contains(&(long / short))
            && (0.5..=1.0).contains(&(side / (long + short)));
        if !fits {
            return Err(WandError::Shape);
        }
        Ok(Self::t(
            long / 1000.0,
            short / 1000.0,
            side / 1000.0,
            diameter / 1000.0,
        ))
    }

    /// Distance between markers `a` and `b`, metres.
    pub fn distance(&self, a: usize, b: usize) -> f64 {
        (self.markers[a] - self.markers[b]).norm()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_espion_wand_has_its_decided_lengths() {
        let w = Wand::ESPION;
        assert!((w.distance(Wand::LONG, Wand::SHORT) - 0.400).abs() < 1e-12);
        assert!((w.distance(Wand::ORIGIN, Wand::SIDE) - 0.300).abs() < 1e-12);
        assert!((w.distance(Wand::LONG, Wand::ORIGIN) - 0.250).abs() < 1e-12);
    }

    #[test]
    fn the_printed_wands_file_reads_as_its_drawing() {
        let w = Wand::parse(include_str!("../../../hardware/wand/wand-24cm.toml")).unwrap();
        assert!((w.distance(Wand::LONG, Wand::SHORT) - 0.240).abs() < 1e-3);
        assert!((w.distance(Wand::ORIGIN, Wand::SIDE) - 0.135).abs() < 1e-3);
        assert_eq!(Wand::parse(&w.to_toml()).unwrap(), w);
    }

    #[test]
    fn a_size_in_metres_or_with_its_bar_swapped_is_refused() {
        let file = |long: f64, short: f64, side: f64, d: f64| {
            Wand::parse(&format!(
                "long = {long}\nshort = {short}\nside = {side}\ndiameter = {d}"
            ))
        };
        assert!(file(62.4, 37.6, 75.1, 14.1).is_ok());
        for (l, s, y, d) in [
            (0.0625, 0.0375, 0.075, 14.0),
            (37.5, 62.5, 75.0, 14.0),
            (62.5, 37.5, 750.0, 14.0),
            (62.5, 37.5, 75.0, 0.0),
        ] {
            assert!(
                matches!(file(l, s, y, d), Err(WandError::Shape)),
                "{l} {s} {y} {d}"
            );
        }
    }
}
