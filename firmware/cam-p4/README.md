# cam-p4

The ESP32-P4 firmware of espion-cam. It boots into **bring-up mode**, the safe default mode
the product keeps: every pin in its safe state, an automatic self-test of the board, every
result logged over Ethernet and USB Serial/JTAG and shown on D1, then a status line every 5 s. Then it
serves the [camera stream](#camera-stream): blobs and live pictures, every board's frames taken at
the same instant ([Synchronisation](#synchronisation)), lit by the [IR LEDs](#ir-leds) when a host asks for them.

Without a host the LEDs and the boost stay off. The self-test lets go of
`BST_EN` once, for about 4 ms, to check that nothing else raises it (`led.bst_en_float`). There is no
console input: the sequence runs on its own, and the checks that need a person (D1's colours,
the gravity axes, a tap, BOOT held, RESET, a power cycle) are confirmed by watching the board
and the log. The exceptions are two test builds, never product builds: `boost-test`
([Boost test](#boost-test)) puts `BST_EN` under host control with `LED_EN` low, and `led-test`
([LED test](#led-test)) adds counted LED pulses.

## Developing over Ethernet

With only the PoE cable in, from this directory, inside the dev shell:

```sh
cargo run --release -- --board 78:74     # build, update the board, follow its log
cargo run --release -- --board all       # the same on every board at once
```

78:74 is the end of a board's MAC. Without `--board`, `ESPION_BOARDS` decides (set it in the
untracked `.envrc.local`: `all`, or MAC endings), else the only board found. An update takes about
7 s. Test builds go the same way: `cargo run --release --features boost-test -- --board 78:74`.

The other commands (`logs`, `status`, `reboot`, `level`, `crash` …) are
[espion-bringup](../../host/espion-bringup/README.md#boards-over-ethernet)'s.

### First flash, over USB

```sh
tools/flash-usb.sh /dev/serial/by-id/usb-Espressif…   # once per board
espflash monitor --chip esp32p4 -p /dev/ttyACM0 --non-interactive   # resets the chip
```

The script also flashes our [bootloader](../bootloader/README.md) and `partitions.csv`, which updates
need. **Don't use a plain `espflash flash`:** it puts espflash's bootloader back, which never rolls
back; `ota.layout` then fails and the board refuses updates until the script has run again.

USB is needed again for a new bootloader or partition table, for JTAG, and for the cases under
[What it doesn't cover](#what-it-doesnt-cover). Only one program may hold the port at a time. Lines
wait in RAM for a monitor that opens the port late, up to 32 KB of them.

### How an update stays safe

The flash holds two images (`espion-ota`). An update writes the slot that is not running, reads it
back, compares its SHA-256, and only then selects it. The new image runs **on trial**: the previous one
comes back unless the host reaches the new one and confirms it. Failed self-test checks are reported,
but don't make it go back (user decision 2026-12-23).

| What goes wrong on trial | What brings the previous image back |
|---|---|
| Panic or CPU exception | The report is saved, then a restart |
| Hang, interrupts left masked | The RTC watchdog, after 5 s |
| No network, no management service, the host gone | A restart 60 s after boot |
| It doesn't accept the board's bootloader or partition table | The host gives it up, or no host confirms it: a restart 60 s after boot |
| RESET, power lost | The next start |
| Damaged image | The bootloader skips it |

A confirmed image that crashes five times in a row, each time within 60 s of its boot, gives way to the
previous one too. An image on trial refuses updates: the other slot is then the only good one.

The LEDs and the boost go off when an update begins and stay off until the restart (FW-23).

One host at a time updates a board. A second one, on the same computer too, waits until the first is
done or has sent nothing for 10 s.

### What it doesn't cover

- A confirmed image that later loses its network without crashing: USB.
- A hang inside `esp_hal::init`, before the watchdog runs: unplug PoE (and USB) once.
- Anyone on the link can update a board, read its memory and restart it.

### Crash reports

A panic saves its message, registers, 8 KB of stack and the last 4 KB of log in LP RAM; a watchdog
restart leaves the log only. They survive a restart, not a power cut. `espion-bringup` prints them as
source lines, after a rollback or with `crash`; it keeps the ELF file of every image it sent for that.

Test images that fail on purpose: build with `CAM_P4_FAULT=panic`, `hang`, `mute`, `late-panic` or
`wrong-table` (`src/fault.rs`).

### Rules for the code

- Logging must not wake a task: esp-rtos logs from inside its scheduler (`src/logs.rs`).
- The executor may not be blocked for 5 s.
- The management service has to stay in every build. An image without it is never confirmed.

## Camera stream

UDP 5009, the camera stream of `espion-proto` ([docs/protocol.md](../../docs/protocol.md#camera-stream)),
for `espion-viewer` and `espion-server`:

```sh
cargo run -p espion-viewer --release      # from the repository root: every board found, live
```

- The port opens once the self-test is over and the image is confirmed. The camera and core 1 start
  with the first host that asks; a board nobody watches stays in bring-up mode's quiet state.
- Core 1 detects the blobs on the camera's strips (`espion-core1`); the hardware encoder makes the JPEG
  pictures. Only modes the detector can take in strips are accepted, the others refused as `Receiver`.
- The pictures keep to the bandwidth the host sets (`max_kbps`).
- An update, or going back to the previous image, stops the camera and core 1 until the restart; a refused
  request does not.
- A camera that doesn't answer is tried again every second, and one that fails to start five times in a row is
  turned off and on (FW-20).
- The host turns the [IR LEDs](#ir-leds) on and off; they are off at the start.
- Not there yet: gravity (`State::imu`).
- Not in the `boost-test` and `led-test` builds, where the LED test owns the camera.

## Synchronisation

How it works and what it reaches: [docs/timing.md](../../docs/timing.md). Not in the `boost-test` and
`led-test` builds.

- `src/sync/port.rs`: PTP between the boards. They elect the one with the lowest MAC; a board that
  starts takes the others' time before it may be elected. No host is needed.
- `cam_logic::steering` ([firmware/cam-logic](../cam-logic/README.md)): the controller that steers the PTP
  clock.
- `cam_logic::servo`: the PTP clock's PPS, captured by TG1 timer 0, ties that timer to the PTP time.
- `src/sync/trigger.rs`: that timer's alarm raises XVS through ETM at the start of every 1/120 s of
  PTP time. A 120 Hz mode is triggered if its readout takes 3.4 ms or more (a shorter window's second STROBE pulse comes too
  soon to be told apart); in any other the sensor runs free, and its frames carry no `sync`.
- A board is locked 5 s after its start when others run, within 20 s when all start at once.

The status line shows it: `ptp=` (state; `/joining` until the board may be elected, `/unsettled` until it has
the common time), `gm=` (the leading board), `offset=` and `delay=` to it, `freq=`, `steps=`, `dropped=`
(samples that can't be right, not used), `servo=`, `edge_err=` (the PPS against its forecast), `xvs=`
(frames triggered), `left_out=` (frames missed because software was late), `latency=` (XVS to the exposure).

## IR LEDs

`src/leds.rs`, not in the `boost-test` and `led-test` builds. `espion-server` and `espion-viewer` turn them
on; they are infrared, so nothing is seen with the naked eye. Don't look into the ring from close by.

- **With the frames:** each pulse starts with the exposure and ends 4 lines before it, 0.5 ms at most. The
  automatic exposure stays at 0.15 ms of light or more, the shortest pulse whose current can be regulated.
- **Gated by hardware:** the alarm that raises XVS raises `LED_EN`, STROBE's falling edge drops it. The
  firmware arms every frame; one that hangs leaves the LEDs dark.
- **One frame in 120 stays dark**, the same on every board: it shows what isn't a marker.
- **Off by themselves:** 3 s after the last host's request, when PoE is lost (until the restart), on USB power,
  before a flash write, and in a mode that isn't triggered.
- **Stopped until the host turns them off and on:** when the chip reaches 52 °C or its temperature can't be read (`CHIP_MAX_MC`; user decision
  2026-12-24), or at a fault (`EVENT leds` names it). The chip's sensor says nothing about the LEDs or Q1 themselves.

`EVENT leds` logs every change. The status line shows `leds=` (state), `duty=` (the boost's), `in=` and
`between=` (`LED_K` at the end of the last pulse and between pulses), `pulses=`, `unread=` (pulses whose
reading came outside its window, thrown away), `left_out=` (pulses skipped for Q1's power), `pulse=` (set)
and `widest=` (measured).

## Ethernet checks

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
- `EVENT <id> <details>`: `pwr.src` (power source change), `leds` ([IR LEDs](#ir-leds)), `imu.active` (tap or bump),
  `eth.link` (link up or down), `eth.echo` (end of an echo burst, with its rate), `cam`,
  `chip.crash` (the previous run ended in a crash).
- `SUMMARY`: every check's verdict and the totals, `BOARD OK` or `BOARD FAILED`.
- `STATUS t=… pwr=USB|PoE chip=…C ledk=…mV g=(x,y,z)mg leds=… link=… mdix=… pol=… rx= tx= err= echo= drop=
  rate= ptp=… servo=… failed=…`: every 5 s ([Synchronisation](#synchronisation) has the fields from `ptp=` on;
  the `boost-test` build has `pps= last=…ppb` there).

`covers` names the first-board checks of `docs/hardware/` the check answers, in whole or in
part: `board N` is the list in `docs/hardware/README.md`; `MCU`, `eth`, `IMU`, `camera`, `LED`
are the first-board checks of `mcu.md`, `ethernet.md`, `imu.md`, `camera.md`, `led.md`.

## Checks

The boot checks take about 0.6 s: they confirm that a known board still works, so each runs
briefly, side by side where it can. The Ethernet link takes about 2.5 s to negotiate; its checks
come after, and the summary is then printed again.

| ID | Covers | What it does |
|---|---|---|
| `ota.layout` | – | Bootloader and partition table are the ones updates need, and the slot found running holds this very image |
| `chip.rev` | MCU | Chip revision (v3.0 or later for PIE) and CPU clock |
| `chip.reset` | MCU 4, 5 | Reset reason (INFO) |
| `chip.mac` | – | MAC and IPv6 link-local address (INFO) |
| `chip.efuse` | MCU | None of FW-2's seven eFuses is burnt |
| `chip.temp` | – | The chip's own temperature sensor (`src/temp.rs`): range set, a plausible reading. It is the die, not the LEDs, Q1 or the air |
| `pwr.src` | board 3, 4 | `PWR_SRC`: PoE or USB (INFO); a falling edge later runs FW-7's power-down and logs `EVENT pwr.src` |
| `pwr.stable` | board 3, 4 | At most 2 `PWR_SRC` edges since reset, judged before each summary: more means that the mux goes back and forth between PoE and USB |
| `eth.phy_reset` | eth 5 | `PHY_RST_N` low 20 ms, released, 20 ms before MDIO; GPIO28 left unpulled (the CRS_DV strap) |
| `eth.mdio_id` | eth 4, board 21 | Bit-banged MDIO (needs no REF_CLK): the IP101G's ID at address 1, BMCR, BMSR |
| `chip.psram` | MCU | PSRAM sampled over its 32 MiB: all of the first 16 KiB, then one word every 16 KiB; two patterns, read back from the chip |
| `adc.reference` | board 11 | ADC zero and top on the unconnected GPIO20 with its internal pull-down, then pull-up (INFO: characterises the ADC calibration) |
| `led.k_sense_idle` | board 11 | `LED_K_SENSE` with the boost off, against the ADC zero (INFO, see Findings) |
| `led.bst_en_float` | LED | `BST_EN` floats to 0.1 V at most with nothing driving it, as from reset until the firmware starts (ADC2): more is a leak that can start the boost |
| `d1.cycle` | board 17, MCU 7 | D1 red, green, blue, white, 80 ms each (INFO: confirm the colours) |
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
| `pps.capture` | MCU 8 | The EMAC's PPS out on GPIO32, back in on GPIO33, captured by TG1 through ETM: six captures at 64 Hz, evenly spaced within ±10 ppm; then the capture goes to [Synchronisation](#synchronisation) |
| `cam.probe` | board 15, camera 2 | `CAM_EN` on (low), SCCB recovery, OV9281 chip ID at either address; SKIP without a module |
| `cam.capture` | board 14, camera 5 | 640×400 RAW8 binned, triggered by XVS from an RMT loop at 120 Hz, 0.1 s: frames against XVS edges, CSI host, bridge and DMA error counters |
| `cam.capture_full` | board 14, camera 5 | 1280×800 RAW8 free-running at 120 fps, 0.1 s, CSI at 2 × 800 Mbit/s: the same counters |
| `cam.strobe` | board 13, camera 4, LED 5 | STROBE during the free-running pass: one pulse per frame, width (timed by hardware) not under the exposure and at most 50 µs over it, period |
| `cam.off` | camera 3 | XVS low, sensor in standby, SCCB low, `CAM_EN` off (high) |

The Ethernet side stays up after the sequence: ICMPv6 echo, UDP echo (RFC 862) on port 7 and the
management service on port 5011, both for `espion-bringup`, and the camera stream on port 5009.

`eth.link` allows 10 s: a board that gets its power back before the switch is up (both on one power
cut) fails it and links later. The next restart clears it.

## D1

| D1 | Meaning |
|---|---|
| red, green, blue, white, 80 ms each | `d1.cycle` at boot |
| dim white | sequence running |
| dim green | every check passed, on PoE |
| dim amber | every check passed, on USB only |
| dim red | a check failed |
| a blue blink once a second | Ethernet link up |
| white and blue, fast, for 10 s | `espion-bringup identify` |

## Boost test

`cargo build --release --features boost-test` adds a command service on UDP 5010
(`src/boost/test.rs`) that drives `BST_EN` for the boost's first-board checks with the LEDs off. It
suspends FW-6 on USB power alone, so it is never a product build. The boost stays off until a
command arrives, and goes off after 3 s without one, on `off`, and for good after a `PWR_SRC`
falling edge (the power-down routes the pad back to the GPIO, low, even while the RMT drives it).

- Below duty 1, `BST_EN` is a 50 kHz PWM from RMT channel 2 (800 ticks at 40 MHz), its one code
  word (low phase first, at least 2 ticks) rewritten in place. A start from off begins at duty
  0.15 (the idle level, no inrush) and ramps up one tick per 4 ms; lower duties are set at once.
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

## LED test

`cargo build --release --features led-test` adds LED pulses to the boost test's service
(`src/led.rs`). Nothing lights until a
`flash` or `loop` command, on PoE only, with the boost holding a duty.

`flash <us> <count> <fps>` runs the camera at 1280×800, checks STROBE's width on six dark frames,
lets two more pulses pass dark, then lights exactly `count` exposures: the STROBE interrupt raises
and drops `LED_EN` between pulses. Limits in the firmware: one sensor line (9.1 µs) to 500 µs per
pulse (FW-9), rounded down to whole lines, 10–120 fps, one second of pulses. The camera exposes 4
lines longer than the pulse. TG1 timer 1 times each
pulse through ETM (FW-16). Under 100 µs `LED_K` isn't judged in the pulse, only between pulses.
A burst ends early when a pulse is more than 50 µs longer than asked, when `LED_K` doesn't fall
by 1.5 V in the pulse (the sink isn't conducting), or from the eighth pulse on when Q1's power
passes FW-22's 0.40 W, or when `LED_K` was read too late twelve pulses in a row; TIMG0's watchdog
resets the chip if a burst hangs. The duty is the host's
choice, and stays fixed.

`loop <us> <count> <fps>` is the same burst with the headroom loop (FW-22, `cam_logic::headroom`): after
each pulse it moves the duty to keep `LED_K` at 0.6–0.9 V, and the 0.40 W limit applies from the first
pulse. `up` starts the boost low for it (FW-7). The duty stays for the next `loop`, so single
pulses settle it too. Pulses under 100 µs keep the duty it last settled at, and are refused before it
has settled once. A `loop` or a `dark` can last 10 minutes, for led.md's
thermal test: the board answers any datagram with its progress, `off` stops it at once, and so do 3 s
of silence from the host. The loop's logic has host tests with a model of the boost, the bank and the
string ([firmware/cam-logic](../cam-logic/README.md)).

`dark <us> <count> <fps>` is the same burst with `LED_EN` kept low, on any supply and with the
boost on or off.

The reply and `EVENT led` give the pulse set (`set`), the exposure around it (`exp`), the pulses
lit, their width, `LED_K` at
the first and last pulse's end (`in`) and between pulses (`between`), the duty the loop moved
from and to (`loop`), Q1's
power bound, and the mean pixel of the last dark
frame and of a lit one. `tools/led_test.py` runs steps and turns the boost off at the end:

```sh
tools/led_test.py fe80::…%IF "duty 0.85" "flash 100 1 30" "save /tmp/first"
tools/led_test.py fe80::…%IF "up" "single 500 30"   # the loop, one pulse at a time
```

The LEDs are infrared and look dark at full output: point the ring away from people and don't
look into it from close by.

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
  line stalled the executor for a few ms (esp-println over USB Serial/JTAG), hence 64 RX
  descriptors then; 32 now that the log no longer does (below). Since PTP runs (2026-12-24), a call
  into statime takes up to 1.7 ms: 40 Mbit/s is clean on three boards, beside a running camera too; at
  60 Mbit/s beside it, 19 to 40 % is lost.
- **Receiver locked up** (2026-12-24): with timestamps on, 60 Mbit/s of echo beside the camera stream left two of
  three boards receiving nothing more, while they went on sending. The RX DMA flushes a frame it has no
  descriptor for, and that hung the FIFO's reader (`EMACDEBUG` 0x340); restarting the receiver did not
  clear it. With the flush off (`DMAOPERATION_MODE` bit 24): 77 000 frames lost under the same load, no
  lock-up. `net::rx_guard` restarts the board if it ever happens again.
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

## Findings on the second board (2026-12-23)

MAC e8:f6:0a:eb:78:74, every check passed.

- **ADC:** `adc.reference` reads 4 mV at 0 V and 3363 mV at +3V3, inside FW-10's ±15 mV, unlike
  the first board. `LED_K_SENSE` with the boost off reads the ADC zero.
- **Boost, USB power, LEDs off:** TP13 5.05 V with the boost off, 8.192 V at duty 0.25, 16.29 V
  at 0.50, 24.38 V at 0.75, 29.22 V at 0.90 and 32.42 V at 1.00 (meter). `LED_K` reads 3.52,
  11.05, 15.74 and 18.88 V from 0.50 up, as the first board's meter readings within 0.15 V.
- **RMT loop stuck low.** With the code word high first, the pad read back low for good at duty
  0.980 (a 400 ns low phase) and above, and ran at 0.975 (500 ns): the boost shut down and +32V
  bled, then duty 1 restarted it at the current limit (about 1.3 A for 1.5 ms). USB hid it; a
  Power Profiler Kit II sagged below the mux threshold and FW-7 locked the boost off. With the
  low phase first the loop runs down to 2 ticks (50 ns) and still sticks at 1.
- **Boost, 5.0 V from a Power Profiler Kit II on `+5V_POE` (C13), LEDs off,** with that fix:
  baseline 70–76 mA, at most about 5 mA more at any hold, 134 mA at the ramp's peak (10 ms mean),
  steady at duty 1 (`LED_K` 18.89 V; TP13 not measured in this run).
- **DP1435 fed from its output** (USB powering the board, no PoE): 0.2 mA at 4.0 V, about
  0.06 mA of it R18 + R19.
- **Power mux:** USB → `+5V_POE` at about 4.4 V, and back to USB when that supply was cut (boost
  off), without a reset. `LED_EN` and `BST_EN` low 1.2 µs after the interrupt handler's entry
  with the boost off, 19–33 µs when that supply sagged with it running.
- **PoE (802.3af/at switch), USB attached:** `+5V_POE` 5.175 V with the boost off (meter); one
  clean USB → PoE edge without a reset, and the link back at 100 Mbit/s full duplex. The boost
  ramped to duty 1 on it: TP13 32.42 V, `LED_K` 18.90 V, `PWR_SRC` high throughout. The hard
  start (`start`, bank at 5.05 V) passed FW-22's 1 V floor within 16 ms and settled within
  80 ms at 18.95 V on `LED_K`, `PWR_SRC` still high.
- **LEDs, single pulses on PoE.** STROBE is 3–9 µs longer than the exposure asked for. At duty 0.85
  `LED_K` fell from 14.3 V to 8.61, 8.48 and 8.27 V at the end of a 100, 250 and 500 µs pulse. The
  conversion takes 51 µs but samples early in it: started 110 to 40 µs before the end of the pulse
  it follows the bank's droop, with no jump. The camera did not see the light (the LEDs faced the
  ceiling), and the current was not measured.
- **Headroom loop, single 500 µs pulses about 0.6 s apart.** From cold, `up` stopped at duty 384/800
  with `LED_K` at 3.05 V; 18 pulses later the loop was in the band and held duty 492, `LED_K` 0.65–0.67 V,
  for 17 pulses. Q1's power bound at 30 fps: 16 mW, against 121 mW at duty 0.85. At 250 µs `LED_K` read
  0.83–0.89 V; at 100 µs 0.98 V, back in the band after 3 pulses; back at 500 µs 0.54 V, in the band
  at the next pulse. With the bank still charged (`LED_K` 10.4 V), six pulses drained it at D_min,
  then the loop climbed as from cold.

## Findings on the third board (2026-12-23)

MAC e8:f6:0a:eb:78:65, in the enclosure, on PoE with USB attached. Every check passed.

- **ADC:** `adc.reference` reads 3 mV at 0 V and 3339 mV at +3V3, inside FW-10's ±15 mV.
- **Boost, LEDs off:** `LED_K` 0.02, 3.62 and 14.23 V at duty 0.25, 0.50 and 0.85, as the second board.
- **Headroom loop, 500 µs pulses.** Settled with single pulses (the bank was still charged from the
  boost check: 11 pulses to drain it at D_min, 29 to climb), then bursts, all complete:

  | Burst | Duty | `LED_K` at the first and last pulse's end | Highest | Q1's power bound |
  |---|---|---|---|---|
  | 10 at 10 fps | 493/800 | 0.70, 0.70 V | 0.70 V | 5 mW |
  | 30 at 30 fps | 493/800 | 0.70, 0.74 V | 0.76 V | 16 mW |
  | 120 at 120 fps | 493/800 | 0.68, 0.75 V | 0.78 V | 67 mW |

  The duty did not have to move in any of them. `PWR_SRC` stayed high. One of the 30 samples at
  30 fps came late and was left out.
- **Light:** with a sheet of paper in front, the mean pixel goes from 7 to 134 at 500 µs, with the paper
  saturated (39 % of the frame).
- **STROBE against the exposure, timed by hardware** (dark pulses). With the exposure 3 lines or more
  longer than the pulse, STROBE is exact: 9.0, 18.1, 27.2, 90.9 and 491.3 µs at 1, 2, 3, 10 and 54 lines
  (9.1 µs each). With 2 or fewer it lasts 12.4 µs longer, past the end of the exposure. With 0,
  as first tried, one line gave no light in the picture and two almost none.
- **LED turn-on:** 5.6 µs, from the light of 1 to 4 line pulses inside a 12-line exposure (paper in front,
  duty held at 491/800; mean over the paper less the frame without LEDs): 6.9, 24.9, 43.2 and 61.5, a
  straight line of 2.0 per µs that crosses zero there. The build now exposes 4 lines longer than the
  pulse.
- **Headroom loop from a cold start at 120 fps** (`up`, then `loop 500 120 120`, every pulse logged): the
  first pulse at duty 380/800 with `LED_K` 3.28 V between pulses; in the band from the 19th pulse,
  150 ms later, at duty 488; then 0.62–0.68 V to the end of the second, the duty unchanged. The
  highest reading of all was 0.68 V. No sample was late, and `PWR_SRC` stayed high.
- **Warming at the worst duty** (0.5 ms at 120 fps, on PoE, in the PLA case, room at 19–20 °C; LED
  ring read by hand, 2026-12-23: the reading depends on the exact spot, 33 and 35 °C side by side at
  the end, so good to about ±2 °C and not the LEDs' case temperature). Lying with the LEDs up: 25 °C
  before, 25 after 1 s, 26 after 10 s, 29 at most in 100 s. Upright, 10 minutes:

  | Time | Ring | Fall of the string's voltage since the 4th second |
  |---|---|---|
  | 0 | 25 °C | |
  | 2 min | 29 °C | 0.10 V |
  | 4 min | 31 °C | 0.14 V |
  | 6 min | 32 °C | 0.17 V |
  | 8 min | 34 °C | 0.19 V |
  | 10 min | 35 °C | 0.21 V |

  Still rising: about 35–40 °C when settled `[INFERENCE]` (fits of both columns, and the spread
  above). The string's voltage is 41 mV × duty less `LED_K`, so the replies give the warming: 20–30
  mV per °C of the ring, and its trend does not depend on where one measures. Over the 10 minutes
  the loop lowered the duty from 490 to 487 with `LED_K` at 0.78–0.86 V on average, Q1's bound
  stayed near 70 mW, and all 72 000 pulses were 491.3 µs long.

## Findings on a fourth board (2026-12-23)

MAC e8:f6:0a:eb:78:62, in the enclosure, on PoE and USB. Every check of that day passed, but:

- **The boost starts at some resets.** `LED_K` read 8.8–18.8 V after a reset or a stay in the ROM's
  download mode, with nothing driving `BST_EN`; at other times it stayed off through a dozen of
  them. `BST_EN` floats to 0.43–0.46 V there, still rising after 100 ms, against 0.015–0.017 V on
  the second and third boards, and to 0.085 V with the pad's 45 kΩ pull-down: a leak of about 2 µA,
  over CTRL's 0.4 V VIL. `led.bst_en_float`, which looks only 1–4 ms after letting go, reads 0.21 V
  and fails; the fix is a pull-down on the board (issue #10).
- **`PWR_SRC` chattered** in its first minutes: about 9 edges within 1 ms at each blink of D1. The mux's
  voltages were right on a meter afterwards, and it has not come back since. Unexplained;
  `pwr.stable` watches for it.

## Camera stream on three boards (2026-12-24)

78:65, 78:74 and 78:e7 on PoE, one switch, a 100 Mbit/s link to the computer; 640×400 binned at 120 Hz,
pictures at 60 fps at most, 28 Mbit/s allowed each. Mbit/s received, headers included, over 15 s each
(`cargo test -p espion-server --release --test video -- --ignored --nocapture`):

| Pictures | 78:65 | 78:74 | 78:e7 | Together |
|---|---|---|---|---|
| The room | 12.04 | 13.17 | 12.03 | 37.25 |
| 78:65 sends noise | 25.87 | 13.05 | 11.88 | 50.80 |
| All send noise | 25.87 | 25.96 | 25.91 | 77.74 |

60 pictures a second from every board in all three, none lost.

- **Receive ring:** with 16 RX descriptors the EMAC missed 71 of 98 784 datagrams of a 10 s echo soak at
  60 Mbit/s with the camera off; with 32, none in two runs. The main stack keeps 70 KB, of which it
  uses 6.
- **With the camera running** and 16 descriptors, the echo lost 0.04 % at 40 Mbit/s and 42 % at 60.
  Not measured again with 32.
- **Blobs with the room's exposure:** a bright area whose level is at the threshold makes so many
  specks that the detector stops part-way (`frames_cut`): 13 to 19 % of 78:74's frames, with daylight
  on a wall at 8.1 ms and 15.5×. None with the board's own exposure (0.5 ms at most).

## LEDs in normal operation on three boards (2026-12-24)

78:65, 78:74 and 78:e7 on PoE, cameras on a bench with things centimetres in front of the lenses
(`cargo test -p espion-server --release --test leds -- --ignored --nocapture`):

- **Every triggered frame lit**, on all three at once: 716 pulses each in 6 s. The loop settles at duty
  481–493/800, `LED_K` 0.66–0.88 V at the end of the pulse, 100 to 491 µs long.
- **Chip at the longest pulse** (0.49 ms at 120 fps, no video): 41 to 46.7 °C in 290 s on 78:65, 36 to 45 °C on
  78:74, 41 to 46 °C on 78:e7, still rising. At 0.1 ms with video from all three: 42 to 44 °C.
- **One hour at the longest pulse** (0.49 ms at 120 fps, no video, in the present room): the chips settle after
  about 40 minutes at 49.6 to 50.3 °C, from 40 to 41 °C; 428 500 pulses on 78:74 and 78:e7, none wider than
  491 µs.
- **A false `LongPulse`** stopped 78:65 after 22 minutes: read late, the width was that of the sensor's second STROBE
  pulse (4.46 ms), which `LED_EN` keeps dark. The width is now checked against the time read after it.
- **Readings:** the interrupt that takes them is sometimes late. Of the 0.1 ms pulses, about 19 % went unread on
  78:74 with video and 7 to 10 % on the others; 1 to 4 % at 0.49 ms. The loop doesn't need them all.
- **Close, shiny things** drown the detector even at the shortest pulse (`frames_cut`): 10 to 30 % of
  the frames there. A saturated surface of more than 2000 pixels used to take up to 8.9 ms to measure and cost the
  frames after it; the area filter now drops it.
- **Off as meant:** 3 s after the host was killed; before the first flash write of an update; at a limit set to
  39.5 °C for the test. Losing PoE while lit is not tested in this build.

## Not covered yet

- The LEDs: led.md check 1 in full (30 minutes, the temperatures of the LEDs' cases, C46, Y1 and Q1;
  the runs so far suggest, without proving it, that the LED current is above the derating curve in a
  30 °C room), the LED current. The boost's stability on a scope (led.md check 4). One `LED_K`
  reading in 72 000 was still high (1.23 V) with the sample taken 50 µs before the pulse's end.
- PoE: pulling it with USB attached and the LEDs lit, power at load, 44 V and 57 V PSEs, modes A and B (board 1–5,
  21).
- 10 Mbit/s, half duplex and the crossover cable; a link-down event; `eth.emac`'s FAIL path
  without REF_CLK.
- Camera check 2 (the module alone: DOVDD, SDA/SCL idle levels): skipped; the XVS divider's
  option is unconfirmed, although triggering works with the fitted one.

## Layout

- [firmware/cam-logic](../cam-logic/README.md): what the board decides, without the hardware and tested on the
  host: the frame's times and their relations (`budget`), the frame schedule on the PTP time (`servo`), the PTP
  clock's controller (`steering`), the headroom loop (`headroom`), the log's ring (`ring`).
- `src/main.rs`: the sequence, the summary and the status line.
- `src/update.rs`: the slot that runs, the trial, writing the other slot; `src/watchdog.rs`: the RTC
  watchdog and the trial's end; `src/net/mgmt.rs`: the management service; `src/peek.rs`: what it may
  read.
- `src/logs.rs`: the log and its way to USB.
- `src/panic.rs`, `src/keep.rs`: the crash report and what LP RAM keeps; `src/fault.rs`: test images.
- `tools/run.sh`: the cargo runner; `tools/flash-usb.sh`: the first flash.
- `tools/ptp4l-gm.cfg`, `tools/ptp4l-slave.cfg`: linuxptp's `ptp4l` as the boards' grandmaster, or as a
  slave-only clock that checks one.
- `src/board.rs`: the GPIO map and the safe state.
- `src/report.rs`: `check!`, `event!`, the summary.
- `src/chip.rs`, `src/power.rs`, `src/adc.rs`, `src/phy.rs`, `src/imu.rs`,
  `src/status_led.rs`, `src/camera.rs`, `src/pps.rs`, `src/net/`: one block of the board each.
- `src/stream/`: the camera stream (its `mod.rs` says which task does what); `src/net/chunk.rs`: frame
  chunks straight into the EMAC's descriptors; `src/prefetch.rs`, `src/stack.rs`: the cache prefetch
  and how much of the stacks was ever used.
- `src/leds.rs`: the IR LEDs with the frames; `src/boost.rs`: the PWM on `BST_EN`; `src/boost/test.rs`: the
  `boost-test` build's command service on it.
- `src/led.rs`: the `led-test` build's LED pulses; `tools/led_test.py`: their host side.
- `dram_dma.x`: the internal-RAM range esp-hal's DMA buffer check accepts with the 128 KiB L2
  cache the bootloader sets; the Ethernet DMA rings live there.
