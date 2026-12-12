# cam-p4

The ESP32-P4 firmware of espion-cam. It boots into **bring-up mode**, the safe default mode
the product keeps: every pin in its safe state, an automatic self-test of the board, every
result logged over USB Serial/JTAG and shown on D1, then a status line every 5 s. Tracking mode
will start from here later.

Bring-up mode never raises `LED_EN` or `BST_EN`: the LEDs and the boost stay off. There is no
console input: the sequence runs on its own, and the checks that need a person (D1's colours,
the gravity axes, a tap, BOOT held, RESET, a power cycle) are confirmed by watching the board
and the log. The one exception is the `boost-test` build ([Boost test](#boost-test)), which
puts `BST_EN` under host control; `LED_EN` stays low there too.

## Flash and watch

From this directory, inside the dev shell:

```sh
cargo build --release
espflash flash --chip esp32p4 -p /dev/ttyACM0 target/riscv32imafc-unknown-none-elf/release/cam-p4
espflash monitor --chip esp32p4 -p /dev/ttyACM0 --non-interactive   # resets the chip
```

The firmware waits 2 s for a host to attach before its banner, so a monitor that resets the chip
sees the whole sequence. Only one program may hold the port at a time.

From the host, on the interface the board's Ethernet is on (`host/espion-bringup`):

```sh
cargo run -p espion-bringup --release -- find --iface enp6s0       # boards answering UDP echo
cargo run -p espion-bringup --release -- ramp --addr fe80::…%enp6s0 # highest clean echo rate
cargo run -p espion-bringup --release -- soak --addr fe80::…%enp6s0 --rate 40 --secs 30
ping -6 fe80::…%enp6s0
```

The board's link-local address comes from its MAC (`chip.mac` in the log).

## Log lines

- `CHECK <id> PASS|FAIL|SKIP|INFO <details> [covers <first-board checks>]`: one per check. INFO
  records a value without a verdict, or asks the person at the board to confirm something.
- `EVENT <id> <details>`: `pwr.src` (power source change), `imu.active` (tap or bump),
  `eth.link` (link up or down), `eth.echo` (end of an echo burst, with its rate), `cam`.
- `SUMMARY`: every check's verdict and the totals, `BOARD OK` or `BOARD FAILED`.
- `STATUS t=… pwr=USB|PoE ledk=…mV g=(x,y,z)mg link=… mdix=… pol=… rx= tx= err= echo= drop=
  rate= pps= last=…ppb failed=…`: every 5 s.

`covers` names the first-board checks of `docs/hardware/` the check answers, in whole or in
part: `board N` is the list in `docs/hardware/README.md`; `MCU`, `eth`, `IMU`, `camera`, `LED`
are the first-board checks of `mcu.md`, `ethernet.md`, `imu.md`, `camera.md`, `led.md`.

## Checks

In boot order.

| ID | Covers | What it does |
|---|---|---|
| `chip.rev` | MCU | Chip revision (v3.0 or later for PIE) and CPU clock |
| `chip.reset` | MCU 4, 5 | Reset reason (INFO) |
| `chip.mac` | – | MAC and IPv6 link-local address (INFO) |
| `chip.efuse` | MCU | None of FW-2's seven eFuses is burnt |
| `pwr.src` | board 3, 4 | `PWR_SRC`: PoE or USB (INFO); a falling edge later runs FW-7's power-down and logs `EVENT pwr.src` |
| `eth.phy_reset` | eth 5 | `PHY_RST_N` low 20 ms, released, 20 ms before MDIO; GPIO28 left unpulled (the CRS_DV strap) |
| `eth.mdio_id` | eth 4, board 21 | Bit-banged MDIO (needs no REF_CLK): the IP101G's ID at address 1, BMCR, BMSR |
| `chip.psram` | MCU | All 32 MiB of PSRAM, two patterns, through the cache |
| `adc.reference` | board 11 | ADC zero and top on the unconnected GPIO20 with its internal pull-down, then pull-up (INFO: characterises the ADC calibration) |
| `led.k_sense_idle` | board 11 | `LED_K_SENSE` with the boost off, against the ADC zero (INFO, see Findings) |
| `d1.cycle` | board 17, MCU 7 | D1 red, green, blue, white, 1 s each (INFO: confirm the colours) |
| `d1.rmt` | board 17 | Only when D1's RMT channel fails |
| `imu.recovery` | IMU 1 | FW-20: 9 SCL clocks and a STOP, then a soft reset |
| `imu.partid` | IMU 1, board 23 | MSA3S02 PARTID 0x13 at 0x62, 400 kHz, internal pulls off |
| `imu.int1` | IMU 3 | New-data pulses on GPIO51 at 125 Hz |
| `imu.gravity` | IMU 4 | \|g\| within 850–1150 mg (confirm the axes against the board's orientation) |
| `imu.tap` | IMU 3 | Active interrupt armed: each tap logs `EVENT imu.active` (INFO) |
| `eth.emac` | eth 4 | REF_CLK toggling on GPIO50 (checked first: the EMAC's DMA reset hangs without it), EMAC up, own DMA rings |
| `eth.link` | eth 1, board 21 | Link up, speed and duplex, BMSR/ANAR/ANLPAR |
| `eth.counters` | eth 2, board 21 | RX descriptor errors, missed frames, TX errors: after link-up and after each echo burst |
| `eth.mdix` | eth 1, board 21 | MDI or MDI-X and the polarity bit, page 16 register 18 (INFO) |
| `pps.capture` | MCU 8 | The EMAC's PPS out on GPIO32, back in on GPIO33, captured by TG1 through ETM: one capture a second, each 1 s apart within ±10 ppm |
| `cam.probe` | board 15, camera 2 | `CAM_EN` on (low), SCCB recovery, OV9281 chip ID at either address; SKIP without a module |
| `cam.capture` | board 14, camera 5 | 640×400 RAW8 binned, triggered by XVS from an RMT loop at 120 Hz, 10 s: frames against XVS edges, CSI host, bridge and DMA error counters |
| `cam.capture_full` | board 14, camera 5 | 1280×800 RAW8 free-running at 120 fps, 5 s, CSI at 2 × 800 Mbit/s: the same counters |
| `cam.strobe` | board 13, camera 4, LED 5 | STROBE during the free-running pass: one pulse per frame, width within ±50 µs of the exposure, period |
| `cam.off` | camera 3 | XVS low, sensor in standby, SCCB low, `CAM_EN` off (high) |

The Ethernet side stays up after the sequence: ICMPv6 echo, and UDP echo (RFC 862) on port 7
for `espion-bringup`.

## D1

| D1 | Meaning |
|---|---|
| red, green, blue, white, 1 s each | `d1.cycle` at boot |
| dim white | sequence running |
| dim green | every check passed, on PoE |
| dim amber | every check passed, on USB only |
| dim red | a check failed |
| a blue blink once a second | Ethernet link up |

## Boost test

`cargo build --release --features boost-test` adds a command service on UDP 5010
(`src/boost.rs`) that drives `BST_EN` for the boost's first-board checks with the LEDs off. It
suspends FW-6 on USB power alone, so it is never a product build. The boost stays off until a
command arrives, and goes off after 3 s without one, on `off`, and for good after a `PWR_SRC`
falling edge (the power-down routes the pad back to the GPIO, low, even while the RMT drives it).

- Below duty 1, `BST_EN` is a 50 kHz PWM from RMT channel 2 (800 ticks at 40 MHz), its one code
  word rewritten in place. A start from off begins at duty 0.15 (the idle level, no inrush) and
  ramps up one tick per 4 ms; lower duties are set at once.
- Duty 1 is the GPIO driven high, not an RMT code (Findings, boost).
- `start` is FW-8's start from shutdown: steady high at once, with `LED_K_SENSE` sampled every
  2 ms for 400 ms (`EVENT boost.start`).

Driven from the host with `espion-bringup boost`, with an FNIRSI FNB48S/FNB48P on the board's USB
input guarding the current (it turns the boost off at two samples in a row above the limit), and
with `--plot` a live page of `LED_K`, the expected `LED_K` and the input current:

```sh
tail -f /tmp/boost.cmd | espion-bringup boost --addr fe80::…%IF --plot 127.0.0.1:8766
echo "duty 0.25" >> /tmp/boost.cmd   # then duty 0.5 … 1.0, start, off, quit
```

The output bank holds 0.35 J at 32 V and bleeds through R65 + R66 alone (τ ≈ 350 s): it stays
charged for minutes after `off`.

## Findings on the first board (2026-12-12)

- **D1** takes its bytes in G, R, B order (confirmed by eye).
- **ADC:** with esp-hal 1.2.2's curve calibration at ATTEN3, the P4 v3.2 reads 30–71 mV at 0 V
  and 2.9–3.04 V at +3V3 (`adc.reference`, varying from run to run), outside the datasheet's
  ±15 mV. FW-7's and FW-22's thresholds need this offset or a fixed calibration
  (`docs/architecture.md`, gaps).
- **`LED_K_SENSE` with the boost off** reads 70–95 mV at the pin, not the ADC zero. A meter
  showed `LED_K_SENSE` about 8.5 mV above `LED_K` (about 45 mV): roughly 5 µA flow into the
  sense node from the P4 side, which the divider alone can't explain. Open for the LED round.
  With the module's STROBE pad not wired, `STATUS ledk` rose to 4.6 V-equivalent and decayed
  over tens of seconds after the camera test; with STROBE wired it stays near 0.6 V.
- **IMU:** +Z points out of the component side; scale about 998 mg/g; Z offset about −92 mg.
- **Ethernet:** link at 100 Mbit/s full duplex on the router. `eth.mdix` reads POLARITY
  reversed at 100 Mbit/s (FW-13's intended wiring). Highest clean UDP echo rate 60 Mbit/s
  (`ramp`), a 30 s soak at 60 Mbit/s with 0 lost and 0 corrupt; at 70 Mbit/s the board can't
  keep up: each datagram is copied four times and checksummed in software. Each `STATUS`
  line stalls the executor for a few ms (esp-println over USB Serial/JTAG), hence 64 RX
  descriptors.
- **Re-link:** after RESET the host's pings came back after 7.9 s, after a USB power cycle
  (about 5 s off) after 14.5 s. A 25 s soak at 40 Mbit/s with BOOT held: 0 lost, 0 corrupt.
- **PPS loop-back:** 0 ppb between TG1 and the PTP clock, both clocked from PLL_F80M.
- **Camera:** `CAM_EN` low powers the module, high turns it off (FW-17). With the XVS and
  STROBE pads wired, 1202 triggered frames for 1200 XVS edges, 603 free-running frames for 601
  expected at 1280×800 and 120 fps, CSI at 2 × 800 Mbit/s with 0 errors; STROBE 396–411 µs
  for a 391 µs exposure.
- **Board current** at VBUS 4.94 V (FNIRSI FNB48P, 100 samples/s): idle with the module off
  and Ethernet linked about 73 mA, module on and idle about 99 mA, 640×400 triggered about
  131 mA, 1280×800 at 120 fps about 165 mA. With η = 0.94 (TLV62569, SLVSDG1C p.1) that is
  about 37, 81 and 130 mA at +3V3 above the module-off level; the last includes the P4's CSI
  receiver, DMA and 123 MB/s of PSRAM writes, so it bounds the module's share from above.
- **Boost (USB power, LEDs off, 2026-12-12).** TP13 against duty × 32.57 V:

  | Duty | Expected | TP13 | Input at hold (baseline 72.6 mA) | Ramp peak |
  |---|---|---|---|---|
  | 0.15 | 4.89 V | 4.955 V | 72.9 mA | – |
  | 0.25 | 8.14 V | 8.19 V | 73.3 mA | 83 mA |
  | 0.50 | 16.29 V | 16.27 V | 74.0 mA | 99 mA |
  | 0.75 | 24.43 V | 24.36 V | 75.4 mA | 115 mA |
  | 0.90 | 29.31 V | 29.20 V | 78.5 mA | 127 mA |
  | 1.00 | 32.57 V | 32.4 V | 80.5 mA | (hard start) |

  - The hard start (steady high from shutdown, bank at 5.1 V) peaked at 924 mA from VBUS,
    124.5 mC above the baseline in 1.5 s, on a PC USB port with no brown-out.
  - A loop of one RMT code high in both halves did not hold the TPS61170 on: the input fell to
    the baseline and +32V bled down, most likely CTRL low (no scope). Hence duty 1 on the GPIO.
  - The string carries µA through R70 + R76 above ≈ 12 × 1.0–1.1 V: LED_K 3.66 V at 16.27 V,
    11.1 V at 24.36 V, 15.75 V at 29.20 V, 18.9 V at 32.4 V (meter).
  - `LED_K_SENSE` against the meter: at the pin, 0.333 V read 0.400 V, 1.009 V read 0.964 V and
    1.432 V read 1.261 V. That is an offset and a gain error both, as large as FW-22's band:
    FW-7 and FW-22 need a calibration of this input (one board so far: check it on the others).

## Not covered yet

- The LEDs: `LED_EN` stays low (the LED round). The boost on PoE (FW-6, FW-7's power-up wait and
  power-down), its stability on a scope (led.md check 4) and `LED_K_SENSE` following `LED_K`
  while the boost runs.
- PoE: power source switchover, the PSE modes (board 3, 4; eth 9).
- 10 Mbit/s, half duplex and the crossover cable; a link-down event; `eth.emac`'s FAIL path
  without REF_CLK.
- Camera check 2 (the module alone: DOVDD, SDA/SCL idle levels): skipped; the XVS divider's
  option is unconfirmed, although triggering works with the fitted one.

## Layout

- `src/main.rs`: the sequence, the summary and the status line.
- `src/board.rs`: the GPIO map and the safe state.
- `src/report.rs`: `check!`, `event!`, the summary.
- `src/chip.rs`, `src/power.rs`, `src/adc.rs`, `src/phy.rs`, `src/imu.rs`,
  `src/status_led.rs`, `src/camera.rs`, `src/pps.rs`, `src/net/`: one block of the board each.
- `src/boost.rs`: the `boost-test` build's command service on `BST_EN`.
- `dram_dma.x`: the internal-RAM range esp-hal's DMA buffer check accepts with the 128 KiB L2
  cache the bootloader sets; the Ethernet DMA rings live there.
