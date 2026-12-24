# esp32p4-emac-ptp

The IEEE 1588 system time of the ESP32-P4's Ethernet MAC (a Synopsys DWC GMAC): its reference
clock, the fine update through the addend, steps, the PPS0 output, and the decoding of the
timestamps the DMA writes into the 32-byte (enhanced) descriptors. `no_std`, no heap; it
depends only on the `esp32p4` 0.3 PAC (no esp-hal, esp-rtos or `critical-section`), whose
`EMAC_MAC` block stops before the PTP registers: they are reached through raw pointers at MAC
base + 0x700, at the offsets of ESP-IDF's register struct. Feature `statime`: `statime::Clock`
for `Clock` (statime 0.4, no default features).

The arithmetic (`Config`, `addend_at`, `ppt_of`, `Timestamp`, `Rollover`) builds and tests on
the host (`cargo test`); everything that touches a register is built for
`target_arch = "riscv32"` only (`cargo build --release --target riscv32imafc-unknown-none-elf
--features statime`). Used by `cam-p4` (`src/pps.rs`, `src/sync/`). `firmware/poc-p4-stream/README.md` ("PTP") holds
every board measurement this crate's documentation quotes.

## What it covers

| Item | What | Registers (offset from MAC + 0x700) |
|---|---|---|
| `Config::new(source, rollover)` | Reference clock (`Source::Xtal` 40 MHz or `Source::PllF80m` 80 MHz), rollover (`Digital`: ns, `Binary`: 2⁻³¹ s) and the shortest sub-second increment leaving `MIN_HEADROOM_PPM` (3 %) above the nominal addend; `with_increment`, `with_snapshot` | — |
| `Clock::start` (`unsafe`) | Reference clock selected and on, timestamping on (`Config::snapshot`: every received frame with `Snapshot::All`, `TSENALL`; or the DWC GMAC's PTP message filter with `Snapshot::Filter`; PTP version 2 over Ethernet, UDP/IPv4 and UDP/IPv6), fine update at the nominal addend, time loaded | `HP_SYS_CLKRST.PERI_CLK_CTRL01.EMAC_PTP_REF_CLK_SRC_SEL`; `TSCR` (0x00), `SSIR` (0x04), `TSAR` (0x18), `STSUR`/`STNUR` (0x10, 0x14) |
| `set_frequency_ppt`, `set_addend` | Rate from the nominal addend, in parts per trillion | `TSAR`, `TSCR.TSADDREG` |
| `pps_fixed(ctrl)` | PPS0's fixed mode, `PPSCTRL0` = 0..=15 (the GPIO matrix routes `EMAC_PTP_PPS`, signal 243, to a pad) | `PPSCR` (0x2C) |
| `Reader` (`Copy`) | `now`, `decode` (descriptor words 6 and 7), `frequency_ppt`, `steps`, the config; for the RX/TX paths and the reports | read only |
| `regs` | The offsets and bits, and raw `read`/`write` for checks | the block |

## The clock on the board

Measured on the Waveshare ESP32-P4-ETH (silicon rev 3.1), against the SYSTIMER over 1 s
windows:

- **Rate:** within ±0.2 ppm of the SYSTIMER at the nominal addend in every configuration
  (PLL_F80M and XTAL, digital and binary), and at ±100 ppm off it.
- **Increments:** PLL_F80M 13 ns (digital) or 28 × 2⁻³¹ s = 13.04 ns (binary); XTAL 26 ns or
  56 × 2⁻³¹ s. The firmware runs PLL_F80M with binary rollover.
- **Steps** land 2 to 10 increments short of the asked offset, a constant per configuration
  (the update takes effect a few increments after the write); signs are right in both
  rollovers.
- **Reads** never go backwards across a second rollover.
- **PPS0:** in binary rollover `PPSCTRL0` = n ≥ 1 gives exactly 2ⁿ Hz, 50 % duty, its falling
  edge on each period boundary; 0 gives a short pulse each second (about 36 ns). In digital
  rollover only 0 is regular: n ≥ 1 gives bit 31 − n of the nanoseconds, cut short at every
  second. ESP-IDF's mapping of n to 2ⁿ⁻¹ Hz matches neither.
- **Absent:** flexible PPS. `PPSEN0` and `TRGTMODSEL0` in `PPSCR`, `PPS0INTR` and `PPS0WIDTH`
  read back 0 after any write; a DWC "start train" command acts as `PPSCTRL0` = 2. The target
  time registers (`TTSR`, `TTNR`) hold their writes.
- **Use `Snapshot::Filter`, not `All`, beside heavy RX traffic.** With every received frame
  stamped, the RX path of `poc-p4-stream` (threshold mode, its own rings) locked up after a
  burst of RX FIFO overflows in 2 of 3 runs; with `Snapshot::Filter { snap_type: 1, .. }`
  (PTPv2 Sync, Follow_Up, Delay_Req, Delay_Resp, Pdelay) it overflowed none in 3 runs
  (poc-p4-stream README, "PTP").
  `cam-p4` locked up with the filter too. What hangs is the DMA's flush of a frame without a free
  descriptor: set `dis_flush_recv_frames` in `DMAOPERATION_MODE` (`cam-p4`'s `src/net/eth.rs`).

## Who owns what

- The PTP block belongs to the one `Clock`; `Clock::start` is `unsafe` because it changes
  `HP_SYS_CLKRST` without a lock (esp-hal changes it in its critical section when drivers are
  created), so call it at start-up, after the EMAC's clocks are on.
- The descriptor timestamps belong to the Ethernet driver's rings (`cam-p4`'s
  `src/net/eth.rs`); this crate only decodes them.

## Sources

- ESP32-P4 TRM v1.0, chapter 55 (EMAC: the system time registers, the descriptors' words 4
  to 7); the PPS control, the flexible-PPS registers and the auxiliary snapshot are not in it.
- ESP-IDF master of 2026-12-01: `components/soc/esp32p4/register/hw_ver3/soc/
  emac_ptp_struct.h`, `esp_hal_emac` `emac_hal.c` and `emac_ll.h` (clock select:
  0 = XTAL, 1 = PLL_F80M), `soc/esp32p4/include/soc/gpio_sig_map.h`
  (`EMAC_PTP_PPS_PAD_OUT_IDX` 243).
- Synopsys DWC Ethernet MAC (GMAC) databook conventions for the fields the TRM leaves out,
  marked `[INFERENCE]` in the code.
