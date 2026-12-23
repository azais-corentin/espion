//! External trigger (FSIN snapshot) and STROBE: the triggered solver's timing and limits, and
//! the register blocks both add to a mode's list. The expected figures are worked out by hand
//! from the datasheet's wake-up (61396 XVCLK cycles) and the frame formula, not taken from the
//! crate.

use ov9281::{Error, Format, Mode, Rate, Readout, SensorClock, Strobe, Tolerance, Write};

use Format::{Raw8, Raw10};
use Readout::{Binned, Crop};
use SensorClock::{Mhz80, Mhz96};

fn triggered(format: Format, readout: Readout, size: (u16, u16), mhz: u32) -> Result<Mode, Error> {
    Mode::builder()
        .format(format)
        .size(size.0, size.1)
        .readout(readout)
        .triggered(Rate::millihertz(mhz))
        .build()
}

fn binned_640x400(mhz: u32) -> Result<Mode, Error> {
    triggered(Raw8, Binned, (640, 400), mhz)
}

fn registers(mode: &Mode) -> Vec<Write> {
    mode.registers().collect()
}

fn regs(list: &[(u16, u8)]) -> Vec<Write> {
    list.iter().map(|&(a, v)| Write::Reg(a, v)).collect()
}

/// The trigger block, in write order.
const TRIGGER: [(u16, u8); 5] = [
    (0x4F00, 0x01),
    (0x303F, 0x01),
    (0x302C, 0x00),
    (0x302F, 0x7F),
    (0x3823, 0x00),
];

/// The STROBE block with a span of `lines`.
fn strobe(lines: u16) -> Vec<Write> {
    let [hi, lo] = lines.to_be_bytes();
    regs(&[
        (0x3006, 0x0C),
        (0x3921, 0x00),
        (0x3922, 0x00),
        (0x3923, 0x00),
        (0x3924, 0x00),
        (0x3925, 0x00),
        (0x3926, 0x00),
        (0x3927, hi),
        (0x3928, lo),
    ])
}

/// The bring-up capture: 640x400 binned at 120 Hz. Shortest frame (VTS 435 = h + 35, HTS 728,
/// 80 MHz); a 120 Hz period is 666 666 cycles, the wake-up 204 654, 11 rows 8008 and the frame
/// 317 682, which leaves 136 322 cycles: 187 lines (1.70 ms).
#[test]
fn bring_up_mode_takes_the_shortest_frame() {
    let m = binned_640x400(120_000).unwrap();
    assert_eq!(
        (m.sensor_clock(), m.hts(), m.vts(), m.psv()),
        (Mhz80, 728, 435, false)
    );
    assert_eq!(m.trigger(), Some(Rate::hz(120.0)));
    assert_eq!(m.frame_rate(), Rate::hz(120.0));
    assert_eq!(m.rate_error(), 0);
    assert_eq!(m.frame_ns(), 8_333_333);
    assert_eq!(m.max_exposure_lines(), 187);
    assert_eq!(m.default_exposure_lines(), 110);
    assert!(!m.exceeds_datasheet_clock());
    assert_eq!(m.strobe(), Strobe::Off);
}

/// The fastest trigger rate with a one-line exposure: 80 MHz up to 150.638 Hz (531 072
/// cycles), 96 MHz up to 167.831 Hz (572 002 cycles), then refused.
#[test]
fn trigger_rate_moves_to_96_mhz_then_is_refused() {
    let at = |mhz| {
        let m = binned_640x400(mhz).unwrap();
        (m.sensor_clock(), m.max_exposure_lines())
    };
    assert_eq!(at(150_638), (Mhz80, 1));
    assert_eq!(at(150_639), (Mhz96, 90));
    assert_eq!(at(167_831), (Mhz96, 1));
    assert_eq!(
        binned_640x400(167_832),
        Err(Error::TooFast {
            max: Rate::millihertz(167_831)
        })
    );
}

/// 1280x800: the full frame (VTS 855) after the 2.56 ms wake-up does not fit 120 Hz even at
/// 96 MHz (877 762 cycles: 109.369 Hz at most).
#[test]
fn full_frame_cannot_be_triggered_at_120_hz() {
    let full = |mhz| triggered(Raw8, Crop, (1280, 800), mhz);
    assert_eq!(
        full(120_000),
        Err(Error::TooFast {
            max: Rate::millihertz(109_369)
        })
    );
    let m = full(100_000).unwrap();
    assert_eq!(
        (m.sensor_clock(), m.vts(), m.max_exposure_lines()),
        (Mhz96, 855, 113)
    );
    assert_eq!(full(95_598).unwrap().sensor_clock(), Mhz80);
    assert_eq!(full(95_599).unwrap().sensor_clock(), Mhz96);
}

/// Below 10 Hz the datasheet expects VN2 to discharge; at 10 Hz the exposure is bounded by
/// the frame (VTS - 25), not by the period.
#[test]
fn trigger_rate_below_10_hz_is_refused() {
    let min = Rate::millihertz(10_000);
    for mhz in [0, 1, 9_999] {
        assert_eq!(binned_640x400(mhz), Err(Error::TooSlow { min }), "{mhz}");
    }
    assert_eq!(
        binned_640x400(10_000).unwrap().max_exposure_lines(),
        435 - 25
    );
}

/// The request is checked as a free-running one first.
#[test]
fn triggered_requests_check_the_window_first() {
    assert_eq!(
        triggered(Raw10, Crop, (1250, 400), 120_000),
        Err(Error::Alignment {
            width_multiple: 64,
            height_multiple: 2
        })
    );
    assert!(matches!(
        triggered(Raw8, Binned, (640, 401), 120_000),
        Err(Error::Size { .. })
    ));
}

/// The free-running mode with the triggered mode's timing: 640x400 binned at 80 MHz, HTS 728,
/// VTS 435 (251.824 Hz), PSV off.
fn free_running_like_the_trigger() -> Mode {
    let m = Mode::builder()
        .format(Raw8)
        .size(640, 400)
        .readout(Binned)
        .frame_rate(Rate::millihertz(251_824), Tolerance::millihertz(0))
        .build()
        .unwrap();
    assert_eq!(
        (m.sensor_clock(), m.hts(), m.vts(), m.psv()),
        (Mhz80, 728, 435, false)
    );
    m
}

/// Free-running with STROBE off, explicitly or by default, writes none of the new registers:
/// 0x3006 keeps STROBE an input, 0x3030 keeps FSIN wake-up off.
#[test]
fn default_lists_have_no_trigger_or_strobe_writes() {
    for (format, readout, size, hz) in [
        (Raw8, Binned, (640, 400), 120.0),
        (Raw10, Crop, (1280, 800), 120.0),
        (Raw8, Crop, (1280, 720), 140.0),
    ] {
        let build = |strobe: Option<Strobe>| {
            let b = Mode::builder()
                .format(format)
                .size(size.0, size.1)
                .readout(readout);
            let b = match strobe {
                Some(s) => b.strobe(s),
                None => b,
            };
            b.frame_rate(Rate::hz(hz), Tolerance::hz(0.2))
                .build()
                .unwrap()
        };
        let default = build(None);
        let list = registers(&default);
        assert_eq!(list, registers(&build(Some(Strobe::Off))));
        assert_eq!(list.len(), 120);
        assert_eq!(default.registers().len(), 120);
        assert!(list.contains(&Write::Reg(0x3006, 0x04)));
        assert!(list.contains(&Write::Reg(0x3030, 0x10)));
        let new = [
            0x3017, 0x302C, 0x302F, 0x303F, 0x3823, 0x3921, 0x3924, 0x3925, 0x3927, 0x3928,
        ];
        assert!(
            !list
                .iter()
                .any(|w| matches!(w, Write::Reg(a, _) if new.contains(a))),
            "{size:?}"
        );
    }
}

/// Triggered: the free-running list of the same timing, then the trigger block. 0x3030 is not
/// in it: `Ov9281::start` arms the trigger.
#[test]
fn triggered_list_is_the_free_running_list_then_the_trigger_block() {
    let mut expected = registers(&free_running_like_the_trigger());
    expected.extend(regs(&TRIGGER));
    let m = binned_640x400(120_000).unwrap();
    assert_eq!(registers(&m), expected);
    assert_eq!(m.registers().len(), expected.len());
}

/// STROBE free-running: the block with the default exposure as span (110 lines = 0x6E), then
/// 0x3017 = 0xF2 (strobe clock kept on in long blanking).
#[test]
fn strobe_list_appends_the_strobe_block() {
    let base = free_running_like_the_trigger();
    let m = Mode::builder()
        .format(Raw8)
        .size(640, 400)
        .readout(Binned)
        .strobe(Strobe::Exposure)
        .frame_rate(Rate::millihertz(251_824), Tolerance::millihertz(0))
        .build()
        .unwrap();
    assert_eq!(m.strobe(), Strobe::Exposure);
    assert_eq!(m.default_exposure_lines(), 110);
    let mut expected = registers(&base);
    expected.extend(strobe(110));
    expected.push(Write::Reg(0x3017, 0xF2));
    assert_eq!(registers(&m), expected);
    assert_eq!(m.registers().len(), expected.len());
}

/// A pulse of its own length: the same writes as [`Strobe::Exposure`] but the shift and span.
#[test]
fn strobe_pulse_list_has_its_own_shift_and_span() {
    let build = |strobe: Strobe| {
        Mode::builder()
            .format(Raw8)
            .size(1280, 800)
            .strobe(strobe)
            .frame_rate(Rate::hz(120.0), Tolerance::hz(1.0))
            .build()
            .unwrap()
    };
    let mut expected = registers(&build(Strobe::Exposure));
    let mut set = |reg, value| {
        let w = expected
            .iter_mut()
            .find(|w| matches!(w, Write::Reg(r, _) if *r == reg))
            .unwrap();
        *w = Write::Reg(reg, value);
    };
    set(0x3923, 0x01);
    set(0x3924, 0x02);
    set(0x3927, 0x03);
    set(0x3928, 0x04);
    let pulse = Strobe::Pulse {
        shift: 0x0102,
        lines: 0x0304,
    };
    assert_eq!(registers(&build(pulse)), expected);
}

/// STROBE and trigger: the strobe block (without 0x3017), then the trigger block.
#[test]
fn triggered_strobe_list_has_both_blocks() {
    let m = Mode::builder()
        .format(Raw8)
        .size(640, 400)
        .readout(Binned)
        .strobe(Strobe::Exposure)
        .triggered(Rate::hz(120.0))
        .build()
        .unwrap();
    let mut expected = registers(&free_running_like_the_trigger());
    expected.extend(strobe(110));
    expected.extend(regs(&TRIGGER));
    assert_eq!(registers(&m), expected);
    let mut it = m.registers();
    let n = expected.len();
    for left in (0..n).rev() {
        it.next().unwrap();
        assert_eq!(it.len(), left);
    }
    assert_eq!(it.next(), None);
}
