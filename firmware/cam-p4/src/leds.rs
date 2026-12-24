//! The IR LEDs in normal operation: lit with the triggered frames of the camera stream, while a
//! host asks for it (`espion_proto::cam::LedSettings`). Not in the `boost-test` and `led-test`
//! builds, where the host drives them. When they may light, how their supply is set and what stops
//! them, [`cam_logic::lamp`] decides; this is their hardware.
//!
//! **Each pulse is made by hardware.** The sensor's STROBE times it: from the start of the exposure
//! to [`LED_SPARE_LINES`](cam_logic::budget::LED_SPARE_LINES) before its end, at most
//! [`PULSE_MAX_NS`](cam_logic::budget::PULSE_MAX_NS) (FW-9). `LED_EN` lets it through: the timer alarm
//! that raises `XVS` raises it too, through ETM, and STROBE's falling edge drops it again. Software
//! only decides whether the next alarm may ([`power::gate`]): nothing lights if it hangs, nor on a
//! second STROBE pulse of the same frame.
//!
//! **The supply** follows the string's voltage (FW-22). A SYSTIMER interrupt starts one conversion of
//! `LED_K` near the end of each pulse; another between the pulses shows that the current flowed.
//!
//! They stop at once when the PoE power drops (the `PWR_SRC` interrupt, `crate::power`), and before a
//! flash write.
//!
//! [`Leds`] belongs to the trigger's task (`sync::trigger`), which calls it every millisecond.

use core::cell::{Cell, RefCell};
use core::fmt;

use cam_logic::frames::Light;
use cam_logic::headroom;
use cam_logic::lamp::{Lamp, LampHw, Now, Reading, Report, Start, Supply, When};
use critical_section::Mutex;
use embassy_time::Instant;
use esp_hal::handler;
use esp_hal::interrupt::{self, Priority};
use esp_hal::peripherals::Interrupt;
use esp_hal::ram;
use esp32p4_etm::ids::{EventId, gpio_task};
use esp32p4_etm::{Comparator, Etm, GpioAction, GpioTask, SystimerCompare};
use espion_proto::cam::LedStatus;

use crate::adc::{self, LedKSense};
use crate::boost::{self, Boost};
use crate::{event, power, temp};

const _: () = assert!(headroom::DUTY_MAX == boost::PERIOD);

/// ETM channels: `XVS`'s alarm to `LED_EN` high ([`power::gate`] turns it on and off), STROBE's
/// falling edge to `LED_EN` low; and the GPIO ETM task channel of `LED_EN`.
const ETM_LED_OFF: u8 = 6;
const LED_TASK: u8 = 1;

/// The ADC while the LEDs run (the status line has it otherwise), and the timer that starts it.
struct Sampler {
    k: Option<LedKSense>,
    timer: Option<SystimerCompare>,
    /// The conversion started last, and when.
    running: Option<(When, Instant)>,
}

impl Sampler {
    fn start(&mut self, when: When) {
        if let Some(k) = &mut self.k {
            k.begin();
            self.running = Some((when, Instant::now()));
        }
    }

    /// The result of the conversion for `when`, once.
    fn take(&mut self, when: When) -> Option<Reading> {
        let (_, at) = self.running.filter(|r| r.0 == when)?;
        let r = self.k.as_mut()?.end()?;
        self.running = None;
        Some(Reading {
            led_k_mv: r.led_k_mv,
            at_us: at.as_micros(),
        })
    }
}

static SAMPLER: Mutex<RefCell<Sampler>> = Mutex::new(RefCell::new(Sampler {
    k: None,
    timer: None,
    running: None,
}));

fn sampler<R>(f: impl FnOnce(&mut Sampler) -> R) -> R {
    critical_section::with(|cs| f(&mut SAMPLER.borrow_ref_mut(cs)))
}

/// Near the end of a pulse. Above the other interrupts and in RAM: a late conversion is lost.
#[handler(priority = Priority::Priority3)]
#[ram]
fn sample_now() {
    sampler(|s| {
        if let Some(t) = &s.timer {
            t.disable();
            t.clear_interrupt();
        }
        s.start(When::InPulse);
    });
}

static REPORT: Mutex<Cell<Option<Report>>> = Mutex::new(Cell::new(None));

/// `None`: this board's LEDs can't be driven (no frame triggers, or no boost).
pub fn report() -> Option<Report> {
    critical_section::with(|cs| REPORT.borrow(cs).get())
}

/// The boost, `LED_EN` and the ADC, for [`Lamp`].
struct Hw {
    boost: Boost,
}

impl LampHw for Hw {
    fn supply(&mut self) -> Supply {
        if power::boost_locked() {
            Supply::Locked
        } else if power::on_poe() {
            Supply::Poe
        } else {
            Supply::Usb
        }
    }

    fn chip_mc(&mut self) -> Option<i32> {
        temp::milli_celsius()
    }

    fn start(&mut self) -> Start {
        // The status line may be reading.
        let Ok(mut slot) = adc::LED_K.try_lock() else {
            return Start::Busy;
        };
        let Some(k) = slot.take() else {
            return Start::Busy;
        };
        sampler(|s| {
            s.k = Some(k);
            s.running = None;
        });
        match self.boost.begin(boost::START_TICKS) {
            Ok(()) => Start::Started,
            Err(e) => {
                log::error!("leds: boost: {e}");
                Start::Failed
            }
        }
    }

    fn duty(&mut self) -> u16 {
        self.boost.duty()
    }

    fn hold(&mut self, duty: u16) {
        self.boost.hold(duty);
    }

    /// FW-7's normal power-down.
    fn off(&mut self) {
        power::close_gate();
        if self.boost.is_on() {
            self.boost.off();
        }
        sampler(|s| {
            if s.k.is_some()
                && let Ok(mut slot) = adc::LED_K.try_lock()
            {
                if let Some(t) = &s.timer {
                    t.disable();
                }
                s.running = None;
                *slot = s.k.take();
            }
        });
    }

    fn gate(&mut self, open: bool) -> bool {
        power::gate(open)
    }

    fn drop_led_en(&mut self) {
        power::drop_led_en();
    }

    fn read_at(&mut self, at_us: u64) {
        sampler(|s| {
            if let Some(t) = &s.timer {
                // SYSTIMER runs at 16 MHz.
                t.arm(at_us * 16);
            }
        });
    }

    fn read_now(&mut self) {
        sampler(|s| s.start(When::Between));
    }

    fn reading(&mut self, when: When) -> Option<Reading> {
        sampler(|s| s.take(when))
    }
}

/// The LEDs and their hardware.
pub struct Leds {
    lamp: Lamp,
    hw: Hw,
}

impl Leds {
    /// `alarm` raises `XVS`, `strobe_end` is STROBE's falling edge.
    ///
    /// # Safety
    ///
    /// Once, after the boot checks: ETM channels 5 and 6, GPIO ETM task channel 1 and SYSTIMER
    /// comparator 2 are this module's.
    pub unsafe fn new(boost: Boost, etm: Etm, alarm: EventId, strobe_end: EventId) -> Self {
        // SAFETY: `LED_EN` is an output, low (`power::LedPower`), and this binds it only once.
        let on = unsafe { GpioTask::new(LED_TASK, power::LED_EN_GPIO, GpioAction::Set) };
        etm.channel(power::ETM_LED_ON).connect(alarm, on.task());
        let off = etm.channel(ETM_LED_OFF);
        off.connect(strobe_end, gpio_task(LED_TASK, GpioAction::Clear));
        off.enable();
        power::gate_ready();
        // SAFETY: the comparator is this module's; esp-hal's SYSTIMER driver is not used.
        let timer = unsafe { SystimerCompare::new(Comparator::C2) };
        timer.clear_interrupt();
        timer.listen(true);
        sampler(|s| s.timer = Some(timer));
        interrupt::bind_handler(Interrupt::SYSTIMER_TARGET2, sample_now);
        Self {
            lamp: Lamp::new(),
            hw: Hw { boost },
        }
    }

    /// [`Lamp::light`].
    pub fn light(&mut self, k: u64, pulse_ns: u32) -> Light {
        self.lamp.light(&mut self.hw, k, pulse_ns)
    }

    /// [`Lamp::expect`].
    pub fn expect(&mut self, start_us: u64, pulse_ns: u32) {
        self.lamp.expect(&mut self.hw, start_us, pulse_ns);
    }

    /// [`Lamp::over`].
    pub fn over(&mut self, start_us: u64, width_ns: Option<u32>) {
        self.lamp.over(&mut self.hw, start_us, width_ns);
    }

    /// [`Lamp::tick`], and the report for the others.
    pub fn tick(&mut self, now: &Now) {
        let changed = self.lamp.tick(&mut self.hw, now);
        let r = *self.lamp.report();
        if changed {
            event!(
                "leds",
                "{:?}, duty {}/{}, LED_K {} mV at the pulse's end, {} mV between",
                r.status,
                r.duty,
                headroom::DUTY_MAX,
                r.in_pulse_mv,
                r.between_mv,
            );
        }
        critical_section::with(|cs| REPORT.borrow(cs).set(Some(r)));
    }
}

/// The status line's fields.
pub struct Status;

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(r) = report() else {
            return f.write_str("leds=none");
        };
        match r.status {
            LedStatus::Off => f.write_str("leds=off")?,
            LedStatus::Waiting(w) => write!(f, "leds=waiting/{w:?}")?,
            LedStatus::Starting => f.write_str("leds=starting")?,
            LedStatus::On => f.write_str("leds=on")?,
            LedStatus::Stopped(w) => write!(f, "leds=stopped/{w:?}")?,
        }
        if r.pulses > 0 {
            write!(
                f,
                " duty={}/{} in={}mV between={}mV pulses={} unread={} left_out={} pulse={}us widest={}us",
                r.duty,
                headroom::DUTY_MAX,
                r.in_pulse_mv,
                r.between_mv,
                r.pulses,
                r.unread,
                r.left_out,
                r.pulse_ns / 1000,
                r.width_max_ns / 1000,
            )?;
        }
        Ok(())
    }
}
