//! The driver against a mock register file. Expected register values are written out from the
//! datasheet (V1.0) rather than from the crate's own tables.

mod common;

use common::{BusError, MockDelay, MockSensor, block_on};
use msa3s02::{
    ActiveConfig, ActiveDuration, ActiveSource, Axes, Config, Error, Int1Level, Int1Output,
    Interrupts, LatchMode, Msa3s02, Odr, PART_ID, PowerMode, Range, SOFT_RESET_WAIT_MS,
};

fn imu() -> Msa3s02<MockSensor> {
    Msa3s02::new(MockSensor::new())
}

/// Puts one axis' 12-bit sample in its LSB/MSB register pair, left-aligned (p.20).
fn set_sample(bus: &mut MockSensor, axis: usize, raw: i16) {
    let [lsb, msb] = (raw << 4).to_le_bytes();
    bus.regs[0x02 + 2 * axis] = lsb;
    bus.regs[0x03 + 2 * axis] = msb;
}

fn writes(imu: Msa3s02<MockSensor>) -> Vec<(u8, u8)> {
    imu.release().writes
}

#[test]
fn part_id_reads_register_1() {
    let mut imu = imu();
    assert_eq!(block_on(imu.part_id()), Ok(0x13));
    assert_eq!(block_on(imu.verify_part_id()), Ok(()));
    assert_eq!(imu.release().reads, [(0x01, 1), (0x01, 1)]);
}

#[test]
fn wrong_part_id_is_refused() {
    let mut bus = MockSensor::new();
    bus.regs[0x01] = 0x12;
    let mut imu = Msa3s02::new(bus);
    assert_eq!(
        block_on(imu.verify_part_id()),
        Err(Error::PartId { found: 0x12 })
    );
}

#[test]
fn bus_errors_pass_through() {
    let mut bus = MockSensor::new();
    bus.fail = true;
    let mut imu = Msa3s02::new(bus);
    assert_eq!(block_on(imu.part_id()), Err(Error::Bus(BusError)));
    assert_eq!(block_on(imu.read_raw()), Err(Error::Bus(BusError)));
}

/// 0x24 to register 0x00 (bits 5 and 2, p.19), then the documented wait; the driver's range
/// follows the sensor back to ±2 g.
#[test]
fn soft_reset_writes_0x24_waits_and_restores_the_range() {
    let mut imu = imu();
    let mut delay = MockDelay::default();
    block_on(async {
        imu.configure(Config {
            range: Range::G8,
            odr: Odr::Hz125,
            power: PowerMode::Normal,
        })
        .await?;
        imu.soft_reset(&mut delay).await
    })
    .unwrap();
    assert_eq!(imu.range(), Range::G2);
    assert_eq!(delay.ms, [SOFT_RESET_WAIT_MS]);
    let bus = imu.release();
    assert_eq!(bus.writes.last(), Some(&(0x00, 0x24)));
    // The mock restored the reset values, as the sensor does.
    assert_eq!(bus.regs[0x0F], 0x00);
    assert_eq!(bus.regs[0x11], 0xDE);
}

/// The reset range scales by 1024 LSB/g before any configure.
#[test]
fn new_driver_assumes_the_reset_range() {
    let mut bus = MockSensor::new();
    set_sample(&mut bus, 2, 1024);
    let mut imu = Msa3s02::new(bus);
    assert_eq!(block_on(imu.read_mg()), Ok([0, 0, 1000]));
}

/// Into normal mode: 0x11 first (normal = 00 in bits 7:6, LOW_POWER_BW 1111 kept), then the
/// range (0x0F) and the rate with every axis enabled (0x10, p.22).
#[test]
fn configure_normal_writes_power_first() {
    let cases = [
        (Range::G2, Odr::Hz125, 0x00, 0x07),
        (Range::G4, Odr::Hz3_9, 0x01, 0x02),
        (Range::G8, Odr::Hz500, 0x02, 0x09),
        (Range::G16, Odr::Hz1000, 0x03, 0x0A),
    ];
    for (range, odr, fs, odr_bits) in cases {
        let mut imu = imu();
        block_on(imu.configure(Config {
            range,
            odr,
            power: PowerMode::Normal,
        }))
        .unwrap();
        assert_eq!(imu.range(), range);
        assert_eq!(writes(imu), [(0x11, 0x1E), (0x0F, fs), (0x10, odr_bits)]);
    }
}

/// Into suspend mode: 0x11 = 11 in bits 7:6 (0xDE with the reset bandwidth), written last.
#[test]
fn configure_suspend_writes_power_last() {
    let mut imu = imu();
    block_on(imu.configure(Config {
        range: Range::G4,
        odr: Odr::Hz62_5,
        power: PowerMode::Suspend,
    }))
    .unwrap();
    assert_eq!(writes(imu), [(0x0F, 0x01), (0x10, 0x06), (0x11, 0xDE)]);
}

/// ODR[3:0] codes of p.22, normal-mode rates only.
#[test]
fn odr_codes_follow_the_datasheet() {
    let table = [
        (Odr::Hz3_9, 0b0010, 3_900),
        (Odr::Hz7_81, 0b0011, 7_810),
        (Odr::Hz15_63, 0b0100, 15_630),
        (Odr::Hz31_25, 0b0101, 31_250),
        (Odr::Hz62_5, 0b0110, 62_500),
        (Odr::Hz125, 0b0111, 125_000),
        (Odr::Hz250, 0b1000, 250_000),
        (Odr::Hz500, 0b1001, 500_000),
        (Odr::Hz1000, 0b1010, 1_000_000),
    ];
    for (odr, bits, mhz) in table {
        assert_eq!((odr.bits(), odr.millihertz()), (bits, mhz), "{odr:?}");
    }
}

/// 12-bit two's complement, bits 3:0 in the LSB register's upper nibble (p.20): sign
/// extension, alignment, and the LSB register's lower nibble ignored.
#[test]
fn samples_are_sign_extended_and_right_aligned() {
    let cases = [
        // X = +1: LSB 0x10, MSB 0x00. Y = -1: LSB 0xF0, MSB 0xFF. Z = 0x123 = 291.
        ([0x10, 0x00, 0xF0, 0xFF, 0x30, 0x12], [1, -1, 0x123]),
        // Extremes, with the lower nibble of every LSB register set (not part of the sample).
        ([0xFF, 0x7F, 0x0F, 0x80, 0x8F, 0xFF], [2047, -2048, -8]),
    ];
    for (registers, raw) in cases {
        let mut bus = MockSensor::new();
        bus.regs[0x02..=0x07].copy_from_slice(&registers);
        let mut imu = Msa3s02::new(bus);
        assert_eq!(block_on(imu.read_raw()), Ok(raw));
        // One six-byte read from 0x02.
        assert_eq!(imu.release().reads, [(0x02, 6)]);
    }
}

/// Sensitivity 1024/512/256/128 LSB/g (p.6 Table 3), truncated toward zero.
#[test]
fn mg_scales_with_each_range() {
    let cases = [
        (Range::G2, 1024, [1024, -1024, 2047], [1000, -1000, 1999]),
        (Range::G4, 512, [512, -512, 2047], [1000, -1000, 3998]),
        (Range::G8, 256, [256, -256, -2048], [1000, -1000, -8000]),
        (Range::G16, 128, [128, -1, 2047], [1000, -7, 15992]),
    ];
    for (range, lsb_per_g, raw, mg) in cases {
        let mut bus = MockSensor::new();
        for (axis, r) in raw.into_iter().enumerate() {
            set_sample(&mut bus, axis, r);
        }
        let mut imu = Msa3s02::new(bus);
        block_on(imu.configure(Config {
            range,
            odr: Odr::Hz125,
            power: PowerMode::Normal,
        }))
        .unwrap();
        assert_eq!(block_on(imu.read_mg()), Ok(mg), "{range:?}");
        assert_eq!(raw.map(|r| range.mg(r)), mg);
        assert_eq!(range.lsb_per_g(), lsb_per_g);
    }
}

/// INT1 mapping (0x19, 0x1A, pp.23–24): orient bit 6, single tap 5, double tap 4, active 2,
/// freefall 0; new data 0x1A bit 0.
#[test]
fn map_int1_sets_the_mapping_bits() {
    let cases = [
        (Interrupts::NONE, 0x00, 0x00),
        (Interrupts::NEW_DATA, 0x00, 0x01),
        (Interrupts::ACTIVE, 0x04, 0x00),
        (Interrupts::ACTIVE | Interrupts::NEW_DATA, 0x04, 0x01),
        (Interrupts::SINGLE_TAP, 0x20, 0x00),
        (Interrupts::DOUBLE_TAP, 0x10, 0x00),
        (Interrupts::ORIENT, 0x40, 0x00),
        (Interrupts::FREEFALL, 0x01, 0x00),
        (Interrupts::ALL, 0x75, 0x01),
    ];
    for (sources, map0, map1) in cases {
        let mut imu = imu();
        block_on(imu.map_int1(sources)).unwrap();
        assert_eq!(writes(imu), [(0x19, map0), (0x1A, map1)], "{sources:?}");
    }
}

/// Enables (0x16, 0x17, p.23): orient bit 6, single tap 5, double tap 4, active Z/Y/X
/// 2/1/0; new data 0x17 bit 4, freefall bit 3.
#[test]
fn enable_interrupts_sets_the_enable_bits() {
    let cases = [
        (Interrupts::NONE, Axes::ALL, 0x00, 0x00),
        (Interrupts::NEW_DATA, Axes::ALL, 0x00, 0x10),
        (Interrupts::ACTIVE, Axes::ALL, 0x07, 0x00),
        (Interrupts::ACTIVE, Axes::X, 0x01, 0x00),
        (Interrupts::ACTIVE, Axes::Y, 0x02, 0x00),
        (Interrupts::ACTIVE, Axes::X | Axes::Z, 0x05, 0x00),
        (Interrupts::ACTIVE, Axes::NONE, 0x00, 0x00),
        (
            Interrupts::NEW_DATA | Interrupts::FREEFALL,
            Axes::ALL,
            0x00,
            0x18,
        ),
        (
            Interrupts::SINGLE_TAP | Interrupts::DOUBLE_TAP | Interrupts::ORIENT,
            Axes::ALL,
            0x70,
            0x00,
        ),
        (Interrupts::ALL, Axes::Z, 0x74, 0x18),
    ];
    for (sources, axes, set0, set1) in cases {
        let mut imu = imu();
        block_on(imu.enable_interrupts(sources, axes)).unwrap();
        assert_eq!(
            writes(imu),
            [(0x16, set0), (0x17, set1)],
            "{sources:?} {axes:?}"
        );
    }
}

/// Status from 0x09 (orient 6, single tap 5, double tap 4, active 2, freefall 0) and 0x0A
/// (new data 0), read together.
#[test]
fn int_status_decodes_both_registers() {
    let cases = [
        (0x00, 0x00, Interrupts::NONE),
        (0x04, 0x00, Interrupts::ACTIVE),
        (0x00, 0x01, Interrupts::NEW_DATA),
        (0x04, 0x01, Interrupts::ACTIVE | Interrupts::NEW_DATA),
        (0x20, 0x00, Interrupts::SINGLE_TAP),
        (0x10, 0x00, Interrupts::DOUBLE_TAP),
        (0x40, 0x00, Interrupts::ORIENT),
        (0x01, 0x00, Interrupts::FREEFALL),
        (0x75, 0x01, Interrupts::ALL),
        // Bits the datasheet leaves unnamed are ignored.
        (0x8A, 0xFE, Interrupts::NONE),
    ];
    for (motion, data, status) in cases {
        let mut bus = MockSensor::new();
        bus.regs[0x09] = motion;
        bus.regs[0x0A] = data;
        let mut imu = Msa3s02::new(bus);
        assert_eq!(
            block_on(imu.int_status()),
            Ok(status),
            "{motion:#04x} {data:#04x}"
        );
        assert_eq!(imu.release().reads, [(0x09, 2)]);
    }
    assert!(Interrupts::ALL.contains(Interrupts::ACTIVE | Interrupts::NEW_DATA));
    assert!(!Interrupts::ACTIVE.contains(Interrupts::ACTIVE | Interrupts::NEW_DATA));
}

/// 0x0B: ACTIVE_SIGN bit 3, ACTIVE_FIRST_X/Y/Z bits 2/1/0 (p.21); tap bits ignored.
#[test]
fn active_source_decodes_axis_and_sign() {
    let cases = [
        (0x04, Axes::X, false),
        (0x02, Axes::Y, false),
        (0x01, Axes::Z, false),
        (0x0C, Axes::X, true),
        (0xF9, Axes::Z, true),
    ];
    for (value, axes, negative) in cases {
        let mut bus = MockSensor::new();
        bus.regs[0x0B] = value;
        let mut imu = Msa3s02::new(bus);
        assert_eq!(
            block_on(imu.active_source()),
            Ok(ActiveSource { axes, negative }),
            "{value:#04x}"
        );
    }
}

/// Duration to 0x27, threshold to 0x28 (p.25).
#[test]
fn set_active_writes_duration_and_threshold() {
    let mut imu = imu();
    block_on(imu.set_active(ActiveConfig {
        threshold: 26,
        duration: ActiveDuration::Ms3,
    }))
    .unwrap();
    assert_eq!(writes(imu), [(0x27, 0x02), (0x28, 26)]);
    let durations = [
        ActiveDuration::Ms1,
        ActiveDuration::Ms2,
        ActiveDuration::Ms3,
        ActiveDuration::Ms4,
    ];
    assert_eq!(durations.map(ActiveDuration::bits), [0, 1, 2, 3]);
}

/// One threshold step is 4 sample LSB: 3.90625 mg at ±2 g, doubling per range (p.13, p.25).
#[test]
fn active_threshold_converts_mg() {
    assert_eq!(Range::G2.active_threshold(100), 26); // 25.6 steps
    assert_eq!(Range::G2.active_threshold(0), 0);
    assert_eq!(Range::G4.active_threshold(100), 13); // 12.8
    assert_eq!(Range::G8.active_threshold(1000), 64);
    assert_eq!(Range::G16.active_threshold(1000), 32);
    assert_eq!(Range::G2.active_threshold(996), 255); // 254.98
    assert_eq!(Range::G2.active_threshold(5000), 255); // saturates
    assert_eq!(Range::G2.active_threshold(u32::MAX), 255);
    assert_eq!(Range::G2.active_threshold_mg(255), 996); // "1 g" maximum, p.13
    assert_eq!(Range::G16.active_threshold_mg(255), 7968); // "8 g"
    assert_eq!(Range::G2.active_threshold_mg(0x0A), 39); // reset value
}

/// LATCH_INT[3:0] codes of p.24.
#[test]
fn latch_modes_follow_the_datasheet() {
    let table = [
        (LatchMode::NonLatched, 0x00),
        (LatchMode::Temporary250ms, 0x01),
        (LatchMode::Temporary500ms, 0x02),
        (LatchMode::Temporary1s, 0x03),
        (LatchMode::Temporary2s, 0x04),
        (LatchMode::Temporary4s, 0x05),
        (LatchMode::Temporary8s, 0x06),
        (LatchMode::Latched, 0x07),
        (LatchMode::Temporary250us, 0x09),
        (LatchMode::Temporary500us, 0x0A),
        (LatchMode::Temporary1ms, 0x0B),
        (LatchMode::Temporary12_5ms, 0x0C),
        (LatchMode::Temporary25ms, 0x0D),
        (LatchMode::Temporary50ms, 0x0E),
    ];
    for (mode, code) in table {
        let mut imu = imu();
        block_on(imu.set_latch(mode)).unwrap();
        assert_eq!(writes(imu), [(0x21, code)], "{mode:?}");
    }
}

/// RESET_INT (0x21 bit 7) written with the latch mode the register holds, so clearing does not
/// switch to non-latched.
#[test]
fn reset_latched_keeps_the_latch_mode() {
    let mut imu = imu();
    block_on(async {
        imu.set_latch(LatchMode::Latched).await?;
        imu.reset_latched().await
    })
    .unwrap();
    let bus = imu.release();
    assert_eq!(bus.writes, [(0x21, 0x07), (0x21, 0x87)]);
    assert_eq!(bus.reads, [(0x21, 1)]);
}

/// INT1_OD bit 1, INT1_LVL bit 0 (p.24).
#[test]
fn int1_pin_bits() {
    let cases = [
        (Int1Level::ActiveLow, Int1Output::PushPull, 0x00),
        (Int1Level::ActiveHigh, Int1Output::PushPull, 0x01),
        (Int1Level::ActiveLow, Int1Output::OpenDrain, 0x02),
        (Int1Level::ActiveHigh, Int1Output::OpenDrain, 0x03),
    ];
    for (level, output, value) in cases {
        let mut imu = imu();
        block_on(imu.set_int1_pin(level, output)).unwrap();
        assert_eq!(writes(imu), [(0x20, value)]);
    }
}

/// The bring-up sequence of cam-p4 (FW-19, FW-20; `imu.*` checks), end to end on the mock.
#[test]
fn bring_up_sequence() {
    let mut imu = imu();
    let mut delay = MockDelay::default();
    block_on(async {
        imu.soft_reset(&mut delay).await?;
        imu.verify_part_id().await?;
        imu.configure(Config {
            range: Range::G2,
            odr: Odr::Hz125,
            power: PowerMode::Normal,
        })
        .await?;
        imu.enable_interrupts(Interrupts::NEW_DATA, Axes::NONE)
            .await?;
        imu.map_int1(Interrupts::NEW_DATA).await?;
        imu.set_active(ActiveConfig {
            threshold: Range::G2.active_threshold(100),
            duration: ActiveDuration::Ms1,
        })
        .await?;
        imu.enable_interrupts(Interrupts::ACTIVE, Axes::ALL).await?;
        imu.map_int1(Interrupts::ACTIVE).await
    })
    .unwrap();
    assert_eq!(PART_ID, 0x13);
    assert_eq!(
        writes(imu),
        [
            (0x00, 0x24),
            (0x11, 0x1E),
            (0x0F, 0x00),
            (0x10, 0x07),
            (0x16, 0x00),
            (0x17, 0x10),
            (0x19, 0x00),
            (0x1A, 0x01),
            (0x27, 0x00),
            (0x28, 26),
            (0x16, 0x07),
            (0x17, 0x00),
            (0x19, 0x04),
            (0x1A, 0x00),
        ]
    );
}
