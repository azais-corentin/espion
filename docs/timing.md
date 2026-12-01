# Timing

Goal: every camera starts its exposure at the same instant (target ≤ 1 µs between boards), and every packet
carries a frame number and a capture time that mean the same on every board.

```mermaid
flowchart LR
  GM["grandmaster board<br/>(elected, BMCA)<br/>EMAC PTP clock"] -- "Sync, Follow_Up, Announce<br/>(UDP multicast)" --> SL["slave board<br/>EMAC PTP clock<br/>disciplined by statime"]
  SL -- "Delay_Req" --> GM
  GM -- "Delay_Resp" --> SL
  SL -- "PPS (EMAC → GPIO)" --> SV["P4 PPS servo:<br/>network ↔ P4 local time<br/>(ETM capture)"]
  SV -- "XVS (RMT edges at T(k))" --> S[OV9281]
  S -- STROBE --> LED[LED gate]
```

The grandmaster also drives its own XVS through its own PPS servo, like every other board.

## 1. Network time (PTP over Ethernet)

- **Protocol**: IEEE 1588-2019 (PTPv2.1), run by [statime](https://github.com/pendulum-project/statime) as an
  ordinary clock. End-to-end delay mechanism, UDP multicast, event port 319, general port 320: IPv4 to
  224.0.1.129 (IGMP) on the product's DHCP network, or IPv6 link-local to `ff02::181` (MLD), which
  `poc-p4-stream` runs against ptp4l; the timestamp matching handles both. Domain 0 by default;
  configurable so the rig can share a LAN with other PTP gear.
- **Clock**: each board's PTP clock is the EMAC system time. It advances by a sub-second increment on every
  tick of its reference clock, the 40 MHz crystal or PLL_F80M (12.5 ns), chosen by
  `HP_SYS_CLKRST_EMAC_PTP_REF_CLK_SRC_SEL` (TRM chapter 11). The firmware runs PLL_F80M with **binary
  rollover** (sub-seconds in units of 2⁻³¹ s) and an increment of 28 units (13.04 ns), the shortest that
  leaves 3 % of steering room: binary rollover is the one whose PPS gives regular rates above 1 Hz
  (section 2). statime steers its rate through the addend register and steps it when the offset is large.
  Measured on the ESP32-P4-ETH (`firmware/poc-p4-stream/README.md`, "PTP checks"): the rate within ±0.2 ppm
  of the SYSTIMER at the nominal addend and at ±100 ppm off it; a step lands 2 to 10 increments short of
  the asked offset, a constant per configuration.
- **Timestamps**: the EMAC stamps Sync and Delay_Req in hardware at the MII, on send and receive, so software
  latency never enters the offset. RX stamps only PTP messages (the MAC's message filter, `SNAPTYPSEL` 1):
  stamping every received frame locked the RX path up after RX FIFO overflows on the dev board.
- **Network time** is the current grandmaster's PTP time; on the wire, `u64` ns ([protocol.md](protocol.md)).
- **Rates** (start values, tune on hardware): Announce 1 Hz, Sync 8 Hz (two-step), Delay_Req 8 Hz.
- **CPU**: statime computes in f64, in software on the P4: with its Kalman filter its longest call measured
  635 000 cycles (1.6 ms) alone and 1.44 million (3.6 ms) beside the camera stream, with its basic filter
  338 000 (0.84 ms). Run it where such a stall delays nothing time-critical (not on the executor of the
  encode and send tasks), or with the basic filter.

### Grandmaster election (BMCA, with failover)

No host is involved: the boards elect a grandmaster with PTP's Best Master Clock Algorithm. To validate:

1. Every board advertises the same dataset (priority1 128, clockClass 248, clockAccuracy unknown, priority2
   128), so BMCA picks the **lowest clockIdentity** (derived from the EMAC MAC).
2. **Joining doesn't disrupt**: a booting board advertises clockClass 255 (slave-only) until it has locked to
   a grandmaster, or has heard no Announce for the receipt timeout (3 intervals, 3 s). Then it becomes
   eligible (248). A board with an unsynced clock never takes over a running timescale.
3. **No preemption**: the grandmaster advertises priority2 127, so a board with a lower clockIdentity that joins
   later doesn't take over.
4. **The timescale continues**: when the grandmaster disappears, BMCA picks a new one among the eligible
   boards. Its clock keeps its last corrected rate (holdover), so frame numbers and capture times
   continue without a jump; the error grows only with that rate's drift until the others lock to it. On a cold
   start (no eligible board was locked), the winner's free-running clock starts a new timescale.
5. A slave whose grandmaster changes keeps its clock and re-locks. A large offset makes statime step the
   clock; the PPS servo sees the step and restarts (section 2).

espion-sync only listens, as a slave-only clock (clockClass 255), and reports the current grandmaster and each
board's state. statime 0.4 fixes clockClass and the priorities when the instance is created and has no way
to change them at runtime, so rules 2 and 3 need a statime change (upstream, or a patched copy).

### Network

- An unmanaged switch doesn't correct for the time frames spend inside it. Sync and Delay_Req are small, and
  the boards' ports carry only PTP and broadcast traffic (the centroid streams converge on the host's port),
  so PTP frames rarely wait behind full-size frames. statime's filter drops the outliers that do.
- If queuing shows in the offsets: send Delay_Req as unicast, use a lower-latency switch (1 Gbit/s uplinks),
  or a switch with a PTP transparent clock.
- Not through a router: a home router forwarding multicast in software delayed host → board multicast by
  280 µs to 17.5 ms (352 µs median) against 113 to 236 µs unicast; statime never converged there (path
  delay about 250 µs ± 30 to 100 µs, about two steps a second). Its mechanics (BMCA, failover, every event
  message stamped) worked.

## 2. PTP clock → P4 local time (PPS)

- The EMAC drives a **PPS** output from its PTP clock onto a GPIO with a test point. With binary rollover,
  `PPSCTRL0` = n gives exactly 2ⁿ Hz, 50 % duty, its **falling edge on each period boundary** (2 Hz to
  32 768 Hz measured); the firmware runs **16 Hz** (n = 4). With digital rollover only 1 Hz is regular (a
  short pulse whose rising edge is on the second); faster settings follow a bit of the nanosecond counter,
  cut short at every second. **No flexible PPS**: the DWC GMAC's pulse-train registers (`PPSEN0`,
  `PPS0INTR`, `PPS0WIDTH`) are absent on the P4, so the PPS can't make XVS itself (section 3).
- **The P4 captures PPS edges in hardware through ETM**: the GPIO edge event triggers a timer capture, so
  interrupt latency doesn't matter. esp-hal 1.2.2 has no ETM driver on the P4; `firmware/esp32p4-etm`
  drives it at the PAC level. From the TRM (chapters 14, 16, 17 and 59) and the board:
  - SYSTIMER has no capture task; it only emits compare events.
  - Both timers of each timer group have a capture task (`TGn_TASK_CNT_CAP_TIMERx`). esp-rtos uses TG0
    timer 0 for its alarm, so **TG1 timer 0** (and TG1 timer 1) are free: 25 ns at best (PLL_F80M / 2;
    the divider is at least 2), and one latch per timer, which software reads share. A rising and a
    falling edge captured on the same timer overwrite each other unless the CPU reads between.
  - **MCPWM capture** is the alternative: three 32-bit capture registers per unit, 6.25 ns at 160 MHz, fed
    straight from a pin or by an ETM task. esp-hal has no MCPWM driver for the P4 either.
  - Measured on the ESP32-P4-ETH: **a GPIO ETM event fires on a pad the EMAC drives** as PPS output (every
    edge captured through that pad's own input), and the ETM round trip TG1 alarm → GPIO toggle task →
    pad → GPIO event → TG1 capture takes 9 to 10 ticks of 25 ns (225 to 250 ns), constant to one tick.
    The camera board's loop-back of PPS into GPIO33 through R34 ([hardware/mcu.md](hardware/mcu.md)) is a
    second path, not needed.
- The P4 fits `network ↔ local time` (offset + rate) over a sliding window of edges, where local time is
  the counter that captured them (TG1 timer 0 or the MCPWM capture timer). The XVS schedule below is in
  SYSTIMER time, so the servo also needs the relation between that counter and SYSTIMER. It is fixed: a
  SYSTIMER comparator's ETM event captured on TG1 measured exactly 2.5 TG1 ticks per SYSTIMER tick (0 ppb
  over 1 s, residual 0 to 25 ns), so one such capture at start-up gives the offset.
  All these clocks derive from the 40 MHz crystal, so their ratios change only when statime steers the PTP
  clock. A PTP step shows as a PPS phase jump: the servo drops its window and re-acquires.

## 3. Frame trigger (P4 → OV9281 XVS)

- Frame `k` fires at network time `T(k) = T0 + ⌊k · 10⁹ / 120⌋ ns = T0 + ⌊k · 25 000 000 / 3⌋ ns`. Computing
  from `k`, rather than adding a rounded period, avoids drift. `T0` (the frame epoch) comes from espion-sync
  in a **FrameEpoch** message; default network time 0.
- The P4 converts `T(k)` to local time with the PPS fit and schedules XVS edges with its RMT (a linear edge
  schedule in SYSTIMER time, refreshed on every fit update, as in esp-wifi-sync's `wave.rs`).
- The OV9281 runs in external trigger mode: each XVS edge starts one exposure, after a latency `L` that is
  constant per sensor setup. The P4 measures `L` by capturing STROBE's rising edge through ETM (also flags XVS
  edges with no exposure); a scope on XVS and STROBE cross-checks it. The capture counters are those of
  section 2: on TG1 timer 0 the STROBE and PPS captures share its one latch, and one overwrites the other
  unless the CPU reads between them; MCPWM capture has three registers per unit.
- **Capture time** in each packet is the network time of mid-exposure: `T(k) + L + exposure / 2`. In
  the camera stream it travels in `FrameBlobs::sync` (protocol 10) with `k` and whether the board was
  locked ([protocol.md](protocol.md), "`0x23` FrameBlobs").
- Until both the PTP clock and the PPS servo are locked, packets carry `SyncState::Acquiring` and the host
  doesn't use them for triangulation.

## 4. LED strobe and exposure

- Markers are passive retroreflectors, lit by the LED ring around the lens. Working range: a room (2–5 m).
- The ring is on only while `STROBE ∧ LED_EN`:
  - **STROBE** (OV9281 output) is high during exposure, so light matches exposure exactly on every board with
    no firmware timing.
  - **LED_EN** (P4) goes low for one **dark frame every N frames** (N from Config). Dark frames show ambient
    IR (sun, lamps, reflections); the P4 builds a mask from them, and their packets carry a `dark` flag.
- No continuous-on mode: bring-up and focusing use the strobed light. Default exposure **500 µs** = 6 % LED
  duty at 120 Hz.
- Firmware caps exposure at **0.5 ms** and drops `LED_EN` after any lit pulse longer than the
  exposure cap plus the 50 µs STROBE-versus-exposure tolerance
  ([hardware/firmware-rules.md](hardware/firmware-rules.md) FW-9). A hardware timeout in the gate
  ends each pulse a window after STROBE rises (the spread comes from U9's input threshold),
  whatever STROBE does; it only acts if firmware fails. Exposures longer than the timeout are lit
  only for the first part of the window. At full boost output the light per frame is limited to
  (Iout_max,low − I_dividers) / (I_LED max × fps), the boost's lower output bound minus the
  divider currents over the LED pulse current times the frame rate
  ([hardware/led.md](hardware/led.md#output-capability)).

## 5. Startup sequence

1. Link up, then IPv4 by DHCP. The board joins the PTP multicast group as slave-only.
2. If it hears a grandmaster, it locks and becomes eligible. If it hears none for 3 s, it becomes eligible at
   once; BMCA elects the lowest clockIdentity, which starts the timescale.
3. The EMAC starts PPS; the P4 locks its PPS servo.
4. XVS starts at the next `T(k)` after the frame epoch.
5. espion-sync watches PTP and Status from every board and reports which are locked and their errors.

## Error budget (board to board)

| Source | Expected | Status |
|---|---|---|
| PTP offset (board ↔ grandmaster, hardware timestamps, unmanaged switch) | ≤ 0.5 µs; 13 ns timestamp step at PLL_F80M | **To measure** (not measurable through a router: section 1) |
| P4 PPS capture (ETM → timer capture) | ~1 timer tick | 25 ns tick; ETM round trip 225 to 250 ns, constant to one tick (dev board) |
| P4 XVS edge placement (RMT) | ~1 RMT tick | To measure |
| OV9281 trigger latency jitter | Datasheet / scope | **To measure** |
| Grandmaster failover (holdover) | Grows with drift until slaves re-lock | To measure |

To validate: probe the PPS test points of two boards at once (PTP alone), then XVS or STROBE (whole chain).
