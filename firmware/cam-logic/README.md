# cam-logic

What `cam-p4` decides, without the hardware: no_std, no heap, no esp dependency, no `unsafe`.
`firmware/cam-p4` reads the registers and carries the decisions out.

|Module|What|Used by, in `cam-p4`|
|---|---|---|
|`budget`|The times of a triggered frame, from `XVS` to the next one, and the relations between them|`src/sync/trigger.rs`, `src/leds.rs`, `src/camera.rs`|
|`camera`|The camera settings a board takes (the checks of a `SetCamera`) and the strips it cuts their frames into; the simulated boards of `espion-sim` use the same|`src/stream`|
|`frames`|Which frame is triggered next, which reading of `STROBE` belongs to which, and which frame a picture is, through the trait `FrameHw`|`src/sync/trigger.rs`, `src/leds.rs`|
|`servo`|Network time against the capture timer, from the PPS edges; the frame schedule `T(k)` ([docs/timing.md](../../docs/timing.md))|`src/sync/trigger.rs`, `src/pps.rs`|
|`steering`|The controller that keeps a slave's PTP clock on its master's, and drops samples that can't be right|`src/sync/port.rs`|
|`lamp`|When the IR LEDs may light, how their supply is brought up and followed, and every fault that stops them, through the trait `LampHw` (FW-7, FW-9, FW-22)|`src/leds.rs`|
|`headroom`|The LED boost's duty from `LED_K` at the end of each pulse (FW-22, [led.md](../../docs/hardware/led.md#headroom-control))|`src/leds.rs`|
|`ring`|A byte ring of numbered records, each reader with its own place|`src/logs.rs`, `src/net/mgmt.rs`|

## The frame's times

`src/budget.rs` is the only place for a time that has to fit another one. Each relation is a
`const` assertion with its margin and what sets it, so a time that no longer fits, `espion-proto`'s
`LED_PULSE_MIN_NS` too, fails the build of this crate. A time that only one module uses, and that
depends on no other, stays in that module.

## Checks

In this directory:

```sh
cargo fmt --check
cargo clippy --all-targets
cargo test                                                    # host
cargo build --release --target riscv32imafc-unknown-none-elf  # ESP32-P4
```

The tests run the modules against models: `frames` against a simulated board (`src/sim.rs`) whose
sensor misses triggers and where something else takes the core for up to 3 ms between any two
accesses, `lamp` on the same board with its boost, bank and LED string, broken in each way it has a fault
for, `headroom` against the boost, the bank and the LED string
over their tolerances, `steering` against a crystal with the noise measured on the boards, `servo`
against a clock that runs fast or slow and is stepped.
