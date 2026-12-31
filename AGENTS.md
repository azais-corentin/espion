# AGENTS.md

Instructions for coding agents working in this repo. Read `docs/architecture.md` first.

## Repo map

| Path | What | Build / test (inside the dev shell) |
|---|---|---|
| `crates/espion-proto/` | no_std UDP wire format (serde + postcard), shared. The camera stream (protocol version 13: requests, state with the board's identity (MAC), PTP and PPS state, accelerometer, chip temperature and IR LEDs, raw and JPEG frame chunks, the board detector's blobs with their identities, their timing and the frame's place on the rig's timeline (`FrameSync`)) is implemented and used by `cam-p4`, `poc-viewer`, `espion-sim`, `espion-server` and `espion-viewer`; the tracking messages are a draft | `cargo test -p espion-proto` (root); `cargo build -p espion-proto --target riscv32imafc-unknown-none-elf` |
| `firmware/cam-p4/` | ESP32-P4 firmware of espion-cam. Today it runs **bring-up mode**, the safe default mode the product will keep: safe pin state, an automatic self-test of the board (chip and eFuses, flash layout, PSRAM, D1, `PWR_SRC`, `LED_K_SENSE`, PHY reset and MDIO, accelerometer, Ethernet with IPv6 link-local and UDP echo, PPS loop-back, camera probe and capture), `CHECK`/`EVENT`/`STATUS` lines over Ethernet and USB Serial/JTAG and the result on D1 ([README](firmware/cam-p4/README.md)); `LED_EN` and `BST_EN` stay low until a host asks for the LEDs. Once the image is confirmed, the camera stream on UDP 5009 (blobs and JPEG video, the detector on core 1, every board's sensor triggered at the same instant on PTP time (`src/sync/`); the camera starts with the first host that asks; not in the test image). In every image, the management service (UDP 5011): updates into the other slot, on trial until the host confirms them, live log, status, crash reports. A second image, `boost-test` (never one for the field): `BST_EN` under host control on UDP 5010 for the boost's checks, `LED_EN` low.| `cargo build --release` in that directory, (both images); on the boards over Ethernet `cargo run --release -- --board 78:74` (or `all`), then `espion-bringup logs`, `status`, `crash`; the first flash of a board over USB with `tools/flash-usb.sh PORT`, never a plain `espflash flash` (it removes the rollback bootloader); the soak from the host with `espion-bringup` |
| `firmware/cam-logic/` | no_std decisions of `cam-p4`, without the hardware: the times of a triggered frame and the relations between them (`budget`, checked by the compiler), which frame is next and which reading is whose (`frames`, tested on a simulated board), the PPS servo and frame schedule, the PTP clock's steering, when the LEDs may light and every fault that stops them (`lamp`, tested on the same board with its supply), their boost's headroom loop, the log's ring; no esp dependency ([README](firmware/cam-logic/README.md)) | `cargo test` (host) and `cargo build --release --target riscv32imafc-unknown-none-elf` in that directory; also built by `cam-p4` |
| `firmware/bootloader/` | `cam-p4`'s second-stage bootloader: ESP-IDF's with rollback on, as a committed binary with its build script ([README](firmware/bootloader/README.md)) | `firmware/bootloader/build.sh` (Nix, 5 GB of disk, several GB of memory: not on a small laptop) |
| `firmware/espion-ota/` | no_std logic of `cam-p4`'s A/B updates: the bootloader's slot records, writing and checking an image, crash report, crash-loop count; feature `sim`: the simulated flash and bootloader, also used by `espion-bringup`'s simulated boards; no esp dependency ([README](firmware/espion-ota/README.md)) | `cargo test` (host, with a power cut after every flash operation) and `cargo build --release --target riscv32imafc-unknown-none-elf` in that directory; also built by `cam-p4` |
| `firmware/esp32p4-cache/` | no_std cache maintenance for the P4 (ROM invalidate and write-back behind one cross-core spinlock taken with interrupts masked) and the prefetch set-up (L1 data and L2 autoload, manual L1 data preload, PAC-based); no esp-hal, esp-rtos or critical section, usable from a bare second core. Every cache operation of our crates goes through it; esp-hal's own cache calls are not covered | `cargo build --release` in that directory; also built by `esp32p4-csi` and `esp32p4-jpeg` (so by `cam-p4`) |
| `firmware/esp32p4-csi/` | no_std MIPI CSI-2 driver for the P4 (esp-hal style, PAC-based) | `cargo build --release` in that directory; also built by `cam-p4` |
| `firmware/esp32p4-emac-ptp/` | no_std IEEE 1588 clock of the P4's EMAC through raw pointers at MAC + 0x700 (the PAC has none): reference clock, increment and addend, steps, rate, PPS0 (fixed mode only: the P4 has no flexible PPS), descriptor timestamp decoding; feature `statime`: `statime::Clock`. Board findings in its README | `cargo test` (host: the arithmetic) and `cargo build --release --target riscv32imafc-unknown-none-elf --features statime` in that directory; also built by `cam-p4` |
| `firmware/esp32p4-etm/` | no_std Event Task Matrix of the P4 (PAC-based): channels, GPIO ETM events and tasks, TIMG1 capture timer, SYSTIMER comparator events; no esp-hal | `cargo test` (host: IDs and tick arithmetic) and `cargo build --release --target riscv32imafc-unknown-none-elf` in that directory; also built by `cam-p4` |
| `firmware/esp32p4-jpeg/` | no_std hardware JPEG encoder driver for the P4 (greyscale, baseline) with the 2D-DMA it needs (esp-hal style, PAC-based): whole pictures, or a live encode fed band by band from either core (`live`) | `cargo build --release` in that directory; also built by `espion-core1` and `cam-p4` |
| `firmware/esp32p4-perf/` | no_std performance counters of the P4 HP cores (`mcycle`, `minstret`, the three event counters, the L1/L2 cache counters), raw CSR and register reads, and marker pins through the cores' dedicated-IO CSRs (`marker`); no esp dependency, usable from a bare second core | `cargo build --release` in that directory; also built by `espion-core1` (so by `cam-p4`) |
| `firmware/esp32p4-pie/` | no_std PIE (Xespv 2.2, 128-bit vector) support for the P4 on stable rustc: `const fn` instruction encoders fed to `asm!` as `.insn` words, the per-core `Pie` token (one PIE-using thread per core, never in an interrupt handler) and the kernels; silicon rev 3.0 or later only | `cargo test` (host: encoder words against Espressif's assembler output, kernel contract) and `cargo build --release --target riscv32imafc-unknown-none-elf` in that directory; disassemble with Espressif's `riscv32-esp-elf-objdump -M max` (standard objdump mis-decodes PIE) |
| `firmware/espion-core1/` | no_std runner of the blob detector on a bare core 1 of the P4 (no scheduler, interrupts, critical section or logging there): entry and trap vector, the poll/detect/publish loop on `esp32p4-csi`'s strip reader, each strip's copy and live JPEG feed, the frame-result queue on atomics, and core 0's handle (start, reader hand-over, drain, heartbeat and trap watch); rules for code on core 1 in its README | `cargo build --release` and `cargo clippy --release` in that directory; host tests of the queue: `rustc --edition 2024 --test src/spsc.rs -o /tmp/spsc-test && /tmp/spsc-test`; also built by `cam-p4`; after a change, the call-graph walk from core 1's entry its README describes |
| `firmware/espion-vision/` | no_std blob detector (threshold, 8-connected components by runs and union-find, intensity-weighted centroids; RAW8 and CSI-2 RAW10, whole frames or strips), the blobs' identities across frames (`track`: a blob keeps its ID while it is the same marker) and the synthetic frame generator of its tests and benchmarks; no esp dependency | `cargo test` (host: unit tests and the randomised comparison with a flood-fill reference) and `cargo build --release --target riscv32imafc-unknown-none-elf` in that directory; also built by `espion-core1` (so by `cam-p4`) and `espion-sim` |
| `firmware/msa3s02/` | no_std MSA3S02 accelerometer driver over `embedded-hal-async` I²C: reset, part ID, range, rate, power mode, 12-bit samples, interrupts (new data, active), latch and INT1 pin; no esp dependency | `cargo test` (host, mock register file) and `cargo build --release --target riscv32imafc-unknown-none-elf` in that directory; also built by `cam-p4` |
| `firmware/ov9281/` | no_std OV9281 sensor driver: mode solver (RAW8/RAW10, size, crop or binning, frame rate or external trigger (FSIN) → registers, STROBE output, limits in `src/limits.rs`) and async SCCB control over `embedded-hal-async`; no esp dependency | `cargo test` (host) and `cargo build --release --target riscv32imafc-unknown-none-elf` in that directory |
| `firmware/poc-p4-eth/`, `firmware/poc-p4-stream/` | Only the READMEs of two proofs of concept on the Waveshare ESP32-P4-ETH dev board, whose code is gone (each README names the commit that has it): the measurements and findings the documents and the drivers cite. [`poc-p4-eth`](firmware/poc-p4-eth/README.md): OV9281 over CSI, detector timing, JPEG encoder; [`poc-p4-stream`](firmware/poc-p4-stream/README.md): Ethernet, camera stream, PTP | — |
| `host/poc-viewer/` | Bench viewer: egui live view and control of one board's camera stream (`cam-p4`, or its own fake camera; every sensor and stream setting, JPEG decoded off the UI thread), and the screen target: a page (axum, `assets/screen-target/`) drawing simulated markers on a screen in front of the camera, its calibration on the sensor and the check of the board's blobs against it ([README](host/poc-viewer/README.md)); not part of the product | `cargo run -p poc-viewer --release` (the board found on any interface: this computer's port or its network; `-- --fake` without it, `-- --fake --fake-screen` to film the screen target's page); `--target` serves the page on `127.0.0.1:8765`; `cargo test -p poc-viewer`; its board tests (`tests/board.rs`, ignored) were written for `poc-p4-stream`, and some need test hooks `cam-p4` doesn't have (README, Tests); `--features inspection` to drive it with the `egui` MCP tools (section below) |
| `host/espion-calib/` | Library: the camera model the host crates share (pinhole, Brown-Conrady, pose, MAC), the rig's calibration file (TOML by MAC), the T wand, and the calibration (wand found in 2D, first estimate, bundle adjustment, world frame, online refinement and drift) ([README](host/espion-calib/README.md)) | `cargo test -p espion-calib` (its `sim_*` tests run the simulation) |
| `host/espion-sim/` | Library and CLI: simulated camera boards. The board engine that speaks the camera stream (`board`, also `poc-viewer`'s fake camera); the simulated rig (`sim`: scene, wand session, people, true lenses, poses, accelerometers, PTP with failover, faults, ground truth), deterministic datagram streams, live boards on loopback, `.esrec` recordings and `.estruth` truth files ([README](host/espion-sim/README.md)) | `cargo test -p espion-sim`; `cargo run -p espion-sim --release -- run` (5 boards on `[::1]:5009..`) or `-- record --out F.esrec --truth F.estruth` |
| `host/espion-server/` | Library and CLI: the tracking pipeline (discovery, board set-up, grouping by `k`, ambient mask, matching, triangulation, 3D tracking, latency), recording and replay (takes: folders with every datagram, pictures included, checked and exported by `check` and `export`, a wand take measured against the wand by `assess`), the wand calibration session and the online upkeep, scoring against the simulation's truth ([README](host/espion-server/README.md)) | `cargo test -p espion-server` (simulated sessions, one live UDP test on loopback); `cargo run -p espion-server --release -- run` (or `replay`, `calibrate`, `check`, `assess`, `export`) |
| `host/espion-viewer/` | egui viewer embedding the server's pipeline: 3D view, per-camera blobs and reprojections, calibration session, recording of takes (into `~/espion-recordings`), health; live boards, a recording or an embedded simulation (`--sim`) ([README](host/espion-viewer/README.md)) | `cargo run -p espion-viewer --release -- --sim`; `cargo test -p espion-viewer`; `--features inspection` to drive it with the `egui` MCP tools |
| `host/espion-bringup/` | CLI for `cam-p4` boards from the host. Over the management service, on one or all boards: `update`, `logs`, `status`, `reboot`, `crash`, `level`, `identify`, `peek`, `forget`. Hardware checks: `find` (the boards answering UDP echo on `ff02::1`), `ramp` and `soak` (patterned datagrams through the board's echo, every byte checked, 30 s at most), and `boost` (the `boost-test` image's boost driven from stdin while an FNIRSI FNB48S/FNB48P on the board's USB input guards the current) ([README](host/espion-bringup/README.md)) | `cargo test -p espion-bringup` (updates and logs against simulated boards on loopback); `cargo run -p espion-bringup --release -- status --board all`, `-- find --iface IF`, `-- soak --addr fe80::…%IF`, `-- boost --addr fe80::…%IF` |
| `host/espion-lens/` | CLI: a camera's lens measured by hand from video of a coded chessboard on this computer's screen, guided by a page on the phone (QR code, `tailscale serve`); the result is a TOML file of its own, not used by the calibration ([README](host/espion-lens/README.md)) | `cargo test -p espion-lens` (simulated board, hand and camera); `cargo run -p espion-lens --release` |
| `host/*` | The other host apps: sync | `cargo build --workspace`, `cargo test --workspace` (root) |
| `hardware/espion-cam/` | KiCad project; it is the source of every part value and board figure; its design (requirements, decisions, formulas, layout constraints, firmware rules) is in `docs/hardware/`; the BOM is exported from the schematic with the `Order` preset | KiCad toolkit: `kicad_check` (ERC, drawing rules, connectivity, footprints, fields, decoupling, pulls, BOM lines, rules; on the board `drc`, track widths, return paths and vias, decoupling and footprint placement, `layout` constraints); board set-up and layout with the `kicad_edit` board ops (stack-up, board rules, outline, update from schematic, update footprint from library, placement, tracks, diff pairs, vias, zones, rule areas, board text); fab outputs (Gerbers, JLCPCB BOM/CPL, hand-assembly list from `assembly.hand` in `.omp/kicad.json`, assembly drawings, STEP, GLB and per-layer SVGs for renders, schematic PDF; from the working tree or any commit): `kicad_export`; BOM: `kicad_query` `bom` (preset `Order`) |
| `hardware/lib/` | Project-local symbols, footprints, 3D models; `3d-src/` holds the SolidCraft scripts the models are built from | KiCad toolkit: `kicad_edit` library ops, `kicad_check` `klc`; model rebuild in `hardware/lib/README.md` |
| `hardware/enclosure/` | 3D-printed enclosure of espion-cam (front shell, rear shell, two-part filter holder) and the assembly of the board's KiCad STEP, the OV9281 module and the enclosure; SolidCraft command scripts in `src/`, every output generated into `build/` (gitignored); decisions, hardware and assembly order in its [README](hardware/enclosure/README.md) | `hardware/enclosure/build.sh` (after `kicad_export --outputs step`); after a board change, recheck the board-derived parameters and the assembly's interference (README, Checks) |
| `hardware/assembly/` | espion-cam as a Ferrite system: the KiCad board in its enclosure, with the module, filter, screws and cables, their settings, saved views and accepted overlaps. The web viewer opens on it. `espion-cam-mechanics.step` comes from `hardware/enclosure/build.sh`, the other files from Ferrite, never by hand ([README](hardware/assembly/README.md)) | `ferrite-cli check hardware/assembly/espion-cam.fesys`; after a board or enclosure change, refresh it in the same commit (README, After a change) |
| `hardware/wand/` | The 3D-printed 24 cm calibration wand (one-piece T frame with its handle, four 8-faced balls to cover with reflective tape, a template to cut it): its SolidCraft command script in `src/`, outputs generated into `build/` (gitignored), and `wand-24cm.toml`, the measured size that `--wand` of `espion-server calibrate` and `espion-viewer` takes; printing, assembly and measuring in its [README](hardware/wand/README.md) | `hardware/wand/build.sh`; after a change, the README's checks |
| `.omp/` | Agent config: the KiCad toolkit extension (`extensions/kicad/`, settings in `kicad.json`, including the board's `layout` constraints) and its `kicad-*` skills (including `kicad-pcb-layout` and `kicad-pcb-review` for the board); the SolidCraft MCP server (`mcp.json`, may write only under `hardware/lib` and `hardware/enclosure`) and its `solidcraft-*` skills, which the dev shell links from the flake input (`solidcraftSkills` in `flake.nix`); the `egui` MCP server (`egui-mcp` from the dev shell), which drives a running egui app | `bun test` in `.omp/extensions/kicad` |
| `docs/` | Architecture, wire protocol, timing; `hardware/`: the camera board's design (per block, layout, firmware rules) | — |
| `docs/banner/` | The README banner: espion-cam as KiCad layers, as a 3D board and in its enclosure, rendered by a scripted Blender scene from the board's GLB and the enclosure assembly; `banner.svg` (an animated SVG: the layers in vector, the renders embedded) is committed ([README](docs/banner/README.md)) | `docs/banner/build.sh` after `kicad_export --outputs glb layers` (`--preview`: EEVEE at half size, seconds); rerun after board or enclosure changes |

- Enter the environment with `direnv allow` or `nix develop`. Don't install toolchains
  any other way.
- The firmware crates are **not** in the root workspace. Run cargo from their own
  directory so their `.cargo/config.toml` (target, runner) applies.
- One Rust version everywhere: the root `rust-toolchain.toml` (the flake uses it) and every
  `firmware/*/rust-toolchain.toml` must name the same channel.

## Firmware rules

- `no_std` + embassy (`esp-hal` + `esp-rtos`). No `std`, no blocking waits in async tasks.
- No heap. The P4 has no allocator at all. Per-frame and network data use static buffers
  (`static_cell`, `heapless`).
- The vision loop has an **8.3 ms budget per frame** (120 fps): capture to centroids queued
  for UDP. Keep per-pixel work branch-light and measure it on hardware when you change it.
- Timing-critical edges (XVS) come from hardware, a timer alarm through ETM, never from software
  delays.
  The PTP clock's PPS comes from the EMAC hardware ([docs/timing.md](docs/timing.md)).

`cam-p4` in particular:

- What depends on time, order or a fault is decided in `cam-logic`, behind a trait, with a test on the simulated
  board. `cam-p4` reads registers, carries the decisions out and spawns tasks.
- The frame's times are in `cam-logic/src/budget.rs`, each relation between them a `const` assertion. Who has which
  channel of the ETM, the timers, RMT and DMA is in one table, in `board.rs`.
- One writer per setting or state; the others send it a request or read a copy.
- Read the hardware first, then the clock. Clear an interrupt's flag first, then read the level.
- Never sleep to let something finish: wait for its acknowledgement.
- Critical sections are short: no formatting, no copy of a large state, no loop over flash or LP RAM in one. The LEDs'
  readings are due within some 20 µs.
- `steal()` only in drivers, for registers a handler or the panic path needs, or where the owner can't be handed over;
  say why there. The boot checks borrow a peripheral and give it back.
- Check everything a request can fail on before the first effect. Writing the flash takes a `Quiet`
  (`src/quiet.rs`): LEDs, boost, camera and core 1 are off.
- No feature or `cfg` for a test build: it is a binary of its own in `src/bin/`.

## Wire format

- `crates/espion-proto` is the single source of truth for the UDP format. Any change bumps
  the protocol version and updates `docs/protocol.md` (layout and changelog) in the same
  commit. Board management (`mgmt`) is apart and only grows: never change a message that exists
  (add an operation or reply at the end), or boards in the field can't be updated any more.
- `cam-p4` and the host apps use `espion-proto` types. Don't define a second copy of a
  wire type.

## Host GUI apps (egui)

- Verify a GUI change by driving the running app, not by reading the code. Build the app
  with eframe's `inspection` feature and start it without a desktop:
  `egui-headless [-s WIDTHxHEIGHT] [-p PORT] COMMAND [ARG...]` (dev shell). It runs the
  command in a headless Wayland compositor with software rendering and eframe's inspection
  server on `127.0.0.1:PORT` (default 5719), apart from the user's session. Start it as a
  background job and stop it when done; stopping it stops the app.
- Then use the `egui` MCP tools: `ui_attach` (with the port), `ui_widget_tree` and
  `ui_get_widget` to read the UI, `ui_click`, `ui_type_text`, `ui_drag`, `ui_scroll`,
  `ui_press_key` to act, `ui_wait_for` to let the UI settle, `ui_screenshot` (with
  `save_path`) to look at it. Controls are found by their label or value, so every control
  needs a distinct text label.
- Use one port per app when several run at once. The `egui_mcp` version in `flake.nix`
  must match the workspace's eframe version.
- Rendering there is software: frame rates and frame times measured headless say nothing
  about the real display. Measure those on the desktop session, in short runs.

## Dependencies

- Before adding a dependency, check that it supports `no_std` without `alloc` (for
  firmware and shared crates) and builds for `riscv32imafc-unknown-none-elf` (P4).
- Keep the esp-* versions in step (see the pin table in `docs/architecture.md`).
- If esp-hal lacks a peripheral driver or feature you need (e.g. P4 MIPI CSI, ISP, ETM,
  EMAC PTP), write it down in `docs/architecture.md` (gaps section) instead of guessing at
  an API. Work from the TRM and the `esp32p4` PAC.

## Hardware

- KiCad files (`.kicad_pro`, `.kicad_sch`, `.kicad_pcb`, `.kicad_dru`, `.kicad_sym`,
  `.kicad_mod`, the lib tables) are **toolkit-only for changes**. Change and check them only
  with the KiCad toolkit: `kicad_query`, `kicad_edit`, `kicad_check`, `kicad_render`,
  `kicad_export` for the fab outputs, and `kicad_datasheet` for the datasheets (skills
  `kicad-schematic-edit`, `kicad-schematic-review`, `kicad-pcb-layout`, `kicad-pcb-review`,
  `kicad-part-sourcing`, `kicad-library-part`, `kicad-library-review`). Reading them with
  `read`/`grep` is allowed, but prefer the queries: they answer with nets, pins and
  positions KiCad computes. Never write them with other tools (write, edit, shell, eval)
  and never run `kicad-cli`, `kicad`, `eeschema` or `pcbnew` yourself; a hook blocks the
  shell and file tools, and eval is on you. If the toolkit can't do something, stop, tell
  the user what is missing and use the `ask` tool to ask whether it should be added to the
  toolkit.
- `kicad_edit` checks for KiCad's lock files itself: it ignores a stale one (this host and
  user, no KiCad running) and refuses while KiCad has the project open. Then ask the user
  to close it; never delete lock files.
- The KiCad files are the source of every value that can change with the schematic or the
  layout: connections, parts and their values, positions, distances, lengths, rule values
  (net classes, `.kicad_dru`, the `layout` section of `.omp/kicad.json`). `docs/hardware/`
  holds what they can't: requirements and their sources, decisions, formulas (with the
  datasheet constants and the refdes they take), accepted risks named by the limit they
  break, layout constraints, firmware rules and first-board checks. It never states a
  part value, a part number, a measured board figure, a rule's value or a result
  calculated from them; query the KiCad files instead. A change updates `docs/hardware/`
  in the same commit when it changes a requirement, a formula, a decision, a risk, a
  constraint or a firmware rule, and the board list in `hardware/espion-cam/README.md`
  when it adds or removes a block or changes an IC or module family. Keep ERC at 0
  violations.
- There is no hand-kept BOM file. Every sourced symbol carries Manufacturer, MPN and LCSC
  fields; set them when you add or change a part. The BOM comes from the project's `Order`
  preset and is never committed (see Hygiene).
- Library parts follow `hardware/lib/README.md`: KLC naming, `${KIPRJMOD}`-relative paths,
  a Parts entry per part (say there when a board stops using it), and the KLC checks
  (`kicad_check` with `klc`). `hardware/lib/.gitattributes` keeps the library files at LF
  line endings.
- The KLC scripts and the official symbol/footprint generators come from the
  `kicad-library-tools` flake input. Its `library_utils/` layout may still move: after
  bumping it, run the toolkit's tests.
- 3D models are built with SolidCraft from the manufacturer's drawings, with the script in
  `hardware/lib/3d-src/`. Don't use EasyEDA/LCSC models (their terms forbid it). The
  SolidCraft skills follow the `solidcraft` flake input: after bumping it, re-enter the dev
  shell and restart omp.
- Hardware is CERN-OHL-P-2.0 (`hardware/LICENSE`); code is MIT OR Apache-2.0.

## Commits

- Commit regularly: every self-contained step on its own, as soon as its checks pass (for firmware, on the
  cameras too when the step changes what they do). Don't keep finished work uncommitted, and don't start the
  next step on top of it. Pushing is the user's call.
- Every commit follows [Conventional Commits](https://www.conventionalcommits.org/):
  `type(scope): description`, e.g. `fix(espion-cam): …`. The types are cocogitto's
  defaults; the allowed scopes are the `scopes` list in `cog.toml` (a commit may also have
  no scope). A new crate, board or tool adds its scope there in the same commit.
- The hk hooks in `hk.pkl` check this: `commit-msg` on every commit, `pre-push` on every
  commit being pushed. The dev shell installs them; commit and push from inside it. Never
  bypass them (`--no-verify`, `HK=0`).
- `fixup!`/`squash!`/`amend!` commits are allowed locally; fold them
  (`git rebase -i --autosquash`) before pushing, pre-push rejects them. Git's default
  `Revert "…"` message is rejected: write `revert: …` instead.

## Hygiene

- Never commit generated files or build outputs (`target/`, Gerbers/BOM exports, KiCad
  backups, caches and `.history/`, `result*`). Never commit `.envrc.local`. The exceptions:
  the STEP models in `hardware/lib/*.3dshapes/` (commit them with their `3d-src` script), the
  README banner `docs/banner/banner.svg` (commit it with the scripts it comes from),
  `hardware/assembly/espion-cam-mechanics.step` (commit it with the enclosure's scripts and the
  assembly that took it) and `firmware/bootloader/bootloader.bin` with its SHA-256 (commit it
  with its build script).
- Keep changes small and focused.
- Before finishing, for every affected part:
  - `cargo fmt` (root for the workspace, and in each touched firmware crate)
  - `cargo clippy` (`--workspace --all-targets` at the root; plain `cargo clippy --release`
    in a firmware crate)
  - the build (and `cargo test --workspace` for host/shared crates)
  - for hardware: `kicad_check` (ERC, drawing rules, connectivity, footprints, fields,
    decoupling, pulls, BOM lines, rules, DRC with schematic parity, and for a board change
    track widths, return paths, return vias, decoupling and footprint placement and the
    `layout` constraints), with `klc` for changed library parts
  - for the KiCad toolkit: `bun test` in `.omp/extensions/kicad`
