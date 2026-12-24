//! The camera settings a board takes: the checks of a `SetCamera`, in the protocol's order
//! (`docs/protocol.md`, "Camera stream"): the sensor mode (the `ov9281` builder: size, alignment,
//! window, rate), the receiver's geometry and the strips it needs, the stream's encoding against the
//! format, then exposure and gain. The boards simulated on the host (`espion-sim`) apply the same.

use espion_proto::cam::{
    CamError, CameraSettings, Encoding, Format, ModeInfo, Origin, Readout, TestPattern,
};
use ov9281::{Mode, Rate, Strobe, Tolerance, limits};

use crate::budget::{FRAME_HZ, LED_SPARE_LINES, PULSE_MAX_NS, READOUT_MIN_NS};

/// The settings at boot.
pub const DEFAULT: CameraSettings = CameraSettings {
    format: Format::Raw8,
    width: 1280,
    height: 800,
    readout: Readout::Crop,
    origin: None,
    rate_mhz: 120_000,
    tolerance_mhz: 500,
    exposure_lines: 50,
    gain_sixteenths: 32,
    test_pattern: TestPattern::Off,
    auto_exposure: true,
};

/// The rate of the rig's frame schedule (docs/timing.md, section 3).
const TRIGGER_MHZ: u32 = FRAME_HZ as u32 * 1000;
/// Bytes of the strip ring in internal RAM: three 48-row strips of 1280-wide RAW8, the largest
/// mode the product runs. 1280-wide RAW10 needs 307 200 B, which internal RAM does not have beside
/// the management service and the log.
pub const RING_BYTES: usize = 3 * 48 * 1280;
/// Most strips in the ring (`esp32p4-csi`'s `MAX_STRIPS`).
pub const STRIPS_MAX: usize = 16;
/// Bytes of a bridge burst (`esp32p4-csi`'s `BURST_BYTES`); strips are whole ones.
pub const BURST_BYTES: usize = 4096;
/// The shortest strip [`strip_plan`] chooses, in sensor time: core 1's fixed work per strip
/// (about 20 µs) stays a small part of it.
const MIN_STRIP_NS: u64 = 200_000;
/// Fewest strips in the ring: a strip may be held for (count - 1) strip periods.
const MIN_STRIPS: usize = 3;

/// How a mode's frames are cut ([`strip_plan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StripPlan {
    /// Rows per strip (the last strip of a frame is shorter).
    pub lines: u16,
    /// Strips in the ring.
    pub count: u8,
    /// Bytes per strip.
    pub bytes: usize,
}

/// The step of a strip's rows, of `line` bytes each: whole bridge bursts.
pub const fn line_step(line: usize) -> u16 {
    // BURST_BYTES is a power of two: its greatest common divisor with the line is the line's
    // lowest set bit.
    let low = 1 << line.trailing_zeros();
    (if low < BURST_BYTES {
        BURST_BYTES / low
    } else {
        1
    }) as u16
}

/// The strips for `mode`, or `None` if they do not fit. The strip's rows are a multiple of the
/// receiver's step (whole bridge bursts), below the frame's height, not a divisor of it (the
/// short last strip marks the frame's end), and last at least [`MIN_STRIP_NS`] of sensor time;
/// the shortest such strip is taken, and the ring holds as many as fit (at most [`STRIPS_MAX`],
/// at least [`MIN_STRIPS`]).
pub const fn strip_plan(mode: &Mode) -> Option<StripPlan> {
    let line = mode.format().line_bytes(mode.width()) as usize;
    let height = mode.height();
    let step = line_step(line);
    let line_ns = mode.line_ns() as u64;
    let mut lines = step;
    while lines < height {
        let bytes = line * lines as usize;
        if bytes == 0 || RING_BYTES / bytes < MIN_STRIPS {
            return None;
        }
        if !height.is_multiple_of(lines)
            && bytes / BURST_BYTES <= 0x1FFF
            && lines as u64 * line_ns >= MIN_STRIP_NS
        {
            let fit = RING_BYTES / bytes;
            let count = if fit < STRIPS_MAX { fit } else { STRIPS_MAX };
            return Some(StripPlan {
                lines,
                count: count as u8,
                bytes,
            });
        }
        lines += step;
    }
    None
}

/// The driver's format.
pub const fn format(f: Format) -> ov9281::Format {
    match f {
        Format::Raw8 => ov9281::Format::Raw8,
        Format::Raw10 => ov9281::Format::Raw10,
    }
}

/// The driver's readout.
pub const fn readout(r: Readout) -> ov9281::Readout {
    match r {
        Readout::Crop => ov9281::Readout::Crop,
        Readout::Binned => ov9281::Readout::Binned,
    }
}

/// The driver's test pattern.
pub const fn test_pattern(p: TestPattern) -> ov9281::TestPattern {
    match p {
        TestPattern::Off => ov9281::TestPattern::Off,
        TestPattern::Bars => ov9281::TestPattern::Bars,
        TestPattern::RollingBars => ov9281::TestPattern::RollingBars,
        TestPattern::GreySquares => ov9281::TestPattern::GreySquares,
        TestPattern::BlackWhiteSquares => ov9281::TestPattern::BlackWhiteSquares,
        TestPattern::Random => ov9281::TestPattern::Random,
    }
}

/// The wire mirror of a builder error.
const fn from_mode_error(e: ov9281::Error) -> CamError {
    match e {
        ov9281::Error::Size {
            max_width,
            max_height,
        } => CamError::Size {
            max_width,
            max_height,
        },
        ov9281::Error::Alignment {
            width_multiple,
            height_multiple,
        } => CamError::Alignment {
            width_multiple,
            height_multiple,
        },
        ov9281::Error::Window => CamError::Window,
        ov9281::Error::TooFast { max } => CamError::TooFast {
            max_mhz: max.as_millihertz(),
        },
        ov9281::Error::TooSlow { min } => CamError::TooSlow {
            min_mhz: min.as_millihertz(),
        },
        ov9281::Error::Tolerance { nearest } => CamError::Tolerance {
            nearest_mhz: nearest.as_millihertz(),
        },
    }
}

/// The receiver's geometry rules (`esp32p4_csi::Config::validate`, which is private): 12-bit
/// sizes, whole 64-bit DMA items per frame, whole 32-bit words per line, and for RAW10 a word
/// count per line that is a multiple of 4 and an even height.
fn receiver_accepts(f: Format, width: u16, height: u16) -> bool {
    let bits = match f {
        Format::Raw8 => 8,
        Format::Raw10 => 10,
    };
    let line_bits = width as u32 * bits;
    let frame_bytes = line_bits / 8 * height as u32;
    let words = line_bits.div_ceil(32);
    (1..=4095).contains(&width)
        && (1..=4095).contains(&height)
        && frame_bytes.is_multiple_of(8)
        && line_bits.is_multiple_of(32)
        && (f == Format::Raw8 || (words.is_multiple_of(4) && height.is_multiple_of(2)))
}

/// The sensor mode of the settings' mode part, then the receiver's check. `triggers`: the board can
/// start frames on the rig's schedule.
pub fn build_mode(c: &CameraSettings, triggers: bool) -> Result<Mode, CamError> {
    let window = || {
        let b = Mode::builder()
            .format(format(c.format))
            .size(c.width, c.height)
            .readout(readout(c.readout));
        match c.origin {
            Some(o) => b.origin(o.x, o.y),
            None => b,
        }
    };
    // On the rig's frame schedule if it is that rate, the window can be triggered that fast and its
    // readout is long enough; else the sensor runs free, and its frames have no place on the rig's
    // timeline.
    let triggered = (c.rate_mhz == TRIGGER_MHZ && triggers)
        .then(|| {
            let on = |strobe| {
                window()
                    .strobe(strobe)
                    .triggered(Rate::millihertz(TRIGGER_MHZ))
                    .build()
                    .ok()
                    .filter(|m| u32::from(m.vts()) * m.line_ns() >= READOUT_MIN_NS)
            };
            // The LEDs' pulses, whether they are on or not (FW-9).
            let line_ns = on(Strobe::Exposure)?.line_ns();
            on(Strobe::Within {
                spare: LED_SPARE_LINES,
                max: (PULSE_MAX_NS / line_ns) as u16,
            })
        })
        .flatten();
    let mode = match triggered {
        Some(m) => m,
        None => window()
            .frame_rate(
                Rate::millihertz(c.rate_mhz),
                Tolerance::millihertz(c.tolerance_mhz),
            )
            .build()
            .map_err(from_mode_error)?,
    };
    if !receiver_accepts(c.format, c.width, c.height) || strip_plan(&mode).is_none() {
        return Err(CamError::Receiver);
    }
    Ok(mode)
}

/// Exposure and gain against the mode (the driver's `set_exposure` and `set_gain` ranges).
fn check_controls(c: &CameraSettings, mode: &Mode) -> Result<(), CamError> {
    let max_lines = mode.max_exposure_lines();
    if !(limits::EXPOSURE_MIN..=max_lines).contains(&c.exposure_lines) {
        return Err(CamError::Exposure { max_lines });
    }
    if !(limits::GAIN_MIN..=limits::GAIN_MAX).contains(&c.gain_sixteenths) {
        return Err(CamError::Gain {
            min: limits::GAIN_MIN,
            max: limits::GAIN_MAX,
        });
    }
    Ok(())
}

/// Every check of a `SetCamera`, in order; the mode if all pass. The encoding against the mode
/// is [`Encoding::check`] (RAW10 only from RAW10, JPEG only from RAW8 with sides that are
/// multiples of 8), the protocol's own rule.
pub fn validate(c: &CameraSettings, encoding: Encoding, triggers: bool) -> Result<Mode, CamError> {
    let mode = build_mode(c, triggers)?;
    encoding.check(c.format, c.width, c.height)?;
    check_controls(c, &mode)?;
    Ok(mode)
}

/// The settings as applied: the origin the mode resolved.
pub fn applied(c: &CameraSettings, mode: &Mode) -> CameraSettings {
    let (x, y) = mode.origin();
    CameraSettings {
        origin: Some(Origin { x, y }),
        ..*c
    }
}

/// What the driver chose, as the wire carries it.
pub fn mode_info(m: &Mode) -> ModeInfo {
    ModeInfo {
        sensor_clock_mhz: m.sensor_clock().mhz(),
        exceeds_datasheet_clock: m.exceeds_datasheet_clock(),
        hts: m.hts(),
        vts: m.vts(),
        psv: m.psv(),
        frame_rate_mhz: m.frame_rate().as_millihertz(),
        rate_error_mhz: m.rate_error(),
        max_exposure_lines: m.max_exposure_lines(),
        line_ns: m.line_ns(),
        frame_bytes: m.frame_bytes(),
    }
}

/// The frame layout: what [`espion_proto::cam::State::generation`] follows on the camera side.
pub fn layout(c: &CameraSettings) -> (Format, u16, u16, Readout, Option<Origin>) {
    (c.format, c.width, c.height, c.readout, c.origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> CameraSettings {
        CameraSettings {
            format: Format::Raw8,
            width: 1280,
            height: 800,
            readout: Readout::Crop,
            origin: None,
            rate_mhz: 120_000,
            tolerance_mhz: 100,
            exposure_lines: 100,
            gain_sixteenths: 16,
            test_pattern: TestPattern::Off,
            auto_exposure: false,
        }
    }

    #[test]
    fn the_driver_decides_the_mode() {
        // rq01 of the board's request verification: 80 MHz, HTS 728, VTS 914, PSV on.
        let m = validate(&settings(), Encoding::Raw8, false).unwrap();
        let info = mode_info(&m);
        assert_eq!((info.sensor_clock_mhz, info.hts, info.vts), (80, 728, 914));
        assert!(info.psv);
        assert_eq!(info.frame_rate_mhz, 120_049);
        assert_eq!(applied(&settings(), &m).origin, Some(Origin { x: 0, y: 0 }));
    }

    #[test]
    fn refusals_carry_the_drivers_values() {
        let c = CameraSettings {
            rate_mhz: 160_000,
            ..settings()
        };
        assert_eq!(
            validate(&c, Encoding::Raw8, false),
            Err(CamError::TooFast { max_mhz: 153_984 })
        );
        let c = CameraSettings {
            width: 1276,
            ..settings()
        };
        assert_eq!(
            validate(&c, Encoding::Raw8, false),
            Err(CamError::Alignment {
                width_multiple: 8,
                height_multiple: 1
            })
        );
        assert_eq!(
            validate(&settings(), Encoding::Raw10, false),
            Err(CamError::Encoding {
                format: Format::Raw8,
                encoding: Encoding::Raw10
            })
        );
        let c = CameraSettings {
            exposure_lines: 890,
            ..settings()
        };
        assert_eq!(
            validate(&c, Encoding::Raw8, false),
            Err(CamError::Exposure { max_lines: 889 })
        );
        let c = CameraSettings {
            gain_sixteenths: 15,
            ..settings()
        };
        assert_eq!(
            validate(&c, Encoding::Raw8, false),
            Err(CamError::Gain { min: 16, max: 248 })
        );
    }

    #[test]
    fn every_mode_the_driver_accepts_passes_the_receiver() {
        let mut accepted = 0;
        for f in [Format::Raw8, Format::Raw10] {
            for w in (128..=1280).step_by(8) {
                for h in 2..=800 {
                    let ok = ov9281::Mode::builder()
                        .format(format(f))
                        .size(w, h)
                        .frame_rate(Rate::hz(10.0), Tolerance::hz(10.0))
                        .build()
                        .is_ok();
                    if ok {
                        accepted += 1;
                        assert!(receiver_accepts(f, w, h), "{f:?} {w}x{h}");
                    }
                }
            }
        }
        // RAW8: 145 widths x 799 heights; RAW10: 19 widths x 400 even heights.
        assert_eq!(accepted, 145 * 799 + 19 * 400);
    }

    #[test]
    fn a_board_starts_with_settings_it_takes() {
        for triggers in [false, true] {
            for encoding in [Encoding::Raw8, Encoding::Jpeg] {
                validate(&DEFAULT, encoding, triggers).unwrap();
            }
        }
    }

    #[test]
    fn at_the_rigs_rate_the_sensor_waits_for_the_triggers() {
        let m = validate(&DEFAULT, Encoding::Raw8, true).unwrap();
        assert!(m.trigger().is_some());
        // A frame has to be out before the next trigger: much less exposure than running free.
        let c = CameraSettings {
            exposure_lines: 200,
            ..DEFAULT
        };
        assert_eq!(
            validate(&c, Encoding::Raw8, true),
            Err(CamError::Exposure { max_lines: 129 })
        );
        assert!(
            validate(&c, Encoding::Raw8, false)
                .unwrap()
                .trigger()
                .is_none()
        );
        let c = CameraSettings {
            rate_mhz: 100_000,
            ..DEFAULT
        };
        assert!(
            validate(&c, Encoding::Raw8, true)
                .unwrap()
                .trigger()
                .is_none()
        );
        // Too short a readout to tell STROBE's two pulses.
        let c = CameraSettings {
            height: 100,
            exposure_lines: 10,
            ..DEFAULT
        };
        assert!(
            validate(&c, Encoding::Raw8, true)
                .unwrap()
                .trigger()
                .is_none()
        );
    }

    #[test]
    fn the_strips_fit_the_ring() {
        let plan = |f, w, h, r| {
            let c = CameraSettings {
                format: f,
                width: w,
                height: h,
                readout: r,
                exposure_lines: 10,
                ..DEFAULT
            };
            let m = validate(&c, Encoding::Raw8, true)?;
            Ok(strip_plan(&m).map(|p| (p.lines, p.count, p.bytes)).unwrap())
        };
        let r8 = Format::Raw8;
        assert_eq!(plan(r8, 1280, 800, Readout::Crop), Ok((48, 3, 61_440)));
        assert_eq!(plan(r8, 640, 400, Readout::Binned), Ok((32, 9, 20_480)));
        // Internal RAM has no room for three strips of it.
        assert_eq!(
            plan(Format::Raw10, 1280, 800, Readout::Crop),
            Err(CamError::Receiver)
        );
    }
}
