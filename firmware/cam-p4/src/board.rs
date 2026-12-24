//! The espion-cam board's GPIO map and the safe pin state the firmware holds from its first
//! line on.
//!
//! The map follows `docs/hardware/firmware-rules.md` ("GPIO map"); a GPIO move on the board
//! changes that file and this one together.
//!
//! | GPIO | Net | Here |
//! |---|---|---|
//! | 2 | `PWR_SRC` | input, pull-up off ([`crate::power`], FW-5) |
//! | 3, 4 | `IMU_SDA`, `IMU_SCL` | I²C A, accelerometer (FW-19) |
//! | 7 | `XVS` | low until the camera answers on SCCB (FW-15) |
//! | 8, 9 | `SCCB_SDA`, `SCCB_SCL` | held low while the camera is off (FW-17) |
//! | 10 | `CAM_EN` | high, the module off, except while the camera test runs (FW-17) |
//! | 11 | `LED_EN` | low ([`crate::power::LedPower`], FW-6, FW-7) except in a pulse of the LEDs (`crate::leds`) |
//! | 12 | `STROBE` | input only, never an output (FW-16) |
//! | 13 | `STATUS_LED` | RMT, D1 ([`crate::status_led`], FW-21) |
//! | 22 | `PHY_RST_N` | push-pull, low from boot: the start of FW-11's pulse ([`crate::phy`]) |
//! | 23 | `LED_K_SENSE` | ADC1 channel 7 ([`crate::adc`], FW-10) |
//! | 24, 25 | USB D−/D+ | USB Serial/JTAG, never reconfigured (FW-1) |
//! | 28–30, 34, 35, 49, 50 | RMII | EMAC function 3; no pulls on 28, 34, 35 (FW-3, FW-11) |
//! | 31, 52 | `MDC`, `MDIO` | EMAC through the GPIO matrix, PHY at address 1 (FW-12) |
//! | 32 | `PPS` | EMAC PTP PPS output (FW-14) |
//! | 33 | `PPS_IN` | input only, ETM capture (FW-14) |
//! | 51 | `IMU_INT1` | input, pull off (FW-19) |
//! | 53 | `BST_EN` | low ([`crate::power::LedPower`], FW-8), the boost's PWM while the LEDs run ([`crate::boost`]) |
//!
//! The blocks with several channels, and who has each ([`etm`] has the Event Task Matrix's):
//!
//! | Block | Channel | Here |
//! |---|---|---|
//! | TIMG0 | timer 0 | `esp-rtos` |
//! | TIMG1 | timer 0 | the PPS capture and `XVS`'s alarm ([`crate::pps`], `crate::sync`) |
//! | TIMG1 | timer 1 | STROBE's width at boot ([`crate::camera`]), then `XVS` to STROBE (`crate::sync`) |
//! | SYSTIMER | comparator 2 | when `LED_K` is read ([`crate::leds`]) |
//! | RMT | 0, 1, 2 | D1, the boot check's `XVS`, `BST_EN` |
//! | DW-GDMA | 0 | the camera's strips: the boot check's, then the stream's |
//! | DW-GDMA | 1 | core 1's copies to PSRAM |

use esp_hal::gpio::{DriveMode, Flex, Level, Output, OutputConfig, Pin, Pull};
use esp_hal::peripherals::{GPIO7, GPIO8, GPIO9, GPIO10, GPIO11, GPIO22, GPIO53};

use crate::power::LedPower;

/// The Event Task Matrix: who has which channel. Two of the same do not compile.
pub mod etm {
    /// The PPS edge captures ([`crate::pps`]).
    pub const PPS: u8 = 0;
    /// STROBE's edges ([`crate::camera`] at boot, then `crate::sync`).
    pub const STROBE_RISE: u8 = 1;
    pub const STROBE_FALL: u8 = 2;
    /// The alarm raises `XVS`, and restarts the timer of its latency (`crate::sync`).
    pub const XVS: u8 = 3;
    pub const LATENCY: u8 = 4;
    /// The alarm raises `LED_EN` ([`crate::power::gate`]), STROBE's end drops it ([`crate::leds`]).
    pub const LED_ON: u8 = 5;
    pub const LED_OFF: u8 = 6;

    /// GPIO event channels.
    pub const EVENT_PPS: u8 = 0;
    pub const EVENT_STROBE_RISE: u8 = 1;
    pub const EVENT_STROBE_FALL: u8 = 2;

    /// GPIO task channels.
    pub const TASK_XVS: u8 = 0;
    pub const TASK_LED: u8 = 1;

    const fn distinct(channels: &[u8]) -> bool {
        let mut taken = 0u64;
        let mut i = 0;
        while i < channels.len() {
            let bit = 1 << channels[i];
            if taken & bit != 0 {
                return false;
            }
            taken |= bit;
            i += 1;
        }
        true
    }
    const _: () = {
        assert!(distinct(&[
            PPS,
            STROBE_RISE,
            STROBE_FALL,
            XVS,
            LATENCY,
            LED_ON,
            LED_OFF
        ]));
        assert!(distinct(&[EVENT_PPS, EVENT_STROBE_RISE, EVENT_STROBE_FALL]));
        assert!(distinct(&[TASK_XVS, TASK_LED]));
    };
}

/// The pins whose state matters before anything else runs.
pub struct SafePins {
    pub led_en: GPIO11<'static>,
    pub bst_en: GPIO53<'static>,
    pub phy_rst_n: GPIO22<'static>,
    pub cam_en: GPIO10<'static>,
    pub sccb_sda: GPIO8<'static>,
    pub sccb_scl: GPIO9<'static>,
    pub xvs: GPIO7<'static>,
}

/// `CAM_EN`'s level that powers the module (FW-17): low, measured on the first module. R43
/// holds it there through reset, so the module is on until [`hold_safe`] runs.
pub const CAM_EN_ON: Level = Level::Low;
/// `CAM_EN`'s level that turns the module off.
pub const CAM_EN_OFF: Level = Level::High;

/// The camera's control lines, held in its off state: SCCB low against R41/R42 so they don't
/// feed the unpowered I/O ring, `XVS` low (FW-15), then `CAM_EN` at [`CAM_EN_OFF`].
///
/// SCCB and `XVS` are kept as pin tokens: the camera test lends them to the I²C driver and the
/// RMT, and [`CameraOff::hold_lines`] drives them low again afterwards. esp-hal's GPIO drivers have
/// no `Drop`, so a pin keeps the level an `Output` gave it after the `Output` is gone.
pub struct CameraOff {
    pub cam_en: Output<'static>,
    pub sccb_sda: GPIO8<'static>,
    pub sccb_scl: GPIO9<'static>,
    pub xvs: GPIO7<'static>,
}

impl CameraOff {
    /// Drives SCCB (open drain) and `XVS` low. `CAM_EN` is left as it is.
    pub fn hold_lines(&mut self) {
        let open_drain = OutputConfig::default().with_drive_mode(DriveMode::OpenDrain);
        Output::new(self.sccb_sda.reborrow(), Level::Low, open_drain);
        Output::new(self.sccb_scl.reborrow(), Level::Low, open_drain);
        Output::new(self.xvs.reborrow(), Level::Low, OutputConfig::default());
    }

    /// The camera's off state: its lines low, then `CAM_EN` at [`CAM_EN_OFF`].
    pub fn power_off(&mut self) {
        self.hold_lines();
        self.cam_en.set_level(CAM_EN_OFF);
    }
}

/// What [`hold_safe`] returns: the owners of the pins it set.
pub struct Safe {
    pub led_power: LedPower,
    pub phy_rst_n: Output<'static>,
    pub camera: CameraOff,
}

/// Drives every pin of [`SafePins`] to its safe level. Called first after `esp_hal::init`:
/// until then the board's pulls hold these nets (R56, U10's CTRL pull-down, R43, R44, the
/// PHY's internal pull-up on `PHY_RST_N`).
pub fn hold_safe(p: SafePins) -> Safe {
    let push_pull = OutputConfig::default();
    // R43 keeps the module on through reset: the lines go low while it is still powered,
    // then the module goes off.
    let mut camera = CameraOff {
        cam_en: Output::new(p.cam_en, CAM_EN_ON, push_pull),
        sccb_sda: p.sccb_sda,
        sccb_scl: p.sccb_scl,
        xvs: p.xvs,
    };
    camera.hold_lines();
    camera.cam_en.set_level(CAM_EN_OFF);
    Safe {
        led_power: LedPower::new(p.led_en, p.bst_en),
        phy_rst_n: Output::new(p.phy_rst_n, Level::Low, push_pull),
        camera,
    }
}

/// FW-20's I²C bus recovery on the bare pins, before the I²C driver takes them: SDA released,
/// 9 clocks on SCL, then a STOP (SDA low to high while SCL is high), about 100 kHz. The
/// board's pull-ups hold the lines; the pads' own pulls are off. Returns whether both lines
/// are high afterwards (nothing holds the bus).
pub fn i2c_recover(sda: impl Pin, scl: impl Pin) -> bool {
    let od = OutputConfig::default()
        .with_drive_mode(DriveMode::OpenDrain)
        .with_pull(Pull::None);
    let mut sda = Flex::new(sda);
    let mut scl = Flex::new(scl);
    // SCL released first, then SDA: a STOP for anyone listening.
    for pin in [&mut scl, &mut sda] {
        pin.apply_output_config(&od);
        pin.set_level(Level::High);
        pin.set_input_enable(true);
        pin.set_output_enable(true);
    }
    let delay = esp_hal::delay::Delay::new();
    for _ in 0..9 {
        scl.set_low();
        delay.delay_micros(5);
        scl.set_high();
        delay.delay_micros(5);
    }
    scl.set_low();
    sda.set_low();
    delay.delay_micros(5);
    scl.set_high();
    delay.delay_micros(5);
    sda.set_high();
    delay.delay_micros(5);
    sda.is_high() && scl.is_high()
}

/// Turns the internal pull-up and pull-down of GPIO `gpio` off (IO MUX `FUN_WPU`/`FUN_WPD`,
/// the bits esp-hal's own pull setting writes). For pads a driver configured with a pull the
/// board doesn't want, such as esp-hal's I²C, which turns the pull-ups on.
pub fn no_pull(gpio: usize) {
    // SAFETY: only the pull bits of the pad change; the pad's owner keeps every other setting.
    let io_mux = unsafe { esp32p4::IO_MUX::steal() };
    io_mux
        .gpio(gpio)
        .modify(|_, w| w.fun_wpu().clear_bit().fun_wpd().clear_bit());
}
