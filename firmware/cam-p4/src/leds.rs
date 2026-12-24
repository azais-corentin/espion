//! The IR LEDs in normal operation: lit with the triggered frames of the camera stream, while a
//! host asks for it (`espion_proto::cam::LedSettings`). Not in the `boost-test` and `led-test`
//! builds, where the host drives them.
//!
//! **Each pulse is made by hardware.** The sensor's STROBE times it: from the start of the exposure
//! to [`SPARE_LINES`] before its end, at most [`PULSE_MAX_NS`] (FW-9). `LED_EN` lets it through:
//! the timer alarm that raises `XVS` raises it too, through ETM, and STROBE's falling edge drops it
//! again. Software only decides whether the next alarm may ([`Leds::gate`]): nothing lights if it
//! hangs, nor on a second STROBE pulse of the same frame.
//!
//! **The supply** follows the string's voltage (FW-22, [`crate::headroom`]). A SYSTIMER interrupt
//! starts one conversion of `LED_K` [`SAMPLE_LEAD_NS`] before the end of each pulse; the
//! result moves the boost's duty before the next. Another conversion between the pulses shows that
//! the current flowed.
//!
//! **Q1's mean power** stays under [`P_LIMIT_MW`] from the first pulse: each frame earns that much
//! energy, and a pulse that would cost more than was earned is left out (after a warm start, when
//! the bank still holds more than the string needs).
//!
//! **They stop** for good, until the host turns them off and on, at a fault ([`LedFault`]) or when
//! the chip reaches [`CHIP_MAX_MC`] or its temperature can't be read. They stop at once when the PoE power drops (the `PWR_SRC`
//! interrupt, `crate::power`), when no host asks any more, and before a flash write.
//!
//! [`Leds`] belongs to the trigger's task (`sync::trigger`), which calls it every millisecond.

use core::cell::{Cell, RefCell};
use core::fmt;

use critical_section::Mutex;
use embassy_time::{Duration, Instant};
use esp_hal::handler;
use esp_hal::interrupt::{self, Priority};
use esp_hal::peripherals::Interrupt;
use esp_hal::ram;
use esp32p4_etm::ids::{EventId, gpio_task};
use esp32p4_etm::{Comparator, Etm, GpioAction, GpioTask, SystimerCompare};
use espion_proto::cam::{self, DARK_EVERY, LedFault, LedStatus, LedWait};

use crate::adc::{self, LedKSense};
use crate::boost::{self, Boost};
use crate::headroom::{self, Headroom};
use crate::{event, power, temp};

/// Longest pulse (FW-9).
pub const PULSE_MAX_NS: u32 = 500_000;
/// Shortest pulse: `LED_K_SENSE` settles in 0.1 ms and is read [`SAMPLE_LEAD_NS`] before the end
/// (FW-22), so every pulse can be judged.
const PULSE_MIN_NS: u32 = cam::LED_PULSE_MIN_NS;
/// Lines the camera exposes longer than the pulse (FW-9: at least 3).
pub const SPARE_LINES: u16 = cam::LED_SPARE_LINES;
/// A pulse longer than this is a fault (FW-9).
const PULSE_FAULT_NS: u32 = PULSE_MAX_NS + 50_000;
/// The conversion starts this long before the pulse's end (FW-22: within its last 50 µs).
const SAMPLE_LEAD_NS: u32 = 50_000;
/// One started closer than this to the pulse's end, or sooner after its start, is not used.
const SAMPLE_HOLD_NS: u32 = 25_000;
const SAMPLE_SETTLE_NS: u32 = 95_000;
/// The between-pulse conversion, after the trigger: the bank has recovered (led.md, Recovery).
const BETWEEN: Duration = Duration::from_micros(5500);

/// FW-22's between-pulse floor, V(`LED_K`) = 1 V, and the readings in a row below it that count.
const FLOOR_MV: u32 = 1000;
const FLOOR_MAX: u8 = 2;
/// Conducting, `LED_K` falls at least this far below its between-pulse level (FW-22), and the
/// pulses in a row without that that count.
const SINK_ON_MV: u32 = 1500;
const SINK_OFF_MAX: u8 = 5;
/// Pulses, or steps of the ramp, in a row without a reading before the loop counts as blind
/// (FW-22: 1 s at most).
const BLIND_MAX: u16 = 120;

/// Q1's mean power limit (FW-22).
const P_LIMIT_MW: u32 = 400;
/// The most LED current the design allows (the DC derating curve at 30 °C, led.md).
const I_LED_MAX_MA: u32 = 933;
/// Half the bank's droop over a [`PULSE_MAX_NS`] pulse at [`I_LED_MAX_MA`] and 660 µF − 20 %.
const HALF_DROOP_MV: u32 = 450;
/// Energy one frame period earns, and the most that is kept: a pulse at full scale, µJ.
const EARNED_UJ: u32 = P_LIMIT_MW * 1000 / 120;
const EARNED_MAX_UJ: u32 = 10_000;

/// The chip's temperature that stops the LEDs, m°C (user decision 2026-12-24). It is the P4's die;
/// the LEDs and Q1 are not measured.
const CHIP_MAX_MC: i32 = 52_000;
const CHIP_EVERY: Duration = Duration::from_millis(500);

/// ETM channels: `XVS`'s alarm to `LED_EN` high ([`power::gate`] turns it on and off), STROBE's
/// falling edge to `LED_EN` low; and the GPIO ETM task channel of `LED_EN`.
const ETM_LED_OFF: u8 = 6;
const LED_TASK: u8 = 1;

/// What a conversion is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    InPulse,
    Between,
}

/// The ADC while the LEDs run (the status line has it otherwise), and the timer that starts it.
struct Sampler {
    k: Option<LedKSense>,
    timer: Option<SystimerCompare>,
    running: Option<(Kind, Instant)>,
}

impl Sampler {
    fn start(&mut self, kind: Kind) {
        if let Some(k) = &mut self.k {
            k.begin();
            self.running = Some((kind, Instant::now()));
        }
    }

    /// The result of the conversion of `kind`, once: `LED_K` in mV, and when it started.
    fn take(&mut self, kind: Kind) -> Option<(u32, Instant)> {
        let (_, at) = self.running.filter(|r| r.0 == kind)?;
        let r = self.k.as_mut()?.end()?;
        self.running = None;
        Some((r.led_k_mv, at))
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
        s.start(Kind::InPulse);
    });
}

/// What the LEDs do, for the camera stream's state and the status line.
#[derive(Clone, Copy)]
pub struct Report {
    pub status: LedStatus,
    pub pulse_ns: u32,
    pub duty: u16,
    /// `LED_K` at the last pulse's end and between pulses, mV.
    pub in_pulse_mv: u32,
    pub between_mv: u32,
    /// Since boot: pulses, those without a reading, and those left out for Q1's sake.
    pub pulses: u32,
    pub unread: u32,
    pub left_out: u32,
    /// The longest pulse, ns.
    pub width_max_ns: u32,
}

static REPORT: Mutex<Cell<Option<Report>>> = Mutex::new(Cell::new(None));

/// `None`: this board's LEDs can't be driven (no frame triggers, or no boost).
pub fn report() -> Option<Report> {
    critical_section::with(|cs| REPORT.borrow(cs).get())
}

/// What the next frame will be.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Gate {
    pub lit: bool,
    /// Dark on every board, for the ambient light.
    pub dark: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Off,
    /// The boost ramps up from its idle level (FW-7); the last step.
    Ramp(Instant),
    On,
}

pub struct Leds {
    boost: Boost,
    phase: Phase,
    /// A host wants them.
    wanted: bool,
    fault: Option<LedFault>,
    headroom: Headroom,
    earned_uj: u32,
    /// The last pulse's reading is still to be compared with the one after it.
    judged: Option<u32>,
    asked_between: bool,
    below_floor: u8,
    not_conducting: u8,
    blind: u16,
    chip_due: Instant,
    r: Report,
}

/// The energy a pulse of `pulse_ns` may leave in Q1 when it ends with `led_k_mv`, µJ.
fn cost_uj(led_k_mv: u32, pulse_ns: u32) -> u32 {
    // mV x mA = µW.
    let uw = u64::from(led_k_mv + HALF_DROOP_MV) * u64::from(I_LED_MAX_MA);
    (uw * u64::from(pulse_ns) / 1_000_000_000) as u32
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
            boost,
            phase: Phase::Off,
            wanted: false,
            fault: None,
            headroom: Headroom::default(),
            earned_uj: 0,
            judged: None,
            asked_between: false,
            below_floor: 0,
            not_conducting: 0,
            blind: 0,
            chip_due: Instant::now(),
            r: Report {
                status: LedStatus::Off,
                pulse_ns: 0,
                duty: 0,
                in_pulse_mv: 0,
                between_mv: 0,
                pulses: 0,
                unread: 0,
                left_out: 0,
                width_max_ns: 0,
            },
        }
    }

    /// Decides whether the alarm just set for frame `k` lights it, with STROBE pulses of
    /// `pulse_ns`.
    pub fn gate(&mut self, k: u64, pulse_ns: u32) -> Gate {
        let dark = self.wanted && k % DARK_EVERY == DARK_EVERY - 1;
        self.earned_uj = (self.earned_uj + EARNED_UJ).min(EARNED_MAX_UJ);
        let mut lit =
            self.phase == Phase::On && !dark && (PULSE_MIN_NS..=PULSE_MAX_NS).contains(&pulse_ns);
        if lit {
            let cost = cost_uj(self.r.in_pulse_mv, pulse_ns);
            if cost <= self.earned_uj {
                self.earned_uj -= cost;
            } else {
                lit = false;
                self.r.left_out = self.r.left_out.wrapping_add(1);
            }
        }
        lit = power::gate(lit);
        if lit {
            self.r.pulses = self.r.pulses.wrapping_add(1);
        }
        Gate { lit, dark }
    }

    /// Has `LED_K` read at `at`: [`SAMPLE_LEAD_NS`] before the end of a pulse that starts at
    /// `start_us` and lasts `pulse_ns`.
    pub fn read_in_pulse(&self, start_us: u64, pulse_ns: u32) {
        let at = start_us + u64::from(pulse_ns.saturating_sub(SAMPLE_LEAD_NS) / 1000);
        sampler(|s| {
            if let Some(t) = &s.timer {
                // SYSTIMER runs at 16 MHz.
                t.arm(at * 16);
            }
        });
    }

    /// A lit pulse is over: it started at `start_us` and lasted `width_ns` (`None`: not seen in
    /// time).
    pub fn pulse(&mut self, start_us: u64, width_ns: Option<u32>) {
        let sample = sampler(|s| s.take(Kind::InPulse));
        self.asked_between = false;
        self.judged = None;
        if self.phase != Phase::On {
            return;
        }
        let read = width_ns.and_then(|width| {
            self.r.width_max_ns = self.r.width_max_ns.max(width);
            let (mv, at) = sample?;
            let after = u32::try_from(at.as_micros().saturating_sub(start_us)).ok()? * 1000;
            (after >= SAMPLE_SETTLE_NS && after + SAMPLE_HOLD_NS <= width).then_some(mv)
        });
        if width_ns.is_some_and(|w| w > PULSE_FAULT_NS) {
            return self.stop(LedFault::LongPulse);
        }
        let Some(mv) = read else {
            self.r.unread = self.r.unread.wrapping_add(1);
            self.blind += 1;
            if self.blind >= BLIND_MAX {
                self.stop(LedFault::NoReading);
            }
            return;
        };
        self.blind = 0;
        self.r.in_pulse_mv = mv;
        self.judged = Some(mv);
        match self.headroom.next(self.boost.duty(), mv) {
            Ok(duty) => self.boost.hold(duty),
            Err(headroom::Fault::LowSupply) => self.stop(LedFault::LowSupply),
            Err(headroom::Fault::Shorted) => self.stop(LedFault::Shorted),
        }
    }

    /// Every millisecond: `triggering` frames, the last one's trigger at `trigger`, with pulses of
    /// `pulse_ns`; `wanted` by a host, which turned them off since the last look if `cleared`.
    pub fn tick(
        &mut self,
        now: Instant,
        wanted: bool,
        cleared: bool,
        triggering: bool,
        trigger: Option<Instant>,
        pulse_ns: u32,
    ) {
        self.wanted = wanted;
        self.r.pulse_ns = pulse_ns;
        if !wanted || cleared {
            (self.fault, self.chip_due) = (None, now);
        }
        if wanted && now >= self.chip_due {
            self.chip_due = now + CHIP_EVERY;
            let t = temp::milli_celsius();
            if t.is_none_or(|t| t >= CHIP_MAX_MC) && self.fault.is_none() {
                if t.is_none() {
                    log::error!("leds: no chip temperature");
                }
                self.stop(LedFault::Hot);
            }
        }
        let status = if !wanted {
            LedStatus::Off
        } else if let Some(f) = self.fault {
            LedStatus::Stopped(f)
        } else if power::boost_locked() {
            LedStatus::Waiting(LedWait::PowerLost)
        } else if !power::on_poe() {
            LedStatus::Waiting(LedWait::Usb)
        } else if !triggering {
            LedStatus::Waiting(LedWait::NotTriggered)
        } else if pulse_ns < PULSE_MIN_NS {
            LedStatus::Waiting(LedWait::ShortExposure)
        } else {
            self.run(now, trigger);
            match (self.fault, self.phase) {
                (Some(f), _) => LedStatus::Stopped(f),
                (None, Phase::On) => LedStatus::On,
                (None, _) => LedStatus::Starting,
            }
        };
        if !matches!(status, LedStatus::On | LedStatus::Starting) {
            self.off();
        }
        if status != self.r.status {
            self.r.status = status;
            event!(
                "leds",
                "{status:?}, duty {}/{}, LED_K {} mV at the pulse's end, {} mV between",
                self.boost.duty(),
                boost::PERIOD,
                self.r.in_pulse_mv,
                self.r.between_mv,
            );
        }
        self.r.duty = self.boost.duty();
        critical_section::with(|cs| REPORT.borrow(cs).set(Some(self.r)));
    }

    /// The supply's ramp, then the readings between the pulses.
    fn run(&mut self, now: Instant, trigger: Option<Instant>) {
        match self.phase {
            Phase::Off => {
                // The status line may be reading: at the next look then.
                let Ok(mut slot) = adc::LED_K.try_lock() else {
                    return;
                };
                let Some(k) = slot.take() else { return };
                sampler(|s| {
                    s.k = Some(k);
                    s.running = None;
                });
                self.headroom = Headroom::default();
                (self.earned_uj, self.judged, self.asked_between) = (0, None, true);
                (self.below_floor, self.not_conducting, self.blind) = (0, 0, 0);
                if let Err(e) = self.boost.begin(boost::START_TICKS) {
                    log::error!("leds: boost: {e}");
                    return self.stop(LedFault::NoSupply);
                }
                sampler(|s| s.start(Kind::Between));
                self.phase = Phase::Ramp(now);
            }
            Phase::Ramp(step) if now - step >= boost::RAMP_STEP => {
                if let Some((mv, _)) = sampler(|s| s.take(Kind::Between)) {
                    self.blind = 0;
                    self.r.between_mv = mv;
                    if self.boost.duty() >= headroom::DUTY_MIN && mv >= headroom::START_MV {
                        // No pulse yet: it can't end higher than this.
                        self.r.in_pulse_mv = mv;
                        self.phase = Phase::On;
                        return;
                    }
                    if self.boost.duty() >= headroom::DUTY_MAX {
                        return self.stop(LedFault::NoSupply);
                    }
                    self.boost.hold(self.boost.duty() + 1);
                } else {
                    self.blind += 1;
                    if self.blind >= BLIND_MAX {
                        return self.stop(LedFault::NoReading);
                    }
                }
                sampler(|s| s.start(Kind::Between));
                self.phase = Phase::Ramp(now);
            }
            Phase::Ramp(_) => {}
            Phase::On => {
                if !self.asked_between {
                    if trigger.is_some_and(|t| now - t >= BETWEEN) {
                        self.asked_between = true;
                        sampler(|s| s.start(Kind::Between));
                    }
                } else if let Some((mv, _)) = sampler(|s| s.take(Kind::Between)) {
                    self.between(mv);
                }
            }
        }
    }

    /// `LED_K` between two pulses: whether the supply is there, and the current flowed.
    fn between(&mut self, mv: u32) {
        self.r.between_mv = mv;
        self.below_floor = if mv < FLOOR_MV {
            self.below_floor + 1
        } else {
            0
        };
        if self.below_floor >= FLOOR_MAX {
            return self.stop(LedFault::NoSupply);
        }
        if let Some(inside) = self.judged.take() {
            self.not_conducting = if inside + SINK_ON_MV > mv {
                self.not_conducting + 1
            } else {
                0
            };
            if self.not_conducting >= SINK_OFF_MAX {
                self.stop(LedFault::NoCurrent);
            }
        }
    }

    /// Off for `why`, until the host turns them off and on.
    fn stop(&mut self, why: LedFault) {
        self.fault = Some(why);
        self.off();
    }

    /// FW-7's normal power-down: `LED_EN`, then the boost; and the ADC back to the status line.
    fn off(&mut self) {
        power::close_gate();
        if self.phase != Phase::Off {
            self.phase = Phase::Off;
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
                boost::PERIOD,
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
