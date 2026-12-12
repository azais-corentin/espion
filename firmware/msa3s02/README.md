# msa3s02

Driver for the MEMSensing MSA3S02 3-axis accelerometer (±2/4/8/16 g, 12-bit, 3.9–1000 Hz in
normal mode, one interrupt pin) over any `embedded-hal-async` I2C bus. On espion-cam it is U12
([docs/hardware/imu.md](../../docs/hardware/imu.md), firmware rules FW-19 and FW-20).

- `no_std`, no heap, no esp dependency: it builds and tests on the host.
- Soft reset, part ID check, range, output data rate and power mode, samples raw (12-bit,
  sign-extended) or in mg, and the interrupts: enable, INT1 mapping, status, the active
  (slope) detector and the axis that triggered it, latch mode and latch reset, INT1 level and
  output stage. `read_register` and `write_register` reach the rest (tap, freefall and
  orientation settings, offsets, axis swap and polarity).
- Low-power mode is not offered: the board runs the sensor in normal mode.

## Usage

```rust
use msa3s02::{
    ActiveConfig, ActiveDuration, Axes, Config, Interrupts, LatchMode, Msa3s02, Odr,
    PowerMode, Range, WAKE_UP_MS,
};

async fn run<I: embedded_hal_async::i2c::I2c>(
    i2c: I,
    mut delay: impl embedded_hal_async::delay::DelayNs,
) -> Result<(), msa3s02::Error<I::Error>> {
    let mut imu = Msa3s02::new(i2c);
    imu.soft_reset(&mut delay).await?;          // waits SOFT_RESET_WAIT_MS
    imu.verify_part_id().await?;                // 0x13
    imu.configure(Config { range: Range::G2, odr: Odr::Hz125, power: PowerMode::Normal })
        .await?;
    delay.delay_ms(WAKE_UP_MS + 8).await;      // wake-up, then one 125 Hz period
    let [_x, _y, _z] = imu.read_mg().await?;    // mg, sensor axes (datasheet p.32)

    // Bumps on INT1: active (slope) detection above 100 mg on any axis, 2 slopes in a row.
    imu.set_active(ActiveConfig {
        threshold: Range::G2.active_threshold(100),
        duration: ActiveDuration::Ms2,
    })
    .await?;
    imu.set_latch(LatchMode::Temporary50ms).await?;
    imu.enable_interrupts(Interrupts::ACTIVE, Axes::ALL).await?;
    imu.map_int1(Interrupts::ACTIVE).await?;
    // ...INT1 goes low (push-pull, active low after reset), then:
    if imu.int_status().await?.contains(Interrupts::ACTIVE) {
        let _first = imu.active_source().await?;
    }
    Ok(())
}
```

The crate-level doc has the same example; this one is compiled as a doc test too.

Bus recovery (FW-20: 9 SCL clocks with SDA released, then a STOP) is the caller's: it needs
the pins, not the I2C peripheral. Then `soft_reset`.

## Sources

MEMSensing MSA3S02 datasheet V1.0, May 2024
(<https://datasheet.lcsc.com/datasheet/pdf/17622eabedb09583cf1836f55c7a0a26.pdf>):

| What | Page |
|---|---|
| Sensitivity per range, zero-g offset | p.6 Table 3 |
| Wake-up 1 ms from power-down, start-up 3 ms from power off, ODR range | p.7 Table 4 |
| Power modes (suspend: registers readable, no acquisition) | §4.2 p.9 |
| 12-bit two's complement, MSB/LSB split, new-data status cleared by reading 0x02 or 0x0A | §4.3 p.10 |
| Bandwidth = ODR / 2, range codes | p.10 Tables 5, 6 |
| Interrupt modes (latch), clearing, mapping | §4.5.1–4.5.2 pp.11–12, Table 7 |
| INT1 level and output stage | §4.5.3 pp.12–13 |
| New-data and active (slope) interrupts | §4.5.4–4.5.5 p.13 |
| Register map and reset values | p.19 |
| Register descriptions: 0x00–0x0F | pp.20–21 |
| 0x10 ODR, 0x11 power mode, 0x16/0x17 enables, 0x19 mapping | pp.22–23 |
| 0x1A mapping, 0x20 INT1, 0x21 latch | p.24 |
| 0x27 active duration, 0x28 active threshold | p.25 |
| I2C address 0x62, f_SCL ≤ 400 kHz | p.28 Tables 12, 13 |
| Sensor axes | §8.2 p.32 |

Not in the datasheet, assumed by the driver (`[INFERENCE]` in the code):

- **Soft-reset time.** None given. `SOFT_RESET_WAIT_MS` = 5 ms: the 3 ms start-up time from
  power off plus 2 ms. Nor does it say whether the sensor acknowledges the write that resets
  it, so check the part ID after a reset rather than trusting that write's result.
- **Multi-byte reads.** The driver reads 0x02..=0x07 and 0x09..=0x0A each in one read, so the
  register address must auto-increment; whether the MSB part is held until read is not stated
  either.
- **Writes in suspend mode.** §4.2 says reading registers is the only operation supported
  there; after reset the sensor is in suspend mode (0x11 = 0xDE), so `configure` writes the
  power mode first when it selects normal mode.
- **ACTIVE_FIRST_X/Y/Z (0x0B).** p.21 describes each as "1: positive, 0: negative", like the
  sign bit; §4.5.5 says they record which axis triggered first. The driver reads a set bit as
  the axis.

## Checks

In this directory:

```sh
cargo fmt --check
cargo clippy --all-targets
cargo test                                                    # host: mock register file
cargo build --release --target riscv32imafc-unknown-none-elf  # ESP32-P4
cargo clippy --release --target riscv32imafc-unknown-none-elf
```

`tests/device.rs` runs the driver against a register-file mock of the sensor
(`tests/common`): sample decoding (sign, alignment, each range's scale), the register writes
of `configure` and of the reset, interrupt enables and INT1 mapping bits, status decoding,
latch and INT1 settings. Expected register values are written out from the datasheet, not
taken from the crate's tables.
