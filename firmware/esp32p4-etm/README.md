# esp32p4-etm

The ESP32-P4's Event Task Matrix (ETM) for timing measurements on the chip: SOC_ETM channels,
GPIO ETM events and tasks, a TIMG1 timer as capture timer, and a SYSTIMER comparator as an
event source. `no_std`, no heap; it depends only on the `esp32p4` 0.3 PAC (no esp-hal,
esp-rtos or `critical-section`). esp-hal 1.2.2 has no ETM support for the P4.

The IDs and the tick arithmetic build and test on the host (`cargo test`); everything that
touches a register is built for `target_arch = "riscv32"` only
(`cargo build --release --target riscv32imafc-unknown-none-elf`).

## What it covers

| Item | What | Registers |
|---|---|---|
| `ids` | Event and task IDs (`GPIO_EVT_CHn_*_EDGE`, `GPIO_TASK_CHn_*`, `TGn_EVT_CNT_CMP_TIMERx`, `TGn_TASK_*_TIMERx`, `SYSTIMER_EVT_CNT_CMPx`) and the functions computing them | — |
| `Etm::new` | SOC_ETM clocks on, reset pulsed (all channels cleared) | `HP_SYS_CLKRST`: `SOC_CLK_CTRL1.ETM_SYS_CLK_EN` (bit 24), `SOC_CLK_CTRL3.ETM_APB_CLK_EN` (bit 2), `HP_RST_EN1.RST_EN_ETM` (bit 31) |
| `Channel` (50) | `connect(event, task)`, `enable`, `disable`, `is_enabled` | `SOC_ETM_CHn_EVT_ID`, `_CHn_TASK_ID`, `CH_ENA_AD0/1` (`_SET`, `_CLR`) |
| `Etm::event_seen` / `task_seen` | Whether an event reached the ETM or a task left it, and the clears | `SOC_ETM_EVT_STk` / `_TASK_STk` (`_CLR`): ID n is bit (n − 1) % 32 of register (n − 1) / 32 |
| `GpioEvent` (8 channels) | Channel bound to a pad (0..=54) and an edge | `GPIO_EXT_ETM_EVENT_CHn_CFG`: `EVENT_SEL` (bits 0..=5), `EVENT_EN` (bit 7) |
| `GpioTask` (8 channels) | Pad under a task channel, for set, clear or toggle | `GPIO_EXT_ETM_TASK_P(y/4)_CFG`, byte y % 4: `EN` (bit 0), `SEL` (bits 1..=3) |
| `pad_input` | Pad input enable for a GPIO event; pulls, drive, function and filter kept | `IO_MUX_GPIOn_REG.FUN_IE` (bit 9) |
| `CaptureTimer` | TIMG1 timer 0 or 1, XTAL (40 MHz) or PLL_F80M (80 MHz), divider 2..=65536, up from 0, no auto-reload, no interrupt; `now`, `latched`, `set_alarm`, `enable_alarm`, `alarm_event`, `capture_task`, `task` | `HP_SYS_CLKRST`: `SOC_CLK_CTRL2.TIMERGRP1_APB_CLK_EN` (bit 22), `HP_RST_EN1.RST_EN_TIMERGRP1` (bit 7, released only), `PERI_CLK_CTRL21.TIMERGRP1_T0_SRC_SEL` (bits 20..=21) / `_T0_CLK_EN` (bit 22) or `_T1_SRC_SEL` (bits 23..=24) / `_T1_CLK_EN` (bit 25), `REF_CLK_CTRL2.REF_80M_CLK_EN` (bit 4, PLL_F80M only); TIMG1: `REGCLK.ETM_EN`, `TxCONFIG`, `TxLO/HI`, `TxUPDATE`, `TxALARMLO/HI`, `TxLOADLO/HI`, `TxLOAD`, `INT_ENA/CLR_TIMERS` |
| `SystimerCompare` | One comparator, target mode on unit 0, interrupt off until `listen`; `set_target`, `enable`, `disable`, `arm`, `event`, `listen`, `clear_interrupt` | `SYSTIMER_CONF.ETM_EN` (bit 1), `.TARGETx_WORK_EN` (bit 24 − x), `TARGETx_CONF`, `TARGETx_HI/LO`, `COMPx_LOAD`, `INT_ENA` |
| `systimer_now` | Unit 0's count, read as esp-hal's `Instant` does | `UNIT0_OP` (`UPDATE`, `VALUE_VALID`), `UNIT0_VALUE_HI/LO` |

Tick sizes: `CaptureTimer::tick_ps` = clock period × divider: 25 000 ps at PLL_F80M / 2,
50 000 ps at XTAL / 2. The SYSTIMER counts 16 MHz (62 500 ps) on average: XTAL / 2.5, ticks
alternating 2 and 3 crystal cycles (TRM v1.0 §17.4, Figure 17.5-1).

## Who owns what

- **TIMG0** is not touched: esp-rtos 0.4.0 runs on TIMG0 timer 0 in this firmware. TIMG1 is
  not reset (a reset would re-arm its watchdog's flash-boot protection, ESP-IDF
  `_timg_ll_reset_register`); `CaptureTimer::new` only releases the reset and writes every
  register of its timer.
- **SYSTIMER**: esp-hal's `Instant` reads unit 0, which is never reconfigured. esp-hal 1.2.2 and
  esp-rtos 0.4.0 use no comparator here (esp-rtos's alarm is TIMG0 timer 0; no firmware crate
  creates esp-hal's `SystemTimer`). Comparator 2 is the suggested one, as esp-hal's
  `SystemTimer` hands out `alarm0` first.
- **SOC_ETM**: nothing else uses it; `Etm::new` resets all 50 channels.
- The constructors are `unsafe`: they read-modify-write shared registers (`HP_SYS_CLKRST`,
  `SYSTIMER_CONF`, the GPIO ETM task registers, `IO_MUX`) without a lock. Call them where
  nothing else changes those registers at the same time on either core (at start-up). esp-hal
  changes `HP_SYS_CLKRST` inside its critical section when drivers are created or dropped.

## Sources

- ESP32-P4 TRM v1.0: §11.17 (GPIO ETM), chapter 15 (ETM: Tables 15.3-1 and 15.3-2 for the
  IDs, §15.3.4 status, §15.3.5 timing, §15.3.6 channel control), chapter 17 (SYSTIMER),
  chapter 18 (TIMG: §18.3.1 clock and divider, §18.3.2 latch, §18.3.3 alarm, §18.3.5 ETM).
- ESP-IDF master `c5e77756710dae3ffa794b3c55698470e3c7d686` (2026-11-30), fetched 2026-12-01:
  `soc/esp32p4/include/soc/soc_etm_source.h`, `soc/esp32p4/include/soc/clk_tree_defs.h`,
  `hal/esp32p4/include/hal/etm_ll.h`, `esp_hal_gpio/esp32p4/include/hal/gpio_etm_ll.h`,
  `esp_hal_timg/esp32p4/include/hal/timer_ll.h` and `timg_ll.h`,
  `esp_hal_systimer/esp32p4/include/hal/systimer_ll.h` and `systimer_hal.c`, the hw_ver3
  register structs (`soc_etm_struct.h`, `gpio_ext_struct.h`, `timer_group_struct.h`,
  `hp_sys_clkrst_reg.h`), and the drivers `esp_driver_gpio/src/gpio_etm.c`,
  `esp_driver_gptimer/src/gptimer.c`, `gptimer_common.c`, `esp_hw_support/etm/esp_etm.c`,
  `esp_hw_support/port/esp32p4/esp_clk_tree.c`.
- esp-hal 1.2.2 (`etm.rs`, `gpio/etm.rs`, `timer/timg.rs`, `timer/systimer.rs`, `time.rs`,
  `system.rs`), esp-metadata-generated 0.5.3 (P4 peripheral clocks), esp-rtos 0.4.0.
- The `esp32p4` 0.3.0 PAC for every field name and position.

## Not verified on the board

`poc-p4-stream` measured the PPS capture and the alarm → GPIO task → GPIO event round trip on
the Waveshare ESP32-P4-ETH (its README, "Measured: ETM and PPS"). `cam-p4` times pulses with two
GPIO events of one pad on TIMG1 timer 1, a rising edge to its reload task and a falling edge to
its capture task, alongside a capture on timer 0.
The points below rest on the TRM, ESP-IDF and the PAC, or have no measurement noted here:

- TIMG timer 1's ETM IDs (events 54 and 56, tasks 98..=102 and 108..=112): in
  `soc_etm_source.h`, ESP-IDF's timer tables and the TRM's status-register descriptions, but
  missing from the TRM v1.0 ID tables 15.3-1 and 15.3-2.
- That the GPIO ETM part of `GPIO_EXT` needs no clock enable. ESP-IDF's driver turns none
  on; the PAC's `GPIO_SD.CLOCK_GATE` (0x20, "sigma delta" registers), which esp-hal 1.2.2
  turns off at start-up, is a reserved word in ESP-IDF's hw_ver3 struct and is left alone.
- That a GPIO event sees the level of a pad driven by its own output (EMAC PPS through the
  GPIO matrix, or a GPIO ETM task), with the pad's input enabled, and the delay of that path.
- That the SYSTIMER's ETM event fires once per target, as its interrupt does, and that loading
  a target with the comparator disabled (as ESP-IDF does) takes effect: TRM v1.0 §17.7 asks
  for COMPx "at work" while it is configured.
- PLL_F80M at 80 MHz and locked to the crystal (reset divider; esp-hal 1.2.2 never changes
  it).
- The SYSTIMER tick alternation (2 and 3 crystal cycles): from TRM Figure 17.5-1.
