//! GPIO ETM event channels, GPIO ETM task channels and the pad input enable (TRM v1.0 §11.17).
//!
//! The GPIO ETM registers sit in `GPIO_EXT` (`GPIO_SD` in the PAC): `ETM_EVENT_CHn_CFG` at
//! 0x60 + 4n and `ETM_TASK_Pn_CFG` at 0xA0 + 4n. ESP-IDF's GPIO ETM driver
//! (`esp_driver_gpio/src/gpio_etm.c`) turns on no clock for them; the PAC's `CLOCK_GATE` at
//! 0x20 ("configuration registers for sigma delta modulation", which esp-hal 1.2.2 turns off
//! at start-up as the `GpioSd` peripheral) is a reserved word in ESP-IDF's
//! `soc/esp32p4/register/hw_ver3/soc/gpio_ext_struct.h` and is not touched here. [INFERENCE:
//! the ETM part of GPIO_EXT works with it off, as in ESP-IDF; not seen on the board yet.]

use crate::ids::{self, EventId, TaskId};
use crate::regs::{gpio_ext, io_mux};
use crate::{Edge, GPIO_ETM_CHANNELS, GPIO_PADS, GpioAction};

/// A GPIO ETM event channel bound to a pad, for one edge.
///
/// The event comes from the pad's **input** path after the GPIO filter (TRM v1.0 §11.17:
/// "the output signal of the corresponding GPIO Filter (see Figure 11.3-1) has a rising
/// edge"), so the pad's input must be enabled ([`pad_input`]). The pad may at the same time be
/// driven as an output by any signal (a GPIO matrix output such as the EMAC PPS, or a
/// [`GpioTask`]): with its input enabled, the input path sees the level the pad itself carries.
/// [INFERENCE: that a pad's own output reaches its GPIO ETM event through the input buffer is
/// what ESP-IDF's `test_gpio_etm.c` relies on (pads in `GPIO_MODE_INPUT_OUTPUT`); the delay
/// through the pad has not been measured.]
#[derive(Debug)]
pub struct GpioEvent {
    channel: u8,
    edge: Edge,
}

impl GpioEvent {
    /// Binds GPIO ETM event channel `channel` (0..=7) to pad `gpio` (0..=54) and enables it:
    /// `GPIO_EXT_ETM_EVENT_CHn_CFG.EVENT_SEL` = `gpio` (bits 0..=5), `EVENT_EN` = 1 (bit 7),
    /// written whole (the other bits are reserved). As ESP-IDF's
    /// `gpio_ll_etm_event_channel_set_gpio` and `gpio_ll_etm_enable_event_channel`.
    ///
    /// One channel produces all three edge events of its pad; `edge` only chooses which one
    /// [`GpioEvent::event`] names. Several channels may watch the same pad.
    ///
    /// # Safety
    ///
    /// The caller owns event channel `channel`: nothing else configures it while this value
    /// is in use (another `GpioEvent::new` on the same channel re-binds it).
    ///
    /// # Panics
    ///
    /// If `channel` > 7 or `gpio` > 54.
    pub unsafe fn new(channel: u8, gpio: u8, edge: Edge) -> Self {
        assert!(
            channel < GPIO_ETM_CHANNELS,
            "GPIO ETM event channel {channel}"
        );
        assert!(gpio < GPIO_PADS, "GPIO{gpio}");
        gpio_ext()
            .etm_event_ch_cfg(channel as usize)
            // SAFETY: `gpio` < 55 fits the 6-bit field.
            .write(|w| unsafe { w.event_sel().bits(gpio) }.event_en().set_bit());
        Self { channel, edge }
    }

    /// The event channel.
    pub const fn channel(&self) -> u8 {
        self.channel
    }

    /// The ETM event ID: `GPIO_EVT_CHn_{RISE,FALL,ANY}_EDGE`.
    pub const fn event(&self) -> EventId {
        ids::gpio_event(self.channel, self.edge)
    }

    /// Disables the event channel (`EVENT_EN` = 0); the pad selection stays.
    pub fn disable(self) {
        gpio_ext()
            .etm_event_ch_cfg(self.channel as usize)
            .modify(|_, w| w.event_en().clear_bit());
    }
}

/// A pad driven by a GPIO ETM task channel.
///
/// The task changes the pad's GPIO output level (TRM v1.0 §11.17: "GPIO goes high when
/// triggered"; with SET over CLEAR over TOGGLE when they coincide). For the level to reach the
/// pin, the pad must be a simple GPIO output: IO MUX function 1 (`MCU_SEL` = 1), the GPIO
/// matrix output "simple GPIO" and its output enabled (`GPIO_ENABLE_REG`), which is what an
/// esp-hal `Output` or an output-enabled `Flex` sets up. The TRM warns that while a task
/// channel controls the pad, the hardware may change `GPIO_OUT_REG`, `GPIO_FUNCn_OUT_INV_SEL`
/// and `GPIO_FUNCn_OUT_SEL`: reconfigure the pad only after [`GpioTask::release`].
#[derive(Debug)]
pub struct GpioTask {
    channel: u8,
    gpio: u8,
    action: GpioAction,
}

impl GpioTask {
    /// Puts pad `gpio` (0..=54) under GPIO ETM task channel `channel` (0..=7):
    /// `GPIO_EXT_ETM_TASK_GPIOy_SEL` = `channel` and `GPIO_EXT_ETM_TASK_GPIOy_EN` = 1, in byte
    /// `y % 4` of `GPIO_EXT_ETM_TASK_P(y / 4)_CFG` (bit 0 enable, bits 1..=3 channel), the
    /// pad's other three bytes kept. As ESP-IDF's `gpio_ll_etm_gpio_set_task_channel` and
    /// `gpio_ll_etm_enable_task_gpio`.
    ///
    /// One task channel takes all three actions and may drive several pads; `action` only
    /// chooses which one [`GpioTask::task`] names.
    ///
    /// # Safety
    ///
    /// - The caller owns the pad's task selection, and no other code changes
    ///   `ETM_TASK_P(gpio / 4)_CFG` at the same time (it holds three other pads; this is an
    ///   unlocked read-modify-write).
    /// - The pad is set up as an output as described on [`GpioTask`].
    ///
    /// # Panics
    ///
    /// If `channel` > 7 or `gpio` > 54.
    pub unsafe fn new(channel: u8, gpio: u8, action: GpioAction) -> Self {
        assert!(
            channel < GPIO_ETM_CHANNELS,
            "GPIO ETM task channel {channel}"
        );
        assert!(gpio < GPIO_PADS, "GPIO{gpio}");
        let shift = 8 * (gpio as u32 % 4);
        let byte = (1 | ((channel as u32) << 1)) << shift;
        // SAFETY: `gpio` < 55 was checked; the caller rules out a concurrent writer.
        unsafe { modify_task_cfg(gpio, |v| (v & !(0xF << shift)) | byte) };
        Self {
            channel,
            gpio,
            action,
        }
    }

    /// The task channel.
    pub const fn channel(&self) -> u8 {
        self.channel
    }

    /// The pad.
    pub const fn gpio(&self) -> u8 {
        self.gpio
    }

    /// The ETM task ID: `GPIO_TASK_CHn_{SET,CLEAR,TOGGLE}`.
    pub const fn task(&self) -> TaskId {
        ids::gpio_task(self.channel, self.action)
    }

    /// Takes the pad out of the task channel (`GPIO_EXT_ETM_TASK_GPIOy_EN` = 0).
    pub fn release(self) {
        let shift = 8 * (self.gpio as u32 % 4);
        // SAFETY: `new`'s contract still holds for this pad's byte.
        unsafe { modify_task_cfg(self.gpio, |v| v & !(1 << shift)) };
    }
}

/// Read-modify-write of `GPIO_EXT_ETM_TASK_P(gpio / 4)_CFG`.
///
/// The PAC gives the 14 registers (0xA0..=0xD4) distinct types, so they are addressed from
/// `ETM_TASK_P0_CFG` by word offset, as esp-hal 1.2.2's `gpio/etm.rs` does.
///
/// # Safety
///
/// `gpio` < 55, and no other code writes the register at the same time.
unsafe fn modify_task_cfg(gpio: u8, f: impl FnOnce(u32) -> u32) {
    let reg = gpio_ext()
        .etm_task_p0_cfg()
        .as_ptr()
        .wrapping_add(gpio as usize / 4);
    // SAFETY: `gpio / 4` <= 13: one of the 14 task registers, device memory, accessed
    // volatile; the caller rules out a concurrent writer.
    unsafe { reg.write_volatile(f(reg.read_volatile())) }
}

/// Enables pad `gpio`'s input buffer: `IO_MUX_GPIOn_REG.FUN_IE` (bit 9) = 1, the other fields
/// kept (pulls, drive strength, function, filter).
///
/// A GPIO ETM event reads the pad through its input path ([`GpioEvent`]); an esp-hal `Output`
/// leaves the input off. The pull-ups and pull-downs are not changed. `FILTER_EN` (bit 15) is
/// kept as it is (reset 0): the GPIO glitch filter, when on, sits in front of the event and
/// adds delay [INFERENCE from TRM v1.0 Figure 11.3-1].
///
/// # Safety
///
/// No other code changes the pad's `IO_MUX_GPIOn_REG` at the same time (esp-hal writes it when
/// a pin driver is created or reconfigured): this is an unlocked read-modify-write. A later
/// esp-hal reconfiguration of the pad may clear `FUN_IE` again.
///
/// # Panics
///
/// If `gpio` > 54.
pub unsafe fn pad_input(gpio: u8) {
    assert!(gpio < GPIO_PADS, "GPIO{gpio}");
    io_mux()
        .gpio(gpio as usize)
        .modify(|_, w| w.fun_ie().set_bit());
}
