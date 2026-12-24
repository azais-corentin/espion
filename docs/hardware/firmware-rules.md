# Firmware rules for the espion-cam board

What `firmware/cam-p4` must do for this board to work as designed: the pin map, the boot
straps it must leave alone and the behaviour the hardware relies on. `firmware/cam-p4`'s pin
map is `src/board.rs`, which follows the [GPIO map](#gpio-map) below; its bring-up mode
checks the board against these rules ([README](../../firmware/cam-p4/README.md)). A GPIO move
on the board changes this file and the firmware together.

Sources: Espressif ESP32-P4 datasheet v0.7 (`esp32-p4_datasheet_en.pdf`, "P4 DS" below),
ESP32-P4 technical reference manual (preliminary, "TRM"), ESP32-P4 Hardware Design
Guidelines ("HDG"), the Waveshare ESP32-P4-Core module schematic (U6's Datasheet field) and
the part datasheets named in each rule. Block details: [mcu.md](mcu.md),
[imu.md](imu.md), [ethernet.md](ethernet.md), [camera.md](camera.md), [led.md](led.md),
[power.md](power.md).

## GPIO map

Every U6 module pin that carries a net. Direction is seen from the P4. Pulls: ↑ to +3V3, ↓ to
GND, on the board; "internal" is the P4 pad pull the firmware sets. All P4 I/O domains
(VDD_LP, VDD_IO_0, VDD_IO_4, VDD_IO_6) run from the module's ESP_3V3, which is +3V3, so every
signal below is a 3.3 V signal (P4 DS Table 2-1 pp.14–16; Waveshare module schematic p.1).

| GPIO | U6 pin | Net | Function / peripheral | Dir | Pull | Constraints |
|---|---|---|---|---|---|---|
| — | 1 | `ESP_EN` | CHIP_PU (chip enable, reset) | in | R33 ↑, C27 to GND (their time constant sets the power-up delay, [Straps](#esp32-p4)) | SW1 RESET pulls it low. Not a GPIO |
| GPIO2 | 4 | `PWR_SRC` | TPS2121 ST: high = PoE (IN1), low = USB (IN2) | in | R29 ↑; internal pull-up **off** | MTCK pad, internal pull-up on after reset (P4 DS Table 2-1 note 5). Input only, never driven: the node is the TPS2121's open-drain ST and also feeds the R75 switchover hysteresis. Select the GPIO function (IO MUX function 0 is JTAG) |
| GPIO3 | 5 | `IMU_SDA` | I²C controller A, SDA (accelerometer) | I/O, open drain | R74 ↑; internal off | MTDI pad: select the GPIO/matrix function. ≤ 400 kHz |
| GPIO4 | 6 | `IMU_SCL` | I²C controller A, SCL | out, open drain | R73 ↑; internal off | MTMS pad: select the GPIO/matrix function |
| GPIO7 | 9 | `XVS` | Camera frame trigger: set by a timer alarm through ETM | out | R40/R44 divider to GND: the camera sees V(GPIO7) × R44/(R40 + R44) | Load R40 + R44 |
| GPIO8 | 10 | `SCCB_SDA` | I²C controller B, SDA (camera SCCB) | I/O, open drain | R41 ↑; internal off | ≤ 400 kHz. Held low while the camera is off (FW-17) |
| GPIO9 | 11 | `SCCB_SCL` | I²C controller B, SCL | out, open drain | R42 ↑; internal off | Held low while the camera is off (FW-17) |
| GPIO10 | 12 | `CAM_EN` | Camera module PWDN (FFC pin 11) | out | R43 ↓ | Low = module on, high = off (FW-17). R43 keeps the module on through reset |
| GPIO11 | 13 | `LED_EN` | LED gate enable (U9 input) | out | R56 ↓ | Default low. TP11 |
| GPIO12 | 14 | `STROBE` | GPIO ETM event: STROBE edge capture | in | none (driven push-pull by U7) | Never an output: U7 drives the net, which also feeds the STROBE timeout (C33). TP9 |
| GPIO13 | 15 | `STATUS_LED` | RMT TX: D1 data (straight to DIN) | out | R26 ↓ at D1's DIN | Timing and byte order: FW-21 |
| GPIO22 | 18 | `PHY_RST_N` | IP101G RESET_N | out, push-pull | none on the board; the IP101G's internal 222 kΩ ↑ | Low = PHY in reset. Reset pulse before the EMAC starts (FW-11). TP1 |
| GPIO23 | 19 | `LED_K_SENSE` | ADC1 channel 7: LED sink drain (`LED_K`, Q1) | analog | R70 from `LED_K`, R76 to GND, C48 at the pin | V(`LED_K`) = V(pin) × (R70 + R76)/R76. Sampled late in each LED pulse (FW-22) |
| — | 28–33 | `CSI_D0_N`, `CSI_D0_P`, `CSI_CLK_P`, `CSI_CLK_N`, `CSI_D1_N`, `CSI_D1_P` | MIPI CSI-2 receiver, 2 lanes (dedicated pins) | in | — | Fixed lane order, no remapping or P/N swap in the P4 ([camera.md](camera.md#csi-2-link)) |
| GPIO24 | 37 | `USB_D_N` | USB Serial/JTAG D− (USB 1.1 FS PHY) | I/O | R32 series | Keep in USB function (FW-1) |
| GPIO25 | 38 | `USB_D_P` | USB Serial/JTAG D+ | I/O | R31 series; internal D+ pull-up | D+ pull-up stays on: the board has no VBUS sense (user decision 2026-11-11; accepted risk in [power.md](power.md#accepted-risks)) |
| GPIO28 | 40 | `RMII_CRS_DV` | EMAC RMII CRS_DV (IO MUX function 3) | in | none (straight from the PHY); internal **off** | Shares the IP101G FX_HEN strap: no internal pull while the PHY leaves reset (FW-11) |
| GPIO29 | 41 | `RMII_RXD0` | EMAC RMII RXD0 (function 3) | in | none (straight from the PHY) | |
| GPIO30 | 42 | `RMII_RXD1` | EMAC RMII RXD1 (function 3) | in | none (straight from the PHY) | |
| GPIO31 | 43 | `MDC` | EMAC MDC through the GPIO matrix | out | none | |
| GPIO32 | 44 | `PPS` | EMAC PTP PPS output (matrix signal `emac_ptp_pps_pad_out`) | out | none; R34 link to GPIO33, TP6 | Never select its EMAC function-3 RMII clock |
| GPIO33 | 45 | `PPS_IN` | GPIO ETM event: PPS edge capture | in | none | Input only: R34 ties it to GPIO32. Never select its EMAC function-3 TX_EN |
| GPIO34 | 46 | `RMII_TXD0` | EMAC RMII TXD0 (function 3) | out | none; no series resistor | Strap (JTAG source). No firmware pulls ([Straps](#straps)) |
| GPIO35 | 47 | `RMII_TXD1` | EMAC RMII TXD1 (function 3) | out | internal pull-up at reset, no board pull; no series resistor; R39 to SW2 BOOT | Boot strap. No firmware pulls. SW2 is not a runtime button (FW-3) |
| GPIO49 | 67 | `RMII_TX_EN` | EMAC RMII TX_EN (function 3) | out | none; no series resistor | |
| GPIO50 | 68 | `RMII_REF_CLK` | EMAC RMII clock input (`EMAC_CLK_EXT_IN`), 50 MHz from the PHY | in | none (R13 at the PHY) | Never an output |
| GPIO51 | 69 | `IMU_INT1` | GPIO interrupt from the accelerometer | in | none (sensor INT1 is push-pull); internal off | Active low by default |
| GPIO52 | 70 | `MDIO` | EMAC MDIO through the GPIO matrix | I/O | R14 ↑ | PHY address 1 |
| GPIO53 | 71 | `BST_EN` | TPS61170 CTRL: boost enable and output set point (PWM) | out | none on the board; the TPS61170's internal pull-down on CTRL (400–1600 kΩ, SLVS789D p.5) | Steady high to start, 50 kHz PWM in operation, low ≥ 2.5 ms to stop (FW-8) |
| — | 74 | `+3V3` | VBAT supply pin | power | | |
| — | 75, 76 | `+3V3` | ESP_3V3 supply pins | power | | |
| — | 20, 27, 34, 55, 73 | `GND` | Ground | | | |

Pins left unconnected on the board: 2/3 GPIO0/GPIO1 (the module's 32.768 kHz crystal),
7 GPIO5 (MTDO), 8 GPIO6, 16 GPIO20, 17 GPIO21 (no-connect flags since their signals were removed,
user decision 2026-11-11), 21–26 MIPI DSI, 35/36 USB 2.0 HS (USBD_N/P), 39 GPIO27, 48 GPIO36
(strap, pulled up on the module), 49/50 GPIO37/GPIO38 (straps, UART0), 51–54 ESP_LDO_VO1–VO4
(used inside the module), 56 GPIO26, 57–66 GPIO39–GPIO48 and 72 GPIO54.

Peripheral use: two HP I²C controllers (accelerometer on GPIO3/4, SCCB on GPIO8/9; P4 DS p.4),
three of the four RMT TX channels (XVS, STATUS_LED, the `BST_EN` PWM; TRM pp.1007–1008), two GPIO
ETM event channels (STROBE, PPS_IN; any GPIO 0–54 per channel, TRM p.1017), ADC1 channel 7
(P4 DS Table 2-7 pp.24–25), the EMAC in RMII mode on its IO MUX function-3 pins (P4 DS
Table 2-3 pp.21–22) with MDC/MDIO and PPS through the GPIO matrix (TRM p.1002, p.1007), and
USB Serial/JTAG on GPIO24/25 (P4 DS p.28 note 1).

## Straps

### ESP32-P4

The P4 samples GPIO34–GPIO38 at reset (P4 DS §3 p.36, Table 3-3 p.37; TRM Table 12.2-2
p.1220). Timing (P4 DS Table 3-2 p.37): the rails must be stable before CHIP_PU goes high
(t_SU ≥ 0 ms); CHIP_PU rises R33 × C27 × ln 4 after +3V3 (an RC delay, always above 0), which meets it. The
straps must then stay valid for t_H = 3 ms after CHIP_PU is high. GPIO35 is held by its internal
weak pull-up, enabled at reset (P4 DS Table 2-1 p.16), until the strap is read; after t_H the pin
is released as a regular IO (P4 DS §3 and Table 3-1 p.36). GPIO36 is held by the module's 10 kΩ
pull-up. After reset GPIO35 and the IP101G TXD1 input float until the EMAC drives them, as GPIO34
and TXD0 already do; that is harmless because TXEN has the PHY's internal pull-down (IP101G p.16).

| Strap | U6 pin / net | Board | Level at reset | Meaning |
|---|---|---|---|---|
| GPIO34 | 46 `RMII_TXD0` | no pull; the IP101G TXD0 input is high impedance | floating | JTAG source select, ignored while EFUSE_JTAG_SEL_ENABLE = 0 (the default; P4 DS Table 3-7 p.39) |
| GPIO35 | 47 `RMII_TXD1` | internal pull-up only (R38 removed, user decision 2026-11-11); the IP101G TXD1 input is high impedance with no pull (IP101G p.16); SW2 pulls it through R39 | 1; below VIL with SW2 held (formulas below) | 1 = SPI boot; 0 with GPIO36 = 1 = joint download boot (USB Serial/JTAG download included) |
| GPIO36 | 48, not connected | 10 kΩ ↑ on the module (Waveshare schematic p.1) | 1 | Makes GPIO35 = 0 a valid download combination |
| GPIO37, GPIO38 | 49, 50, not connected | none | floating | Don't care in SPI and joint download boot (TRM p.1220) |

SW2 released: GPIO35 sits at V(+3V3) − I_leak × R_pu, with R_pu the internal pull-up (45 kΩ
typical, the only figure given, P4 DS Table 5-4 p.90) and I_leak the P4 pad's input current
(IIH ≤ 50 nA, Table 5-4 p.89) plus the IP101G TXD1 input's leakage (not specified, IP101G p.57).
At the bottom of the +3V3 set-point range ([README](README.md#rails)) that must stay above
VIH = 0.75 × V(+3V3). SW2 held: R_pu pulls GPIO35 to V(+3V3) × R39 / (R39 + R_pu). At the top
of the set-point range that must stay below VIL = 0.25 × V(+3V3) at the bottom of the range
(P4 DS Table 5-4 p.89). After boot GPIO34/35 become RMII transmit outputs; they carry no
other load that could disturb the next reset.

### IP101G PHY

The PHY latches its straps when RESET_N rises (IP101G datasheet p.17, p.47 Table 4, p.53):
PHY address 1 (LED0/LED3 pins: R1, and LED3's internal pull-down), RMII mode (COL/RMII, R10),
LED mode 1 (CRS/LEDMOD, the PHY's internal pull-down) and twisted-pair mode (RXDV/CRS_DV/FX_HEN,
the PHY's internal pull-down). Only the last
one is shared with a P4 pin: GPIO28, joined straight to it, with no board strap resistor. A P4 pull-up
there can latch fibre mode, so GPIO28 keeps its internal pulls off (FW-11). Details:
[ethernet.md](ethernet.md#straps).

## Rules

### Boot, USB and eFuses

- **FW-1** Keep GPIO24/GPIO25 in their USB Serial/JTAG function and keep the CDC RTS/DTR reset
  recognition on, so the host can reset the board into download mode without buttons (TRM
  pp.3190–3191). USB Serial/JTAG is the only console, JTAG and flashing path: UART0
  (GPIO37/38) is not brought out.
- **FW-2** Never burn these eFuses (P4 DS p.28 note 1, pp.38–39):
  - EFUSE_USB_PHY_SEL: moves USB Serial/JTAG to GPIO26/27, which are unconnected.
  - EFUSE_DIS_USB_JTAG and EFUSE_JTAG_SEL_ENABLE: pad JTAG would take GPIO2–5 (PWR_SRC and the
    accelerometer bus), and the GPIO34 JTAG strap has no defined level.
  - The download-mode and USB-Serial-JTAG disables: the board has no UART0 to recover with.
  - EFUSE_0PXA_TIEH_SEL_0: selects 1.8 V VDDO_FLASH, but the module's flash runs at 3.3 V.
- **FW-3** GPIO34 and GPIO35 are boot straps shared with RMII TXD0/TXD1: no firmware pulls on
  them. SW2 BOOT is not a runtime button: while it is held, any reset (watchdog, brown-out,
  host RTS/DTR) enters download mode instead of running the firmware. While the firmware
  drives TXD1, SW2 only adds a load of V(TXD1)/R39 through R39, which the P4's
  output (20 mA default drive, P4 DS p.17 note 3) holds; whether Ethernet frames survive it
  is a first-board check ([mcu.md](mcu.md#first-board-checks)).
- **FW-4** Removed (user decision 2026-11-11, board simplification): the board no longer senses
  VBUS, so the USB Serial/JTAG D+ pull-up stays on ([power.md](power.md#usb-vbus)).

### Power source and LED supply

- **FW-5** `PWR_SRC` (GPIO2): input only, internal pull-up off, never driven. High = PoE (IN1),
  low = USB (IN2) (TI TPS2121 SLVSEA3F p.18). Driving it would fight the TPS2121's open-drain
  ST output and shift the switchover thresholds set by R75.
- **FW-6** LEDs stay off on USB power alone, by this rule and no hardware gate (user decision
  2026-10-31): `BST_EN` (GPIO53) and `LED_EN` (GPIO11) are low whenever `PWR_SRC` is low. Take
  the `PWR_SRC` falling edge (PoE lost) as an interrupt and run the PoE-loss power-down of FW-7 at
  once.
- **FW-7** LED supply sequence. This is the one place it is stated; [led.md](led.md) and
  [power.md](power.md) follow it. The boost input is `+5V` with no switch (user decision
  2026-11-11), so `BST_EN` and `LED_EN` are the only controls.
  - **Normal power-down** (any LED shutdown while on PoE): `LED_EN` low, then `BST_EN` low (PWM
    stopped, pin held low). `LED_EN` first stops the LED current pulses. The TPS61170 enters
    shutdown only after CTRL has been low for more than 2.5 ms (TI TPS61170 SLVS789D p.5 t_off,
    §8.3.5 p.10); a shorter low only lowers its feedback reference through the 180 µs t_REF
    filter (§8.4.2 p.11, p.5). +32V then falls to `+5V` minus D3's drop, not to 0 V.
  - **PoE-loss power-down** (on the `PWR_SRC` falling edge, the board now running on USB):
    `LED_EN` low, `BST_EN` low, back to back with no wait. With no switch on the boost input,
    `+5V` is VBUS after the switchover and does not collapse: USB carries the boost from the
    switchover until firmware drops `BST_EN`, plus the 180 µs t_REF filter that then lowers its
    reference (§8.4.2 p.11, p.5); the TPS61170 shuts down once CTRL has been low for t_off, more
    than 2.5 ms (p.5, §8.3.5 p.10). Accepted: `LED_EN` is already low, so no LED current flows
    ([power.md](power.md#accepted-risks), "PoE loss with USB attached").
  - **Power-up** (on PoE only, FW-6; low start, user decision 2026-12-23): with `LED_EN` low, start
    `BST_EN`'s PWM at the idle-level duty (FW-8) and raise it one tick per 4 ms until the
    `LED_K_SENSE` reading (channel 7, FW-10; with `LED_EN` low this is the between-pulse reading)
    gives V(`LED_K`) ≥ 3 V with the duty at D_min or above; then `LED_EN`, the strobe pulses and the
    headroom loop (FW-22).
    - **The rail follows the ramp:** +32V rises by one duty step per 4 ms, far slower than the boost
      can charge the bank ([led.md](led.md#recovery-and-start-up)), so there is no inrush and
      nothing to wait for at the top.
    - **3 V** is twice FW-22's sink-off threshold, so the first pulse can be judged, and less than
      V(`LED_K`) falls in a pulse (FW-22), so the first pulse finds the string short of voltage, not
      Q1 with too much.
    - **Bank still charged** (a warm start, or soon after a power-down): the reading may pass 3 V at
      once. The duty then starts at D_min and the first pulses drain the bank to where the loop
      left it or below.
    - **Fault:** still below 3 V at duty 1 means a dead boost or an open string; the two can't be
      told apart (accepted risk, [led.md](led.md#accepted-risks)). Keep `LED_EN` low, `BST_EN`
      low, and report.
- **FW-8** `BST_EN` (GPIO53, TPS61170 CTRL) is both the boost's enable and its output set point,
  in the TPS61170's PWM mode: V_FB = duty × 1.229 V (TI TPS61170 SLVS789D §8.4.2 p.11;
  [led.md](led.md#headroom-control)).
  - **Start:** from shutdown, start the PWM at the duty that targets the idle level (`+5V` minus
    D3's drop, duty 0.15), then ramp (FW-7). Within 1 ms of a start from shutdown, no low pulse
    ≥ 260 µs: that enters EasyScale mode, default feedback 200 mV (pp.10–11); the PWM's low phases
    are at most one 20 µs period. Before the boost runs, +32V only follows `+5V` through the
    inductor and diode, a few volts, far below the LED string's forward voltage. A steady-high
    start also works, but charges the bank at the switch current limit.
  - **Run:** a 50 kHz PWM, duty between D_min ([led.md](led.md#headroom-control)) and 1,
    set by the headroom loop (FW-22), with a step of one tick (0.13 % of the period: 800 ticks of
    a 40 MHz RMT clock, for example), which moves the output by
    Δduty × 1.229 V × (1 + R65/R66).
    Stay within 5–100 kHz: below 5 kHz the TPS61170 can mistake the PWM for EasyScale, above
    100 kHz its 40 ns on-time error grows (p.11). The low phases, at most (1 − D_min)/f, never
    reach the EasyScale or shutdown times. esp-hal 1.2.2 has an RMT driver for the P4 but no
    LEDC or MCPWM driver ([architecture](../architecture.md#esp-hal-support-and-gaps)): duties
    below 1 run on a third RMT TX channel in loop mode, duty 1 on the GPIO driven high: on the
    first board a one-code RMT loop high in both halves left the TPS61170 in shutdown
    (`firmware/cam-p4` README, findings). The loop's
    code puts the low phase first and keeps it ≥ 50 ns (2 ticks at 40 MHz): ending on a short low
    phase (≤ 400 ns seen, 500 ns ran), or with a low phase of one tick, the P4's RMT loop leaves
    the pad low for good, which shuts the boost down (`firmware/cam-p4` README, second board).
  - **Stop:** hold it low ≥ 2.5 ms (p.5).
- **FW-9** LED pulse ≤ 0.5 ms per frame at ≤ 120 fps (user decision 2026-10-31, exact answer:
  "≤ 0.5 ms at ≤ 120 fps (6 %)"). The STROBE hardware timeout (a window over all tolerances;
  the spread comes from U9's input threshold, [led.md](led.md#strobe-gating-and-timeout)) is only
  a backstop: it passes any pulse up to the low end of the window whole, and its upper end was
  accepted as a backstop only (user decision 2026-11-02; window widened by the X7R C33, user
  decision 2026-11-09). The firmware keeps the sensor's strobe width within 0.5 ms; this rule, not the
  timeout, is the limit. [led.md](led.md#strobe-gating-and-timeout)
  - **Expose longer than the pulse:** set STROBE's length by its own span (`Strobe::Pulse` or
    `Strobe::Within` in `firmware/ov9281`) and the exposure at least 3 lines longer. With less, the sensor holds STROBE
    12.4 µs past the exposure: the LEDs heat without lighting the picture, and pulses of one and two
    lines give no light in it (measured, `firmware/ov9281` README).
  - **Pulse-width fault:** time every STROBE pulse (FW-16). If a lit pulse is
    longer than the pulse cap plus 50 µs, drive `LED_EN` low before the next frame and report;
    raise it again only once the host turns the LEDs off and on. The 50 µs assumes STROBE's width
    matches the set pulse within 50 µs, which [led.md](led.md#first-board-checks) check 5
    measures. At full boost output a run of pulses at the upper end of the timeout window would
    overheat Q1 beyond its 150 °C junction limit ([led.md](led.md#q1-protection)).
  - **Pending (first-board measurement):** a firmware LED limit on PoE power. The PoE power
    budget was accepted to be measured on the first boards (user decision 2026-11-02: "Accept,
    measure on first boards"); if the measured PD input exceeds the IEEE 802.3af 12.95 W PD
    limit or J1's 720 mA per pair, the firmware gets a lower LED duty or pulse limit on PoE.
    No number yet. [power.md](power.md#poe-input)
- **FW-10** ADC1 (P4 DS Table 2-7 pp.24–25) at ATTEN3 (0–3300 mV effective range, ±15 mV total
  error after calibration, P4 DS Table 5-6 p.90), on one input:
  - `LED_K_SENSE` on channel 7 (GPIO23): V(`LED_K`) = V_ADC × (R70 + R76)/R76; between pulses the
    pin sees the +32V maximum through the same divider, which must stay inside the ATTEN3 range.
    The ADC's ±15 mV error scales by the divider ratio at `LED_K`, which matters at the low end of
    the headroom band. The pin's time constant is (R70 ∥ R76) × C48, so a sample settles within
    the 0.1 ms sampling delay of FW-22.
- **FW-24** `LED_EN` rises by hardware: the timer alarm that raises `XVS` raises it through ETM, and
  STROBE's falling edge drops it. Software arms each frame and never raises it itself, so a firmware that
  hangs leaves the LEDs dark, and a second STROBE pulse in a frame lights nothing. The PoE-loss power-down (FW-7)
  turns the ETM channel off as well as the pad.
- **FW-25** Chip temperature: at 52 °C on the P4's own sensor (user decision 2026-12-24), or when it can't be read, the
  LEDs go off until
  the host turns them off and on. The sensor is in U6, far from Q1 and the LEDs: it catches a board that is
  too warm as a whole, not an LED or Q1 that overheats; FW-9 and FW-22 cover those.
- **FW-22** Headroom loop: while the LEDs pulse, hold V(`LED_K`) at the end of each pulse in
  0.6–0.9 V by the `BST_EN` duty ([led.md](led.md#headroom-control); user decision 2026-11-03,
  design option 1b).
  - **Sample** `LED_K_SENSE` ≥ 0.1 ms after a lit pulse starts and within its last 0.05 ms,
    timed from the STROBE edge capture (FW-16) and the set exposure, and once more between
    pulses in the same frame, after the bank has recovered its droop and before the next pulse
    (the reference for the sink-off fault; recovery time in [led.md](led.md#recovery-and-start-up)).
    Skip dark (LED-off) frames. A reading taken outside its window is thrown away and the duty kept.
  - **Step** the duty after every lit pulse, as soon as it is sampled, so the boost has the rest of
    the frame. Below 0.6 V raise it by (0.75 V − V) over the nominal output step of one tick, at
    most 6 ticks: less than the band's width on any unit, so a step up can't jump over the band.
    Above 0.9 V lower it one tick: only the pulses pull +32V down, each by more than one tick, so
    the duty never runs ahead of the rail. Clamp to D_min … 1
    ([led.md](led.md#headroom-control)).
  - **Start** low (user decision 2026-12-23): FW-7's ramp leaves +32V below what the string needs at
    the pulse current, and the pulses raise it into the band. Until then the LEDs are dim and Q1
    is fully on; Q1 never sees more than the band. Keep the duty while the boost runs without
    pulses.
  - **Pulses under 0.15 ms** can't be judged (0.1 ms to settle, and the last 0.05 ms): hold the duty the loop last had V(`LED_K`) in the band
    at, and don't light any before it has settled once (user decision 2026-12-23). A shorter pulse
    needs slightly less voltage (less droop), and Q1's mean power stays under P_limit at this duty
    even at full scale. A string that warms or cools meanwhile is not followed: let the loop
    settle again on longer pulses. Between pulses the 1 V fault still applies.
  - **Fall back:** `LED_EN` low and report when there is no valid reading for 1 s or the ADC
    fails. Never pulse the LEDs at a fixed duty: the loop is a requirement, because Q1's
    junction reaches its maximum at full scale (user decision 2026-11-09,
    [led.md](led.md#q1-dissipation)).
  - **Faults:** an in-pulse reading less than 1.5 V below the same frame's between-pulse reading
    means the sink isn't conducting or the sample missed the pulse. Conducting, the string's
    forward voltage rises from its µA value to its pulse value (12 LEDs × VF at the pulse
    current; Amicc Fig. 3 p.4, VF is given only at 1 A, so the low end at the lowest pulse
    current is an inference), and the late reference adds the recovered droop. With the sink off
    both readings are the same node at the same +32V, equal within the ADC error (±15 mV each,
    scaled by (R70 + R76)/R76; the resistor ratio cancels). The 1.5 V sits between the two
    bounds; it is a first value, and first-board check 7 in
    [led.md](led.md#first-board-checks) measures both differences on a low-VF and a high-VF unit
    and sets it. An absolute test can't work: the pulse and off levels of different units
    overlap (string forward voltage range in led.md).
    After a few in a row, `LED_EN` low and report. Once FW-7's power-up wait has passed, a
    between-pulse reading below 1 V means an open string or a dead boost, which can't be told
    apart ([led.md](led.md#accepted-risks)): `LED_EN` low and report. Still below 0.6 V at duty 1
    for 8 pulses: the string needs more than full scale, report. Still above 0.9 V at D_min for 250
    pulses (more than the shortest pulses need to drain a fully charged bank): a shorted LED,
    report.
  - **Q1 power:** keep (V(`LED_K`) at the end + ½ × the worst droop over a pulse) × the maximum
    pulse current × LED duty ≤ P_limit (0.40 W, a chosen limit recalculated on 2026-11-09 for Q1's
    150 °C junction maximum, [led.md](led.md#q1-protection), which gives the droop and the
    current). It applies from the first pulse; in the band it must not trip on any unit in
    tolerance, reading error included. A loop stuck at full scale trips it on most units, well
    before Q1 overheats. Hold it as a mean: every frame earns P_limit × the frame period, at
    most one pulse at full scale, and a pulse that costs more than was earned is left out.

### Ethernet and PTP

- **FW-11** `PHY_RST_N` = GPIO22, push-pull. The board has no pull on it (R8 removed, user
  decision 2026-11-11): the IP101G leaves reset on its internal pull-up at power-up and runs
  through the P4 boot without a complete reset. Before using the PHY, drive `PHY_RST_N` low for
  ≥ 10 ms with the 25 MHz crystal running, release it (drive it high and keep driving it) and
  wait ≥ 10 ms, or until REF_CLK runs, before installing the EMAC driver or any MDC/MDIO access:
  the PHY supplies the EMAC's only RMII clock (50M_CLKO, high impedance in reset), its clock
  output is ready only up to 10 ms after the release (Tclk_MII_rdy max, IP101G Table 15 p.59; the
  2.5 ms of p.18 is when the chip can operate, not when the clock is ready), and the MAC needs that
  clock stable during any MAC/PHY access. Do this on every start, also after a reset of the P4
  alone, which doesn't reset the PHY. The PHY driver must not reset the PHY again once the MAC is
  up (in ESP-IDF terms `phy_config.reset_gpio_num = -1`). A later reset pulse is low ≥ 10 ms with
  the 25 MHz crystal running, then ≥ 10 ms before use. No internal pull on GPIO28 (CRS_DV /
  FX_HEN strap) from before RESET_N rises until ≥ 2.63 ms after it, the strap hold time Tlat_h
  (IP101G datasheet p.16, p.17, p.18, p.54, Table 15 p.59; ESP-IDF ESP32-P4 Ethernet guide, read
  2026-11-01).
- **FW-12** EMAC RMII on IO MUX function 3: CRS_DV GPIO28, RXD0 GPIO29, RXD1 GPIO30, TXD0
  GPIO34, TXD1 GPIO35, TX_EN GPIO49. The RMII clock is an input on GPIO50
  (`EMAC_CLK_EXT_IN`) from the PHY's 50 MHz output; never select GPIO32/GPIO44 as the clock
  or GPIO33 as TX_EN. MDC on GPIO31 and MDIO on GPIO52 through the GPIO matrix; the PHY is at
  MDIO address 1 (P4 DS Table 2-3 pp.21–22; TRM p.1002). MDC ≤ 3.33 MHz: period ≥ 300 ns,
  high and low ≥ 150 ns (IP101G datasheet Table 20 p.62).
- **FW-13** Never disable the IP101G's auto-MDI/MDIX: never set page 16 register 16 bit 11
  (AUTO_MDIX_DIS). The board's MDI pairs are swapped at the jack, which makes the straight (MDI)
  wiring the PHY's MDI-X channel. If auto-MDIX ever has to be off, set page 16 register 30 bit 3
  (FORCE_MDIX) = 1 (IP101G datasheet p.25, p.29, §5.1.6 p.46). Both pairs are also P/N-inverted
  between U1 and J1 on purpose (user decision 2026-11-04; kept for the B.Cu route of 2026-11-16, no
  swap vias):
  the read-only POLARITY status bit, page 16 register 18 bit 8 (p.27), may read reversed (1) on
  the receive pair, at least at 10 Mbit/s. That is the board's wiring, not a fault: never raise an
  error, retry or reset the PHY on it. [ethernet.md](ethernet.md#magjack-and-mdi)
- **FW-14** PPS: route `emac_ptp_pps_pad_out` to GPIO32 (TRM p.1007). GPIO33 (`PPS_IN`, tied to
  GPIO32 by R34) is an input only and is captured with a GPIO ETM event channel (TRM
  p.1017); as an output it would fight GPIO32 through R34.

### Camera

- **FW-15** `XVS` = GPIO7, a GPIO output that the capture timer's alarm sets through ETM, so the edge
  is on the counter that captures the PPS (user decision 2026-12-24, instead of an RMT edge
  schedule; [timing.md](../timing.md#3-frame-trigger-p4--ov9281-xvs)). Only the boot check's loop comes from the RMT. The camera sees
  V(GPIO7) × R44/(R40 + R44) through the divider; the camera module's I/O level is not known yet
  ([camera.md](camera.md#xvs-level-options)). Keep `XVS` low whenever
  `CAM_EN` is in its off state (the module's 3.3 V input is `+3V3` itself, up whenever the firmware runs): the OV9281 allows its I/O at most
  1 V above its I/O supply (OV9281 datasheet v1.1 Table 8-1), and nothing on the board gates
  `XVS` by `CAM_EN`. Start triggers only after an SCCB ACK.
- **FW-16** `STROBE` = GPIO12: input, timed by hardware through ETM. Its rising edge
  (`GPIO_EVT_CHn_RISE_EDGE`) reloads a TIMG timer with 0 and its falling edge (`_FALL_EDGE`)
  captures it, so the timer's latch holds the last pulse's width (FW-9) to one tick, whatever the
  interrupt latency. (At boot. In normal operation the `XVS` alarm reloads the timer instead, and the width is
  the falling edge's time less the latency from `XVS` to `STROBE`, taken from the rising edge of an unlit
  frame. The sensor pulses `STROBE` again a readout later: a count is of this frame only if it is less than the
  time since the trigger, read after the latch.) The GPIO interrupt counts the pulses at their end, which also works for a
  pulse shorter than its latency; its time at the rising edge is enough for FW-22's sample. Never configure it as an output (U7 drives it).
- **FW-17** SCCB on GPIO8 (SDA) / GPIO9 (SCL), ≤ 400 kHz, with the bus recovery of FW-20 at
  init. `CAM_EN` = GPIO10: **low powers the module, high turns it off** (pin 11 is an
  active-high power-down). Measured on the first module (2026-12-12, user decision: the usual
  behaviour of these modules): the sensor answers SCCB with `CAM_EN` low, and the board's
  supply current drops when it goes high. R43 holds it low, so the module is on from reset
  until the firmware drives the pin.
  - At boot, drive GPIO8 and GPIO9 low while the module is still on, then `CAM_EN` high: the
    module stays off until the firmware needs it.
  - Keep GPIO8 and GPIO9 low whenever `CAM_EN` is high: R41/R42 would otherwise hold both
    lines at +3V3 against an unpowered I/O ring, above the OV9281's DOVDD + 1 V limit
    (OV9281 datasheet v1.1 Table 8-1; [camera.md](camera.md#sccb)). To power it, set `CAM_EN`
    low, wait for the sensor's power-up, then release SCL first, then SDA (a STOP). To turn it
    off, drive SCCB and `XVS` low first, then `CAM_EN` high.
- **FW-18** The ESP32-P4-Core powers its MIPI PHY from `ESP_LDO_VO3`, which is 0 V by default:
  the CSI driver sets it to 2.5 V before starting the CSI host
  ([architecture](../architecture.md)).

### Accelerometer

- **FW-19** MSA3S02 on GPIO3 (SDA) / GPIO4 (SCL), 7-bit address 0x62, ≤ 400 kHz, internal pulls
  off (R73/R74 on the board). `IMU_INT1` = GPIO51: push-pull, active low,
  non-latched after reset (registers 0x20 = 0x00, 0x21 = 0x00; MSA3S02 datasheet V1.0 p.24).
  Register 0x01 (PARTID) reads 0x13 (p.19). It replaced the LSM6DS3: no gyroscope, a
  different address and register map. [imu.md](imu.md)
- **FW-20** Bus recovery at init, on both I²C buses: clock SCL 9 times with SDA released, send
  a STOP, then soft-reset the MSA3S02 (register 0x00, MSA3S02 p.20). Both SCL lines are P4
  outputs. The accelerometer has no reset pin and no power switch. The camera's PWDN
  (`CAM_EN`, GPIO10) is a camera reset when the SCCB bus clear isn't enough: lines low,
  `CAM_EN` high, then powered again as FW-17 describes.

### Status LED

- **FW-21** `STATUS_LED` = GPIO13 on an RMT TX channel, driving D1's DIN (Yongyu
  YY-0807BRGK26) directly. One LED, no chain (DOUT open). From its datasheet A.0:
  - Bit times (p.6): T0H 0.3 µs, T1H 0.6 µs, T0L 0.6 µs, T1L 0.3 µs, each ± 0.05 µs; reset
    (latch) low ≥ 80 µs.
  - The datasheet contradicts itself on speed: its switching table gives 800 kHz typical,
    1100 kHz maximum (p.5), while the nominal bit times above make 0.90 µs per bit
    (1.11 MHz). Use T0H 0.325 / T0L 0.625 µs and T1H 0.625 / T1L 0.325 µs: 0.95 µs per bit
    (1.053 MHz ≤ 1100 kHz), each time 25 ns inside its ± 0.05 µs window. The RMT resolution
    must represent these exactly (25 ns ticks, e.g. a 40 MHz RMT clock). Scope DIN on the
    first board and check all three colours latch correctly.
  - 24 bits per LED, MSB first, in the order **G, R, B** (p.7: "按照 GRB 的顺序发送数据"),
    although the part name and page headers say "BRG". Confirm the order on the first board
    (send pure red, then pure green, then pure blue) and correct this rule if it differs.
  - The LED is off after power-up (p.2) and each channel sinks a fixed 5 mA (p.4); colour
    and brightness are set by the PWM values only.

### Flash

- **FW-23** No flash erase or write while the LEDs or the boost may be on. Each one masks interrupts,
  for up to 40 ms per sector, and the PoE-loss power-down (FW-7) is an interrupt. `LED_EN` low, then
  `BST_EN` low before the first one, and both stay off until the next restart. A single write with
  both already off (confirming an update) needs no lock-out, as long as nothing can turn them on
  during it. The camera and core 1 stop before the first erase too, until the restart: the flash
  driver parks core 1 for each one, and parked in the middle of its work it could hold the cache
  lock.

## GPIO changes in this revision

Moved against the schematic this revision started from, all to make routing possible on the
4-layer board with U6 on the bottom. Every new pin was checked against the P4 datasheet v0.7
(Table 2-1 pp.14–16 I/O domain and reset state, Table 2-7 pp.24–25 analog functions,
§2.3.4 p.26 and §2.3.5 p.27 JTAG GPIO2–5, §3 p.36 straps GPIO34–38, p.28 note 1 USB
GPIO24–27): none of them is a strap, JTAG or USB pin.

| Signal | Was | Now | Reason |
|---|---|---|---|
| `PHY_RST_N` | GPIO51 (U6.69) | GPIO22 (U6.18) | From GPIO51 its only route crossed U6's top pin row in the F.Cu gap the LED sink gate (`SINK_G`) needs. U6.18 is reached by a via from F.Cu inside the LED ring, where `PHY_RST_N` runs. GPIO22 has no pull at reset, so it doesn't disturb the PHY's reset (FW-11) |
| `XVS` | GPIO11 (U6.13) | GPIO7 (U6.9) | Swapped with `LED_EN`. U6's west column can only leave west in a narrow column or, from pins 13–16, east into the pocket under U6. `XVS` takes the lower pin and leaves west to its long route to the camera |
| `LED_EN` | GPIO7 (U6.9) | GPIO11 (U6.13) | Its parts (U9, R56, TP11) sit in an F.Cu island reachable only through the pocket under U6, which U6.13 reaches. Both pins are plain VDD_LP GPIOs; RMT works through the GPIO matrix on either |
| `IMU_INT1` | GPIO54 (U6.72) | GPIO51 (U6.69) | U6.72 could not reach U12 pin 5 (the `BST_EN` and +32V copper close it off). GPIO51 was freed by the `PHY_RST_N` move: same I/O domain (VDD_IO_6), same reset state, fine for a digital interrupt |

`VLED_SENSE`, `LED_PWR_EN` and `VBUS_SENSE` also moved in this revision; they were later removed
with their parts (user decision 2026-11-11, board simplification), which leaves GPIO21, GPIO20 and
GPIO6 unconnected.

Not GPIO moves, but firmware-visible part changes in the same revision: the accelerometer is
now the MSA3S02 (FW-19), the status LED the YY-0807BRGK26 (FW-21), GPIO23 reads the LED
sink's drain (`LED_K_SENSE`) instead of an NTC, and `BST_EN` carries a PWM (FW-8, FW-22).
