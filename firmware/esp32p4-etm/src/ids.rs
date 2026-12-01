//! Event and task IDs of the SOC_ETM: the values `SOC_ETM_CHn_EVT_ID` and `SOC_ETM_CHn_TASK_ID`
//! take (TRM v1.0 §15.3.2, Table 15.3-1 "Selectable Events for ETM Channeln", and §15.3.3,
//! Table 15.3-2 "Mappable Tasks for ETM Channeln").
//!
//! Source: ESP-IDF `components/soc/esp32p4/include/soc/soc_etm_source.h` (Apache-2.0 OR MIT),
//! master at commit `c5e77756710dae3ffa794b3c55698470e3c7d686` (2026-11-30), fetched
//! 2026-12-01. The file's IDs date from commit `8d993931` (2023-07-27, "feat(etm): update etm
//! source on p4"); its last change (`da18980f`, 2025-11-28) was the licence. The file has no
//! chip-revision conditions. Only the IDs this crate's users need are here; the names are
//! ESP-IDF's.
//!
//! Cross-check with the TRM v1.0 tables: every GPIO, TIMG timer 0 and SYSTIMER ID below
//! matches. The TRM tables list **no TIMG timer 1 IDs** (events 54 and 56, tasks 98..=102 and
//! 108..=112 are missing from them), while its event and task status registers
//! (`SOC_ETM_TG1_EVT_CNT_CMP_TIMER1_ST`, `SOC_ETM_TG1_TASK_CNT_CAP_TIMER1_ST`, …, §15.5) and
//! ESP-IDF's `TIMER_LL_ETM_TASK_TABLE` / `TIMER_LL_ETM_EVENT_TABLE`
//! (`components/esp_hal_timg/esp32p4/include/hal/timer_ll.h`) have them. [INFERENCE: timer 1
//! has the same ETM events and tasks as timer 0, at the IDs ESP-IDF gives; not seen working on
//! the board yet.]
//!
//! ESP-IDF builds the GPIO IDs as `GPIO_EVT_CH0_RISE_EDGE + ch` and so on
//! (`components/esp_hal_gpio/esp32p4/include/hal/gpio_etm_ll.h`, `GPIO_LL_ETM_EVENT_ID_*`,
//! `GPIO_LL_ETM_TASK_ID_*`); [`gpio_event`], [`gpio_task`], [`timg_alarm_event`],
//! [`timg_task`] and [`systimer_compare_event`] compute the same way, and the host tests check
//! them against every constant.

use crate::{Comparator, Edge, GpioAction, TimerGroup, TimerIndex, TimerTask};

/// An ETM event ID (`SOC_ETM_CHn_EVT_ID`, 8 bits; 0 is "no event").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EventId(u8);

impl EventId {
    /// The register value.
    pub const fn raw(self) -> u8 {
        self.0
    }
}

/// An ETM task ID (`SOC_ETM_CHn_TASK_ID`, 8 bits; 0 is "no task").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskId(u8);

impl TaskId {
    /// The register value.
    pub const fn raw(self) -> u8 {
        self.0
    }
}

// --- GPIO ETM events (TRM v1.0 §11.17) ---------------------------------------------------

/// GPIO ETM event channel 0: rising edge on its pad.
pub const GPIO_EVT_CH0_RISE_EDGE: EventId = EventId(1);
/// GPIO ETM event channel 1: rising edge on its pad.
pub const GPIO_EVT_CH1_RISE_EDGE: EventId = EventId(2);
/// GPIO ETM event channel 2: rising edge on its pad.
pub const GPIO_EVT_CH2_RISE_EDGE: EventId = EventId(3);
/// GPIO ETM event channel 3: rising edge on its pad.
pub const GPIO_EVT_CH3_RISE_EDGE: EventId = EventId(4);
/// GPIO ETM event channel 4: rising edge on its pad.
pub const GPIO_EVT_CH4_RISE_EDGE: EventId = EventId(5);
/// GPIO ETM event channel 5: rising edge on its pad.
pub const GPIO_EVT_CH5_RISE_EDGE: EventId = EventId(6);
/// GPIO ETM event channel 6: rising edge on its pad.
pub const GPIO_EVT_CH6_RISE_EDGE: EventId = EventId(7);
/// GPIO ETM event channel 7: rising edge on its pad.
pub const GPIO_EVT_CH7_RISE_EDGE: EventId = EventId(8);
/// GPIO ETM event channel 0: falling edge on its pad.
pub const GPIO_EVT_CH0_FALL_EDGE: EventId = EventId(9);
/// GPIO ETM event channel 1: falling edge on its pad.
pub const GPIO_EVT_CH1_FALL_EDGE: EventId = EventId(10);
/// GPIO ETM event channel 2: falling edge on its pad.
pub const GPIO_EVT_CH2_FALL_EDGE: EventId = EventId(11);
/// GPIO ETM event channel 3: falling edge on its pad.
pub const GPIO_EVT_CH3_FALL_EDGE: EventId = EventId(12);
/// GPIO ETM event channel 4: falling edge on its pad.
pub const GPIO_EVT_CH4_FALL_EDGE: EventId = EventId(13);
/// GPIO ETM event channel 5: falling edge on its pad.
pub const GPIO_EVT_CH5_FALL_EDGE: EventId = EventId(14);
/// GPIO ETM event channel 6: falling edge on its pad.
pub const GPIO_EVT_CH6_FALL_EDGE: EventId = EventId(15);
/// GPIO ETM event channel 7: falling edge on its pad.
pub const GPIO_EVT_CH7_FALL_EDGE: EventId = EventId(16);
/// GPIO ETM event channel 0: any edge on its pad.
pub const GPIO_EVT_CH0_ANY_EDGE: EventId = EventId(17);
/// GPIO ETM event channel 1: any edge on its pad.
pub const GPIO_EVT_CH1_ANY_EDGE: EventId = EventId(18);
/// GPIO ETM event channel 2: any edge on its pad.
pub const GPIO_EVT_CH2_ANY_EDGE: EventId = EventId(19);
/// GPIO ETM event channel 3: any edge on its pad.
pub const GPIO_EVT_CH3_ANY_EDGE: EventId = EventId(20);
/// GPIO ETM event channel 4: any edge on its pad.
pub const GPIO_EVT_CH4_ANY_EDGE: EventId = EventId(21);
/// GPIO ETM event channel 5: any edge on its pad.
pub const GPIO_EVT_CH5_ANY_EDGE: EventId = EventId(22);
/// GPIO ETM event channel 6: any edge on its pad.
pub const GPIO_EVT_CH6_ANY_EDGE: EventId = EventId(23);
/// GPIO ETM event channel 7: any edge on its pad.
pub const GPIO_EVT_CH7_ANY_EDGE: EventId = EventId(24);

// --- TIMG alarm events (TRM v1.0 §18.3.5) ------------------------------------------------

/// TIMG0 timer 0: alarm (counter reached the alarm value).
pub const TG0_EVT_CNT_CMP_TIMER0: EventId = EventId(53);
/// TIMG0 timer 1: alarm (counter reached the alarm value).
pub const TG0_EVT_CNT_CMP_TIMER1: EventId = EventId(54);
/// TIMG1 timer 0: alarm (counter reached the alarm value).
pub const TG1_EVT_CNT_CMP_TIMER0: EventId = EventId(55);
/// TIMG1 timer 1: alarm (counter reached the alarm value).
pub const TG1_EVT_CNT_CMP_TIMER1: EventId = EventId(56);

// --- SYSTIMER comparator events (TRM v1.0 §17.5.3) ---------------------------------------

/// SYSTIMER comparator 0: alarm.
pub const SYSTIMER_EVT_CNT_CMP0: EventId = EventId(57);
/// SYSTIMER comparator 1: alarm.
pub const SYSTIMER_EVT_CNT_CMP1: EventId = EventId(58);
/// SYSTIMER comparator 2: alarm.
pub const SYSTIMER_EVT_CNT_CMP2: EventId = EventId(59);

// --- GPIO ETM tasks (TRM v1.0 §11.17) ----------------------------------------------------

/// GPIO ETM task channel 0: drive the bound pads high.
pub const GPIO_TASK_CH0_SET: TaskId = TaskId(1);
/// GPIO ETM task channel 1: drive the bound pads high.
pub const GPIO_TASK_CH1_SET: TaskId = TaskId(2);
/// GPIO ETM task channel 2: drive the bound pads high.
pub const GPIO_TASK_CH2_SET: TaskId = TaskId(3);
/// GPIO ETM task channel 3: drive the bound pads high.
pub const GPIO_TASK_CH3_SET: TaskId = TaskId(4);
/// GPIO ETM task channel 4: drive the bound pads high.
pub const GPIO_TASK_CH4_SET: TaskId = TaskId(5);
/// GPIO ETM task channel 5: drive the bound pads high.
pub const GPIO_TASK_CH5_SET: TaskId = TaskId(6);
/// GPIO ETM task channel 6: drive the bound pads high.
pub const GPIO_TASK_CH6_SET: TaskId = TaskId(7);
/// GPIO ETM task channel 7: drive the bound pads high.
pub const GPIO_TASK_CH7_SET: TaskId = TaskId(8);
/// GPIO ETM task channel 0: drive the bound pads low.
pub const GPIO_TASK_CH0_CLEAR: TaskId = TaskId(9);
/// GPIO ETM task channel 1: drive the bound pads low.
pub const GPIO_TASK_CH1_CLEAR: TaskId = TaskId(10);
/// GPIO ETM task channel 2: drive the bound pads low.
pub const GPIO_TASK_CH2_CLEAR: TaskId = TaskId(11);
/// GPIO ETM task channel 3: drive the bound pads low.
pub const GPIO_TASK_CH3_CLEAR: TaskId = TaskId(12);
/// GPIO ETM task channel 4: drive the bound pads low.
pub const GPIO_TASK_CH4_CLEAR: TaskId = TaskId(13);
/// GPIO ETM task channel 5: drive the bound pads low.
pub const GPIO_TASK_CH5_CLEAR: TaskId = TaskId(14);
/// GPIO ETM task channel 6: drive the bound pads low.
pub const GPIO_TASK_CH6_CLEAR: TaskId = TaskId(15);
/// GPIO ETM task channel 7: drive the bound pads low.
pub const GPIO_TASK_CH7_CLEAR: TaskId = TaskId(16);
/// GPIO ETM task channel 0: toggle the bound pads.
pub const GPIO_TASK_CH0_TOGGLE: TaskId = TaskId(17);
/// GPIO ETM task channel 1: toggle the bound pads.
pub const GPIO_TASK_CH1_TOGGLE: TaskId = TaskId(18);
/// GPIO ETM task channel 2: toggle the bound pads.
pub const GPIO_TASK_CH2_TOGGLE: TaskId = TaskId(19);
/// GPIO ETM task channel 3: toggle the bound pads.
pub const GPIO_TASK_CH3_TOGGLE: TaskId = TaskId(20);
/// GPIO ETM task channel 4: toggle the bound pads.
pub const GPIO_TASK_CH4_TOGGLE: TaskId = TaskId(21);
/// GPIO ETM task channel 5: toggle the bound pads.
pub const GPIO_TASK_CH5_TOGGLE: TaskId = TaskId(22);
/// GPIO ETM task channel 6: toggle the bound pads.
pub const GPIO_TASK_CH6_TOGGLE: TaskId = TaskId(23);
/// GPIO ETM task channel 7: toggle the bound pads.
pub const GPIO_TASK_CH7_TOGGLE: TaskId = TaskId(24);

// --- TIMG tasks (TRM v1.0 §18.3.5) -------------------------------------------------------

/// TIMG0 timer 0: start the counter (sets `EN`).
pub const TG0_TASK_CNT_START_TIMER0: TaskId = TaskId(93);
/// TIMG0 timer 0: enable the alarm (sets `ALARM_EN`).
pub const TG0_TASK_ALARM_START_TIMER0: TaskId = TaskId(94);
/// TIMG0 timer 0: stop the counter (clears `EN`).
pub const TG0_TASK_CNT_STOP_TIMER0: TaskId = TaskId(95);
/// TIMG0 timer 0: load the reload value into the counter.
pub const TG0_TASK_CNT_RELOAD_TIMER0: TaskId = TaskId(96);
/// TIMG0 timer 0: latch the counter into `LO`/`HI` (the capture).
pub const TG0_TASK_CNT_CAP_TIMER0: TaskId = TaskId(97);
/// TIMG0 timer 1: start the counter (sets `EN`).
pub const TG0_TASK_CNT_START_TIMER1: TaskId = TaskId(98);
/// TIMG0 timer 1: enable the alarm (sets `ALARM_EN`).
pub const TG0_TASK_ALARM_START_TIMER1: TaskId = TaskId(99);
/// TIMG0 timer 1: stop the counter (clears `EN`).
pub const TG0_TASK_CNT_STOP_TIMER1: TaskId = TaskId(100);
/// TIMG0 timer 1: load the reload value into the counter.
pub const TG0_TASK_CNT_RELOAD_TIMER1: TaskId = TaskId(101);
/// TIMG0 timer 1: latch the counter into `LO`/`HI` (the capture).
pub const TG0_TASK_CNT_CAP_TIMER1: TaskId = TaskId(102);
/// TIMG1 timer 0: start the counter (sets `EN`).
pub const TG1_TASK_CNT_START_TIMER0: TaskId = TaskId(103);
/// TIMG1 timer 0: enable the alarm (sets `ALARM_EN`).
pub const TG1_TASK_ALARM_START_TIMER0: TaskId = TaskId(104);
/// TIMG1 timer 0: stop the counter (clears `EN`).
pub const TG1_TASK_CNT_STOP_TIMER0: TaskId = TaskId(105);
/// TIMG1 timer 0: load the reload value into the counter.
pub const TG1_TASK_CNT_RELOAD_TIMER0: TaskId = TaskId(106);
/// TIMG1 timer 0: latch the counter into `LO`/`HI` (the capture).
pub const TG1_TASK_CNT_CAP_TIMER0: TaskId = TaskId(107);
/// TIMG1 timer 1: start the counter (sets `EN`).
pub const TG1_TASK_CNT_START_TIMER1: TaskId = TaskId(108);
/// TIMG1 timer 1: enable the alarm (sets `ALARM_EN`).
pub const TG1_TASK_ALARM_START_TIMER1: TaskId = TaskId(109);
/// TIMG1 timer 1: stop the counter (clears `EN`).
pub const TG1_TASK_CNT_STOP_TIMER1: TaskId = TaskId(110);
/// TIMG1 timer 1: load the reload value into the counter.
pub const TG1_TASK_CNT_RELOAD_TIMER1: TaskId = TaskId(111);
/// TIMG1 timer 1: latch the counter into `LO`/`HI` (the capture).
pub const TG1_TASK_CNT_CAP_TIMER1: TaskId = TaskId(112);

/// The event of GPIO ETM event channel `channel` (0..=7) for `edge`.
///
/// # Panics
///
/// If `channel` > 7 (at compile time in a `const` context).
pub const fn gpio_event(channel: u8, edge: Edge) -> EventId {
    assert!(channel < crate::GPIO_ETM_CHANNELS);
    let base = match edge {
        Edge::Rising => GPIO_EVT_CH0_RISE_EDGE,
        Edge::Falling => GPIO_EVT_CH0_FALL_EDGE,
        Edge::Any => GPIO_EVT_CH0_ANY_EDGE,
    };
    EventId(base.0 + channel)
}

/// The task of GPIO ETM task channel `channel` (0..=7) for `action`.
///
/// # Panics
///
/// If `channel` > 7 (at compile time in a `const` context).
pub const fn gpio_task(channel: u8, action: GpioAction) -> TaskId {
    assert!(channel < crate::GPIO_ETM_CHANNELS);
    let base = match action {
        GpioAction::Set => GPIO_TASK_CH0_SET,
        GpioAction::Clear => GPIO_TASK_CH0_CLEAR,
        GpioAction::Toggle => GPIO_TASK_CH0_TOGGLE,
    };
    TaskId(base.0 + channel)
}

/// The alarm event of a TIMG timer (`TIMER_LL_ETM_EVENT_TABLE`).
pub const fn timg_alarm_event(group: TimerGroup, timer: TimerIndex) -> EventId {
    EventId(TG0_EVT_CNT_CMP_TIMER0.0 + 2 * group as u8 + timer as u8)
}

/// A task of a TIMG timer (`TIMER_LL_ETM_TASK_TABLE`): five per timer, timer 0 then timer 1,
/// TIMG0 then TIMG1.
pub const fn timg_task(group: TimerGroup, timer: TimerIndex, task: TimerTask) -> TaskId {
    let offset = match task {
        TimerTask::Start => 0,
        TimerTask::AlarmStart => 1,
        TimerTask::Stop => 2,
        TimerTask::Reload => 3,
        TimerTask::Capture => 4,
    };
    TaskId(TG0_TASK_CNT_START_TIMER0.0 + 10 * group as u8 + 5 * timer as u8 + offset)
}

/// The alarm event of a SYSTIMER comparator.
pub const fn systimer_compare_event(comparator: Comparator) -> EventId {
    EventId(SYSTIMER_EVT_CNT_CMP0.0 + comparator as u8)
}

/// Where the trigger status of an event or task ID sits: register `k` of the
/// `SOC_ETM_EVT_STk` / `SOC_ETM_TASK_STk` series and the bit mask in it.
///
/// ID `n` is bit `(n - 1) % 32` of register `(n - 1) / 32`: ID 0 means "none" and has no status
/// bit. Checked against ESP-IDF's `soc/esp32p4/register/hw_ver3/soc/soc_etm_struct.h` (same
/// commit): `gpio_evt_ch0_rise_edge_st` (event 1) is `evt_st0` bit 0,
/// `tg1_evt_cnt_cmp_timer0_st` (event 55) `evt_st1` bit 22, `dma2d_evt_in_suc_eof_ch1_st`
/// (event 225) `evt_st7` bit 0, `tg1_task_cnt_cap_timer0_st` (task 107) `task_st3` bit 10.
#[cfg(any(target_arch = "riscv32", test))]
pub(crate) const fn status_slot(id: u8) -> (usize, u32) {
    assert!(id != 0);
    let i = (id - 1) as usize;
    (i / 32, 1 << (i % 32))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDGES: [Edge; 3] = [Edge::Rising, Edge::Falling, Edge::Any];
    const ACTIONS: [GpioAction; 3] = [GpioAction::Set, GpioAction::Clear, GpioAction::Toggle];
    const TASKS: [TimerTask; 5] = [
        TimerTask::Start,
        TimerTask::AlarmStart,
        TimerTask::Stop,
        TimerTask::Reload,
        TimerTask::Capture,
    ];

    #[test]
    fn gpio_events_match_the_named_ids() {
        let named = [
            [
                GPIO_EVT_CH0_RISE_EDGE,
                GPIO_EVT_CH1_RISE_EDGE,
                GPIO_EVT_CH2_RISE_EDGE,
                GPIO_EVT_CH3_RISE_EDGE,
                GPIO_EVT_CH4_RISE_EDGE,
                GPIO_EVT_CH5_RISE_EDGE,
                GPIO_EVT_CH6_RISE_EDGE,
                GPIO_EVT_CH7_RISE_EDGE,
            ],
            [
                GPIO_EVT_CH0_FALL_EDGE,
                GPIO_EVT_CH1_FALL_EDGE,
                GPIO_EVT_CH2_FALL_EDGE,
                GPIO_EVT_CH3_FALL_EDGE,
                GPIO_EVT_CH4_FALL_EDGE,
                GPIO_EVT_CH5_FALL_EDGE,
                GPIO_EVT_CH6_FALL_EDGE,
                GPIO_EVT_CH7_FALL_EDGE,
            ],
            [
                GPIO_EVT_CH0_ANY_EDGE,
                GPIO_EVT_CH1_ANY_EDGE,
                GPIO_EVT_CH2_ANY_EDGE,
                GPIO_EVT_CH3_ANY_EDGE,
                GPIO_EVT_CH4_ANY_EDGE,
                GPIO_EVT_CH5_ANY_EDGE,
                GPIO_EVT_CH6_ANY_EDGE,
                GPIO_EVT_CH7_ANY_EDGE,
            ],
        ];
        for (e, row) in EDGES.into_iter().zip(named) {
            for (ch, id) in row.into_iter().enumerate() {
                assert_eq!(gpio_event(ch as u8, e), id, "{e:?} channel {ch}");
            }
        }
        // ESP-IDF's macros assume one contiguous block of 24: rise, fall, any.
        assert_eq!(GPIO_EVT_CH0_RISE_EDGE.raw(), 1);
        assert_eq!(GPIO_EVT_CH7_ANY_EDGE.raw(), 24);
    }

    #[test]
    fn gpio_tasks_match_the_named_ids() {
        let named = [
            [
                GPIO_TASK_CH0_SET,
                GPIO_TASK_CH1_SET,
                GPIO_TASK_CH2_SET,
                GPIO_TASK_CH3_SET,
                GPIO_TASK_CH4_SET,
                GPIO_TASK_CH5_SET,
                GPIO_TASK_CH6_SET,
                GPIO_TASK_CH7_SET,
            ],
            [
                GPIO_TASK_CH0_CLEAR,
                GPIO_TASK_CH1_CLEAR,
                GPIO_TASK_CH2_CLEAR,
                GPIO_TASK_CH3_CLEAR,
                GPIO_TASK_CH4_CLEAR,
                GPIO_TASK_CH5_CLEAR,
                GPIO_TASK_CH6_CLEAR,
                GPIO_TASK_CH7_CLEAR,
            ],
            [
                GPIO_TASK_CH0_TOGGLE,
                GPIO_TASK_CH1_TOGGLE,
                GPIO_TASK_CH2_TOGGLE,
                GPIO_TASK_CH3_TOGGLE,
                GPIO_TASK_CH4_TOGGLE,
                GPIO_TASK_CH5_TOGGLE,
                GPIO_TASK_CH6_TOGGLE,
                GPIO_TASK_CH7_TOGGLE,
            ],
        ];
        for (a, row) in ACTIONS.into_iter().zip(named) {
            for (ch, id) in row.into_iter().enumerate() {
                assert_eq!(gpio_task(ch as u8, a), id, "{a:?} channel {ch}");
            }
        }
        assert_eq!(GPIO_TASK_CH0_SET.raw(), 1);
        assert_eq!(GPIO_TASK_CH7_TOGGLE.raw(), 24);
    }

    #[test]
    fn timg_ids_match_esp_idf_tables() {
        use TimerGroup::{Tg0, Tg1};
        use TimerIndex::{T0, T1};
        // TIMER_LL_ETM_EVENT_TABLE
        assert_eq!(timg_alarm_event(Tg0, T0), TG0_EVT_CNT_CMP_TIMER0);
        assert_eq!(timg_alarm_event(Tg0, T1), TG0_EVT_CNT_CMP_TIMER1);
        assert_eq!(timg_alarm_event(Tg1, T0), TG1_EVT_CNT_CMP_TIMER0);
        assert_eq!(timg_alarm_event(Tg1, T1), TG1_EVT_CNT_CMP_TIMER1);
        // TIMER_LL_ETM_TASK_TABLE, in the order of `TASKS`
        let named = [
            (
                Tg0,
                T0,
                [
                    TG0_TASK_CNT_START_TIMER0,
                    TG0_TASK_ALARM_START_TIMER0,
                    TG0_TASK_CNT_STOP_TIMER0,
                    TG0_TASK_CNT_RELOAD_TIMER0,
                    TG0_TASK_CNT_CAP_TIMER0,
                ],
            ),
            (
                Tg0,
                T1,
                [
                    TG0_TASK_CNT_START_TIMER1,
                    TG0_TASK_ALARM_START_TIMER1,
                    TG0_TASK_CNT_STOP_TIMER1,
                    TG0_TASK_CNT_RELOAD_TIMER1,
                    TG0_TASK_CNT_CAP_TIMER1,
                ],
            ),
            (
                Tg1,
                T0,
                [
                    TG1_TASK_CNT_START_TIMER0,
                    TG1_TASK_ALARM_START_TIMER0,
                    TG1_TASK_CNT_STOP_TIMER0,
                    TG1_TASK_CNT_RELOAD_TIMER0,
                    TG1_TASK_CNT_CAP_TIMER0,
                ],
            ),
            (
                Tg1,
                T1,
                [
                    TG1_TASK_CNT_START_TIMER1,
                    TG1_TASK_ALARM_START_TIMER1,
                    TG1_TASK_CNT_STOP_TIMER1,
                    TG1_TASK_CNT_RELOAD_TIMER1,
                    TG1_TASK_CNT_CAP_TIMER1,
                ],
            ),
        ];
        for (g, t, ids) in named {
            for (task, id) in TASKS.into_iter().zip(ids) {
                assert_eq!(timg_task(g, t, task), id, "{g:?} {t:?} {task:?}");
            }
        }
        // The TRM v1.0 Table 15.3-2 values for timer 0 of TIMG1.
        assert_eq!(TG1_TASK_CNT_START_TIMER0.raw(), 103);
        assert_eq!(TG1_TASK_CNT_CAP_TIMER0.raw(), 107);
    }

    #[test]
    fn systimer_ids_match() {
        assert_eq!(
            systimer_compare_event(Comparator::C0),
            SYSTIMER_EVT_CNT_CMP0
        );
        assert_eq!(
            systimer_compare_event(Comparator::C1),
            SYSTIMER_EVT_CNT_CMP1
        );
        assert_eq!(
            systimer_compare_event(Comparator::C2),
            SYSTIMER_EVT_CNT_CMP2
        );
    }

    #[test]
    fn status_slots_match_esp_idf_struct() {
        assert_eq!(status_slot(GPIO_EVT_CH0_RISE_EDGE.raw()), (0, 1));
        assert_eq!(status_slot(32), (0, 1 << 31));
        assert_eq!(status_slot(33), (1, 1));
        assert_eq!(status_slot(TG1_EVT_CNT_CMP_TIMER0.raw()), (1, 1 << 22));
        assert_eq!(status_slot(225), (7, 1));
        assert_eq!(status_slot(TG1_TASK_CNT_CAP_TIMER0.raw()), (3, 1 << 10));
        // The highest IDs in soc_etm_source.h (event 234, task 207) fit the 8 event and
        // 7 task status registers.
        assert!(status_slot(234).0 < 8);
        assert!(status_slot(207).0 < 7);
    }
}
