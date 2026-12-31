<img src="docs/banner/banner.svg" alt="espion-cam as KiCad layers, as an assembled 3D board and in its enclosure" width="100%">

# espion

Open-source multi-camera IR optical tracking over PoE Ethernet. Each custom ESP32-P4 camera board
triggers its global-shutter sensor at the same instant as every other board, finds passive
retroreflective markers at 120 fps, computes subpixel centroids on-device and streams them over
UDP. The host calibrates the rig with a T wand, triangulates 3D marker positions and tracks them in
real time.

## Status

| Area | Current state |
|---|---|
| **Hardware (`espion-cam`)** | 4-layer 64 × 64 mm KiCad schematic and PCB complete; first boards fabricated and in bring-up (PSRAM, 60 Mbit/s Ethernet soak, IMU, PPS loop-back, OV9281 1280×800 @ 120 fps CSI-2, and boost converter verified on the bench; LED ring and PoE checks next). |
| **Enclosure** | Support-free 3D-printed PLA front/rear shells and a two-part screw-together 850 nm filter holder modelled in SolidCraft (`hardware/enclosure/`). |
| **Host software** | Tracking pipeline (`espion-server`), wand calibration and online refinement (`espion-calib`), simulated multi-camera rig (`espion-sim`), live/replay/sim 3D GUI (`espion-viewer`), lens measurement in front of a screen (`espion-lens`), and board update and bring-up CLI (`espion-bringup`) are implemented and tested. `espion-sync` is still a stub. |
| **Firmware (`cam-p4`)** | Runs board bring-up mode (safe pin state, automated self-test, log over Ethernet and USB, RGB status LED, IPv6 link-local UDP echo, a `boost-test` image for the boost's supply), with firmware updates over Ethernet that roll back by themselves. Then it serves the camera stream: JPEG video and the blobs of the 120 fps detector on the second core, every board's frames triggered at the same instant on PTP time and lit by the IR LEDs on request. |

## Try it without hardware

Launch the GUI against the built-in 5-camera room simulation (3D room view, per-camera 2D blob
feeds, interactive wand calibration, fault injection and ground-truth scoring):

```sh
cargo run -p espion-viewer --release -- --sim
```

Run the host test suite (including end-to-end simulated calibration and tracking sessions):

```sh
cargo test --workspace
```

## System overview

```mermaid
flowchart LR
  subgraph cam["espion-cam board (×N)"]
    S["OV9281 sensor<br/>global shutter, mono"] -- "MIPI CSI-2" --> P4["ESP32-P4-Core<br/>capture, blob detector,<br/>XVS trigger, PTP"]
    P4 -- "XVS / LED_EN" --> L["850 nm LED ring<br/>gated by STROBE"]
    P4 <-- "I2C" --> IMU["MSA3S02<br/>accelerometer"]
    P4 -- "RMII" --> PHY["IP101G + PoE PD"]
  end
  PHY -- "UDP centroids + IEEE 1588 PTP" --> SW[("PoE switch")]
  SW --> H["Host<br/>espion-server · espion-viewer · espion-calib"]
```

## Hardware

`espion-cam` is a 64 × 64 mm, 4-layer KiCad baseboard for a Waveshare ESP32-P4-Core module
(ESP32-P4 rev v3, 32 MB in-package PSRAM, 16 MB flash):

- **Camera:** off-board OV9281 (1 MP monochrome global shutter, 2-lane MIPI CSI-2, target 640×400
  2×2 binned at 120 fps), externally triggered on `XVS` with `STROBE` routed to the LED gate and
  P4 timing capture.
- **IR illumination:** 12 × 850 nm LEDs (90° viewing angle, ≈ 0.9 A pulses) in a ring around the
  lens cutout, driven by a boost + linear current sink gated by `STROBE ∧ LED_EN` with a hardware
  pulse-width timeout. Designed for passive retroreflective markers at room scale (2–5 m).
- **Ethernet & time sync:** P4 EMAC with an IP101G 10/100 PHY; UDP over IPv6 link-local and IEEE
  1588 PTP with hardware timestamps (target ≈ 1 µs; boards elect a grandmaster with failover).
- **IMU:** MSA3S02 3-axis accelerometer to detect bumped cameras and provide the gravity vector
  for rig calibration.
- **Power & debug:** IEEE 802.3af PoE (isolated PD module) or USB-C at 5 V (PoE priority mux);
  USB-C also carries the P4's native USB Serial/JTAG for flashing and logs.
- **Enclosure:** 3D-printed PLA shell (`hardware/enclosure/`) with a 1/4"-20 tripod mount,
  flexure RESET/BOOT buttons and a two-part screw-together 850 nm filter holder.

Explore the camera in its enclosure, its schematic, PCB layout and 3D board online at
<https://azais-corentin.github.io/espion/> (Ferrite web viewer, rebuilt automatically from
`main`). Full design rationale, formulas and first-board checks live in
[docs/hardware/](docs/hardware/README.md).

## Repository layout

### Host & shared protocol

| Path | Content |
|---|---|
| `crates/espion-proto/` | `no_std` UDP wire format (v10, postcard) shared by firmware and host: camera stream, settings, raw/JPEG frames, tracked blobs with IDs, timing (`FrameSync`), PTP/PPS and IMU state |
| `host/espion-server/` | Tracking pipeline library and CLI (`run`, `replay`, `calibrate`): discovery, frame grouping, 3D triangulation, tracking, `.esrec` recording/replay and truth scoring |
| `host/espion-viewer/` | egui live/replay/simulated tracking console: 3D room view, per-camera 2D views, wand calibration UI and rig health panel |
| `host/espion-calib/` | Camera model and rig calibration library: T-wand intrinsics/extrinsics bundle adjustment, world-frame alignment, online refinement and drift detection |
| `host/espion-sim/` | Simulated camera board engine and multi-camera rig CLI (`run`, `record`) with synthetic scenes, wand sessions, lens distortion, PTP failover and link faults |
| `host/espion-lens/` | Measures a camera's lens by hand in front of a computer's screen, guided by a page on the phone |
| `host/espion-bringup/` | CLI for `cam-p4` boards: firmware updates on one or all boards, live logs, status and crash reports over Ethernet; UDP echo checks (`find`, `ramp`, `soak`) and the boost under a USB current guard |
| `host/espion-sync/` | Time-sync coordinator (stub; not implemented yet) |

### Firmware (`no_std`, ESP32-P4)

| Path | Content |
|---|---|
| `firmware/cam-p4/` | Product firmware for `espion-cam`: currently boots into automated bring-up self-test mode ([README](firmware/cam-p4/README.md)); tracking mode next |
| `firmware/cam-logic/` | `no_std` decisions of `cam-p4` without the hardware: a frame's times and their relations, frame triggering, frame schedule, PTP clock steering, LED rules and headroom loop, log ring; host-tested |
| `firmware/bootloader/` | Second-stage bootloader with rollback, for `cam-p4` (ESP-IDF, committed binary and build script) |
| `firmware/espion-ota/` | `no_std` A/B update logic: slot choice, image checks, crash report; tested with a power cut after every flash operation |
| `firmware/espion-vision/` | `no_std` blob detector (threshold, 8-connected components, intensity-weighted centroids on RAW8/RAW10) and cross-frame blob ID tracking; host-tested |
| `firmware/espion-core1/` | Bare-metal core 1 blob-detector runner, strip pipeline, lock-free result queue and core 0 watchdog handle |
| `firmware/ov9281/` | `no_std` OV9281 sensor driver: mode solver (format, crop/binning, FPS or XVS trigger, STROBE) and async SCCB control |
| `firmware/msa3s02/` | `no_std` MSA3S02 3-axis accelerometer driver over `embedded-hal-async` I2C |
| `firmware/esp32p4-csi/` | `no_std` MIPI CSI-2 receiver driver for the P4 (PAC-based) |
| `firmware/esp32p4-jpeg/` | `no_std` hardware greyscale JPEG encoder and 2D-DMA driver for the P4 |
| `firmware/esp32p4-emac-ptp/` | `no_std` EMAC IEEE 1588 PTP clock driver with optional `statime::Clock` support |
| `firmware/esp32p4-etm/` | `no_std` Event Task Matrix driver (GPIO/TIMG1/SYSTIMER hardware timing capture) |
| `firmware/esp32p4-cache/` | `no_std` dual-core cache maintenance (shared spinlock) and prefetch setup |
| `firmware/esp32p4-perf/` | `no_std` P4 performance counters and dedicated-IO logic-analyser marker pins |
| `firmware/esp32p4-pie/` | `no_std` 128-bit PIE vector instruction encoders and dark-skip scan kernel on stable Rust |

### Hardware & documentation

| Path | Content |
|---|---|
| `hardware/espion-cam/` | KiCad 10 project for the camera board (schematic, PCB, custom DRC rules, `Order` BOM preset) |
| `hardware/enclosure/` | 3D-printed enclosure and full board+camera assembly scripts in SolidCraft |
| `hardware/assembly/` | The camera as a Ferrite 3D assembly (board, enclosure, module, screws, cables), shown by the web viewer ([README](hardware/assembly/README.md)) |
| `hardware/wand/` | 3D-printed 24 cm calibration wand ([README](hardware/wand/README.md)) |
| `hardware/lib/` | Project-local KLC-checked KiCad symbols, footprints and SolidCraft 3D models |
| `docs/` | [architecture](docs/architecture.md), [protocol](docs/protocol.md), [timing](docs/timing.md), [board design](docs/hardware/README.md) |

### Bench tools and measurements (not part of the product)

| Path | Content |
|---|---|
| `host/poc-viewer/` | Live view and control of one camera's stream and the screen-target accuracy check (also runs without a board, with `--fake`) |
| `firmware/poc-p4-eth/` | README only: OV9281 CSI-2, blob-detector and JPEG measurements of a proof of concept on the Waveshare ESP32-P4-ETH dev board; its code is gone |
| `firmware/poc-p4-stream/` | README only: Ethernet, camera-stream and PTP measurements of a second one on the same board; its code is gone |

## Dev environment

The reproducible dev shell uses **Nix with flakes** on Linux (`x86_64-linux`, `aarch64-linux`). It
provides Rust 1.100.1 (host + `riscv32imafc-unknown-none-elf`), `espflash`, `probe-rs`, `linuxptp`,
KiCad 10, and SolidCraft (for library 3D models and the enclosure):

```sh
direnv allow        # or: nix develop
```

Local overrides (e.g. `ESPFLASH_PORT`) go in `.envrc.local` (git-ignored).

If you only want to build and run the host Rust crates (such as `espion-viewer --sim`) without Nix,
any Rust 1.100+ toolchain with standard desktop graphics libraries works from the repository root.

## Build, flash, run

### Host workspace (from repo root)

```sh
cargo build --workspace
cargo test --workspace

# Interactive 3D/2D viewer against the embedded 5-camera simulation:
cargo run -p espion-viewer --release -- --sim

# CLI tools (pass --help for subcommands and options):
cargo run -p espion-server --release -- --help
cargo run -p espion-sim --release -- --help
cargo run -p espion-bringup --release -- --help
```

### Firmware (each crate has its own target, runner and lockfile)

```sh
cd firmware/cam-p4
cargo build --release

# A board's first flash, over its USB-C port:
tools/flash-usb.sh /dev/ttyACM0
# From then on over Ethernet, one board or all: update, then follow the log
cargo run --release -- --board all
```

See [firmware/cam-p4/README.md](firmware/cam-p4/README.md) for updates and their rollback, the bring-up
check sequence, D1 status LED codes, the `boost-test` image and Ethernet soak tests with
`espion-bringup`.

### Hardware & enclosure

```sh
kicad hardware/espion-cam/espion-cam.kicad_pro
kicad-cli sch erc hardware/espion-cam/espion-cam.kicad_sch
kicad-cli pcb drc hardware/espion-cam/espion-cam.kicad_pcb
kicad-cli sch export bom --preset Order -o espion-cam-bom.csv hardware/espion-cam/espion-cam.kicad_sch

# Rebuild a library part's 3D model from its SolidCraft script:
solidcraft-cli run hardware/lib/3d-src/<Footprint>.json --out hardware/lib/<Library>.3dshapes/<Footprint>.step

# Rebuild the 3D-printed enclosure and assembly (after exporting the board STEP into hardware/espion-cam/fab/):
hardware/enclosure/build.sh
```

Details: [hardware/espion-cam/README.md](hardware/espion-cam/README.md),
[hardware/enclosure/README.md](hardware/enclosure/README.md),
[hardware/lib/README.md](hardware/lib/README.md).

## Contributing

Entering the Nix dev shell installs the git hooks from `hk.pkl`: commit messages must follow
[Conventional Commits](https://www.conventionalcommits.org/) using the scopes listed in `cog.toml`.

## License

Code: [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
Hardware (`hardware/`): [CERN-OHL-P-2.0](hardware/LICENSE).
