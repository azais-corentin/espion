//! The calibration wand: four retroreflective spheres, three on a bar and one off its axis
//! (a T), rigid and of known size, so it gives the rig its scale; laid on the floor it gives
//! the world's origin and heading.
//!
//! Wand frame (metres): the bar along x, the 0 marker at the origin, the off-axis marker along
//! +y; z = x × y. Laid on the floor (marker centres one radius above it), the wand frame is
//! the world frame raised by the radius: +x towards the short end of the bar, +y towards the
//! off-axis marker, +z up.

use nalgebra::Point3;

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
    /// Label of the bar's far marker on the long side of the origin (−250 mm).
    pub const LONG: usize = 0;
    /// Label of the bar's marker at the origin, where the off-axis marker stands square.
    pub const ORIGIN: usize = 1;
    /// Label of the bar's marker on the short side (+150 mm).
    pub const SHORT: usize = 2;
    /// Label of the off-axis marker (+300 mm along y).
    pub const SIDE: usize = 3;

    /// The espion wand (decided 2026-12-01): the bar's markers at −250, 0 and +150 mm, the
    /// off-axis marker 300 mm square to the bar at the 0 marker, spheres of 14 mm. The unequal
    /// bar tells its two ends apart.
    pub const ESPION: Self = Self {
        markers: [
            Point3::new(-0.250, 0.0, 0.0),
            Point3::new(0.0, 0.0, 0.0),
            Point3::new(0.150, 0.0, 0.0),
            Point3::new(0.0, 0.300, 0.0),
        ],
        diameter: 0.014,
    };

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
}
