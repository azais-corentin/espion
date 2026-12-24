//! The camera settings' checks are the board's own ([`cam_logic::camera`]): the board engine applies
//! [`validate`] to every `SetCamera`, and poc-viewer's window runs the same checks as the user edits,
//! so it shows the driver's verdict before anything is sent. The board's answer stays
//! authoritative. Here only what a user interface shows besides.

pub use cam_logic::camera::*;
use espion_proto::cam::{Format, Readout};
use ov9281::{SensorClock, limits};

/// The window's fastest rates (millihertz) at 80 MHz (the datasheet's clock) and at 96 MHz:
/// the minimum VTS at the shortest line.
pub fn fastest_rates(f: Format, width: u16, height: u16, r: Readout) -> (u32, u32) {
    let vts = limits::min_vts(readout(r), height);
    let line_bytes = format(f).line_bytes(width);
    let rate = |clock: SensorClock| {
        let cycles = ov9281::frame_cycles(limits::hts_min(line_bytes, clock), vts);
        ((clock.hz() as u64 * 2000 + cycles) / (2 * cycles)) as u32
    };
    (rate(SensorClock::Mhz80), rate(SensorClock::Mhz96))
}

/// Slowest rate of every window (millihertz): 80 MHz at the longest line and frame.
pub fn slowest_rate() -> u32 {
    let cycles = ov9281::frame_cycles(limits::HTS_MAX, limits::VTS_MAX);
    ((SensorClock::Mhz80.hz() as u64 * 2000 + cycles) / (2 * cycles)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fastest_rates_match_the_measured_table() {
        // ov9281 README, "Fastest and slowest rates the crate gives".
        assert_eq!(
            fastest_rates(Format::Raw8, 1280, 800, Readout::Crop),
            (128_320, 153_984)
        );
        assert_eq!(
            fastest_rates(Format::Raw10, 1280, 800, Readout::Crop),
            (128_320, 131_781)
        );
        assert_eq!(
            fastest_rates(Format::Raw8, 640, 400, Readout::Binned),
            (251_824, 302_189)
        );
        assert_eq!(slowest_rate(), 419);
    }
}
