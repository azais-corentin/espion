# Timing

Goal: every camera starts its exposure at the same instant (target ≤ 1 µs between boards), and every packet
carries a frame number and a capture time that mean the same on every board.

```mermaid
flowchart LR
  GM["grandmaster board<br/>(elected, BMCA)<br/>EMAC PTP clock"] -- "Sync, Follow_Up, Announce<br/>(UDP multicast)" --> SL["slave board<br/>EMAC PTP clock<br/>disciplined by statime"]
  SL -- "Delay_Req" --> GM
  GM -- "Delay_Resp" --> SL
  SL -- "PPS (EMAC → GPIO)" --> SV["P4 PPS servo:<br/>network ↔ P4 local time<br/>(ETM capture)"]
  SV -- "XVS (timer alarm at T(k), ETM)" --> S[OV9281]
  S -- STROBE --> LED[LED gate]
```

The grandmaster also drives its own XVS through its own PPS servo, like every other board.

## 1. Network time (PTP over Ethernet)

- **Protocol**: IEEE 1588-2019 (PTPv2.1), run by [statime](https://github.com/pendulum-project/statime) as an
  ordinary clock. End-to-end delay mechanism, UDP multicast, event port 319, general port 320: IPv4 to
  224.0.1.129 (IGMP) on the product's DHCP network, or IPv6 link-local to `ff02::181` (MLD), which
  `cam-p4` runs between the boards; the timestamp matching handles both. Domain 0.
- **Clock**: each board's PTP clock is the EMAC system time. It advances by a sub-second increment on every
  tick of its reference clock, the 40 MHz crystal or PLL_F80M (12.5 ns), chosen by
  `HP_SYS_CLKRST_EMAC_PTP_REF_CLK_SRC_SEL` (TRM chapter 11). The firmware runs PLL_F80M with **binary
  rollover** (sub-seconds in units of 2⁻³¹ s) and an increment of 28 units (13.04 ns), the shortest that
  leaves 3 % of steering room: binary rollover is the one whose PPS gives regular rates above 1 Hz
  (section 2). statime steers its rate through the addend register and steps it when the offset is large.
  Measured on the ESP32-P4-ETH (`firmware/poc-p4-stream/README.md`, "Measured: PTP clock checks"): the rate within ±0.2 ppm
  of the SYSTIMER at the nominal addend and at ±100 ppm off it; a step lands 2 to 10 increments short of
  the asked offset, a constant per configuration.
- **Timestamps**: the EMAC stamps Sync and Delay_Req in hardware at the MII, on send and receive, so software
  latency never enters the offset. RX stamps only PTP messages (the MAC's message filter, `SNAPTYPSEL` 1):
  stamping every received frame locked the RX path up after RX FIFO overflows on the dev board.
- **Network time** is the current grandmaster's PTP time; on the wire, `u64` ns ([protocol.md](protocol.md)).
- **Rates** (start values, tune on hardware): Announce 1 Hz, Sync 8 Hz (two-step), Delay_Req 8 Hz.
- **CPU**: statime computes in f64, in software on the P4: with its Kalman filter its longest call measured
  635 000 cycles (1.6 ms) alone and 1.44 million (3.6 ms) beside the camera stream. On `cam-p4` that held
  up the executor that sends the blobs: 1 to 3 % of one board's frames came too late for their set.
- **Steering**: so `cam-p4` replaces that filter by a PI controller (`firmware/cam-logic/src/steering.rs`): the longest call
  is 1.4 ms (the port's, not the filter's), the frames too late 0.1 %, and a board is locked 5 s after its start instead of 13. It also drops
  the samples that can't be right: about once a minute a TX stamp is 10 to 35 µs late (seen on two slaves
  at once for one Sync; cause not known), which put the clock 1 to 3 µs off for seconds.

### Grandmaster election (BMCA, with failover)

No host is involved: the boards elect a grandmaster with PTP's Best Master Clock Algorithm. To validate:

1. Every board advertises the same dataset (priority1 128, clockClass 248, clockAccuracy unknown, priority2
   128), so BMCA picks the **lowest clockIdentity** (derived from the EMAC MAC).
2. **Joining doesn't disrupt**: a booting board's clock starts at 0, so it runs slave-only, with
   priority1 255 (statime's slave-only port still compares itself with the announced clock, and would not
   follow a higher identity), until its clock has settled on the grandmaster's (3 reports a second apart
   within 1 µs) or it has heard no Announce for 10 s with its link up, longer than an election takes.
   Then it is eligible (128). A board with an unsynced clock never takes over a running timescale.
3. **A lower identity takes over** once it has settled: its clock then has the common time, so frame numbers
   and times go on, and the others see 1 to 2 µs for some seconds.
4. **The timescale continues**: when the grandmaster disappears, BMCA picks a new one among the eligible
   boards. Its clock keeps its last corrected rate (holdover), so frame numbers and capture times
   continue without a jump; the error grows only with that rate's drift until the others lock to it. On a cold
   start (no eligible board was locked), the winner's free-running clock starts a new timescale.
5. A slave whose grandmaster changes keeps its clock and re-locks. A large offset makes statime step the
   clock; the PPS servo sees the step and restarts (section 2).

statime 0.4 fixes the priorities and slave-only when the instance is created, so `cam-p4` has two
instances and moves its port from the joining one to the other (`firmware/cam-p4/src/sync/port.rs`). Rule 3 without the
takeover (a grandmaster with a better priority2) would need a statime change. The clock's
steering starts from the rate the clock has, so a new master goes on at the learnt rate.

A board counts as locked from the first time it settles until its offset passes 5 µs or it has been
without a master for 12 s. In 5 µs a marker at 10 m/s moves 0.05 mm.

Measured on three boards (2026-12-24): with the grandmaster restarted, the other two went on without a
frame lost, late or unlocked, and the restarted board was locked again 5 s after its boot and then took over
again. When every board starts at once, they are locked within 20 s: 10 s of listening, then the election.

espion-sync only listens, as a slave-only clock, and reports the current grandmaster and each
board's state.

### Network

- An unmanaged switch doesn't correct for the time frames spend inside it. Sync and Delay_Req are small, and
  the boards' ports carry only PTP and broadcast traffic (the centroid streams converge on the host's port),
  so PTP frames rarely wait behind full-size frames. The steering drops those that do.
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
- TG1 timer 0 is both the capture counter and the one that fires XVS (section 3), so no other clock and no
  relation to SYSTIMER is needed. It and the PTP clock run from the same crystal: their ratio is exactly the
  rate statime set last. So one captured edge ties network time to the counter, with no fit over a window; the
  next edge, 1/16 s later, replaces it and checks it. Measured on the boards: each edge within one 25 ns tick of where
  the one before put it. The servo locks after 8 such edges; an edge more than 2 µs off (a PTP step) starts
  it again.

## 3. Frame trigger (P4 → OV9281 XVS)

- Frame `k` fires at network time `T(k) = T0 + ⌊k · 10⁹ / 120⌋ ns = T0 + ⌊k · 25 000 000 / 3⌋ ns`. Computing
  from `k`, rather than adding a rounded period, avoids drift. `T0` (the frame epoch) comes from espion-sync
  in a **FrameEpoch** message; default network time 0.
- `T0` is 0 today: the FrameEpoch message is not implemented.
- XVS rises by hardware: TG1 timer 0's alarm at `T(k)` sets the GPIO through ETM (user decision 2026-12-24,
  instead of an RMT edge schedule: the alarm is on the very counter that captures the PPS). Software only
  sets the next alarm, within the frame period before it. If it is late, that frame is left out and
  the next one is on time; it never moves an edge. It lowers XVS afterwards, which triggers nothing.
- The OV9281 runs in external trigger mode: each XVS edge starts one exposure, after a latency `L` that is
  constant per sensor setup. The P4 measures it on every frame: the alarm restarts TG1 timer 1 through ETM and
  STROBE's rising edge captures it. Measured on three boards at 640×400: 792.28 to 792.35 µs, three
  25 ns ticks apart at most on one board.
- The sensor takes a trigger only once it is done with the frame before, which limits the exposure: 3.47 ms at
  640×400, 0.98 ms at 1280×800 ([the driver's README](../firmware/ov9281/README.md#external-trigger-fsin-snapshot)).
- Only the 120 Hz modes are triggered. In others the sensor runs free and its frames carry no `sync`.
- **Capture time** in each packet is the network time of mid-exposure: `T(k) + L + exposure / 2`. In
  the camera stream it travels in `FrameBlobs::sync` (protocol 10) with `k` and whether the board was
  locked ([protocol.md](protocol.md), "`0x23` FrameBlobs").
- Until both the PTP clock and the PPS servo are locked, frames carry `locked: false` and the host doesn't use
  them for triangulation. If the common time starts over (every board restarted), the host drops its tracks
  and goes on with the new time once no locked board is left on the old one.

## 4. LED strobe and exposure

- Markers are passive retroreflectors, lit by the LED ring around the lens. Working range: a room (2–5 m).
- The ring is on only while `STROBE ∧ LED_EN`:
  - **STROBE** (OV9281 output) is high during exposure, so light matches exposure exactly on every board with
    no firmware timing.
  - **LED_EN** (P4) is raised by hardware (ETM) with the XVS edge and dropped by STROBE's falling edge.
    Software arms it frame by frame, so a firmware that hangs leaves the LEDs dark.
  - One frame in 120 (`k % 120 == 119`, the same on every board, so no board sees another's light) is a
    **dark frame**: `LED_EN` stays low. It shows ambient IR (sun, lamps, reflections); its packet carries
    the `dark` flag and the host builds a mask from it.
- The light follows the exposure: STROBE starts with it and ends 4 lines before it, at most 0.5 ms after.
  Two boards with different exposures light the marker around different instants: `capture_ns` is the
  middle of each one's pulse.
- A new exposure is written to the sensor between two frames, 1.5 to 5.8 ms after an XVS. The next frame
  has it, pulse included ([measured](../firmware/ov9281/README.md#strobe)); written during an exposure, it
  would count for part of that frame.
- No continuous-on mode: bring-up and focusing use the strobed light. The automatic exposure stays between
  0.15 ms and **0.5 ms** of light (6 % LED duty at 120 Hz).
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
2. If it hears a grandmaster, it locks and becomes eligible. If it hears none for 10 s, it becomes eligible;
   BMCA elects the lowest clockIdentity, which starts the timescale.
3. The EMAC starts PPS; the P4 locks its PPS servo.
4. XVS starts at the next `T(k)` once a host asks for a 120 Hz mode.
5. espion-sync watches PTP and Status from every board and reports which are locked and their errors.

## Error budget (board to board)

| Source | Expected | Status |
|---|---|---|
| PTP offset (board ↔ grandmaster, hardware timestamps, unmanaged switch) | ≤ 0.5 µs; 13 ns timestamp step at PLL_F80M | As the boards report it, three on one switch, streaming video, 3 min: median 0.05 µs, 95 % within 0.14 µs, 0.24 µs at most (over 1 s; a single sample scatters by ±0.5 µs, which the controller averages). An asymmetric path would not show in it: **to check with a scope** |
| P4 PPS capture (ETM → timer capture) | ~1 timer tick | 25 ns: every edge within one tick of its forecast. The ETM round trip (225 to 250 ns, dev board) is the same on every board |
| P4 XVS edge placement (timer alarm, ETM) | 1 timer tick | 25 ns by design; to check with a scope |
| OV9281 trigger latency | 16388 XVCLK and 12 rows | 792.28 to 792.35 µs over three sensors: 0.075 µs |
| Grandmaster failover (holdover) | Grows with drift until slaves re-lock | 1 to 2 µs for some seconds, 3.5 µs at most seen |

To validate: probe the PPS test points of two boards at once (PTP alone), then XVS or STROBE (whole chain).
