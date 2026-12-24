# espion-bringup

An espion-cam board running `firmware/cam-p4`, from the host over Ethernet: firmware updates, the live
log, status and crash reports on one or all boards; and checks of the hardware, with checked
datagrams against the board's UDP echo and the LED boost under a current guard.

## Boards over Ethernet

```sh
espion-bringup update cam-p4.elf --board all   # --follow: then their logs
espion-bringup logs                # from boot on, across restarts, until Ctrl-C; --modules
espion-bringup status              # what runs, power, self-test; --checks lists them all
espion-bringup reboot              # runs the self-test again; --previous: the other slot's firmware
espion-bringup crash               # the saved crash report; --clear deletes it
espion-bringup level cam_p4::net debug   # until the next restart; `all`: every module
espion-bringup identify            # D1 flashes white and blue for 10 s
espion-bringup peek 0x4ff20000 8   # RAM and registers, read only
espion-bringup forget 78:74        # a board that is gone for good
```

`cargo run --release` in `firmware/cam-p4` builds, updates and follows the log in one go.

**Which boards.** `--board 78:74` (the end of the MAC, repeatable) or `--board all`; else
`ESPION_BOARDS`, the same separated by spaces or commas; else the only board found. With several found,
or an ending that fits two boards found or seen before, it stops. `--iface` looks on one interface,
`--addr` at one address.

**All boards.** They are updated at once, each on its own: one that fails doesn't stop the others. The
tool remembers the boards it has seen, and names one that doesn't answer as missing. Exit status 0
only if every board chosen runs the new image (`update`), or answered with no failed check (`status`).

**How an update ends** on each board:

| Result | Meaning |
|---|---|
| OK | The new image runs and was confirmed. Failed self-test checks are named |
| ROLLED BACK | The new image failed and the previous one runs again; with the crash report |
| REFUSED | Nothing changed; the reason follows |
| INTERRUPTED | The board restarted during the update, three times in a row. Nothing changed |
| OTHER BUILD | It runs an image that was not sent from here: somebody else updates it. Not confirmed |
| LOST | No answer for 100 s |
| MISSING | Known or named, but not found |

An image confirmed there already is not sent again.

**Files.** `$XDG_STATE_HOME/espion` (`~/.local/state/espion`) holds the boards seen and the ELF files of
the last 40 images sent, which turn crash reports into source lines. A board flashed over USB has its
ELF file there once the same file was given to `update`.

The protocol is [Board management](../../docs/protocol.md#board-management).

## Hardware checks

The firmware answers UDP echo (RFC 862) on port 7 at its IPv6 link-local address: every datagram goes
back to its sender unchanged, up to 1452 bytes of payload (a 1500-byte IPv6 packet). These commands
find the boards that way, then load the link with checked datagrams for a short, bounded time.

## Usage

```sh
# The boards on the link (or on one interface), each with the MAC its address is made from.
espion-bringup find [--iface IF] [--timeout-ms 1000]
# Checked datagrams for up to 30 s at a set rate: PASS or FAIL.
espion-bringup soak --addr fe80::…%IF [--secs 30] [--rate 50] [--sizes 64..1452]
# Short soaks at rising rates up to the first loss or corruption.
espion-bringup ramp --addr fe80::…%IF [--start 20] [--step 10] [--max 90] [--secs-per-step 3] [--sizes 64..1452]
```

Against a board on the router's LAN port, seen through `eth0`:

```sh
$ espion-bringup find
fe80::32ed:a0ff:fe12:3456%eth0  MAC 30:ed:a0:12:34:56
$ espion-bringup ramp --addr fe80::32ed:a0ff:fe12:3456%eth0
$ espion-bringup soak --addr fe80::32ed:a0ff:fe12:3456 --iface eth0 --rate 40
```

Choose the soak's rate from `ramp`'s highest clean rate rather than guessing it. Exit status:
0 for PASS (`soak`), a clean rate found (`ramp`) or a board found (`find`); 1 otherwise; 2 for
a bad argument.

### Addresses need their interface

The board's only address is link-local: `fe80::` and the modified EUI-64 of its MAC
(`espion_proto::cam::link_local`). A link-local address names a link, not a host, so each one
needs the interface it is reached through: as a scope (`fe80::…%eth0`, or the interface's
index) or with `--iface eth0`. An address without either is refused. `--addr` also takes a
port (`[fe80::…%eth0]:7`); without one it is 7.

`find` sends a datagram with a random nonce to `[ff02::1%IF]:7` (all nodes on the link) on
each interface with a link-local address (only `--iface` when given) and lists every address
that echoes it back. The MAC is read back from the address when its interface id is a
modified EUI-64 (`ff:fe` in the middle), as the board's is; any other id is listed without one.
A firewall that tracks connections drops answers to a datagram sent to a multicast group, so
the nodes that answer an ICMPv6 echo request to the same group (where unprivileged ICMP
sockets are allowed) are also sent the nonce on their own address; those answers pass.

## The soak

A send thread paces datagrams at `--rate`; a receive thread checks every echo. The rate counts
UDP payload bits, not the Ethernet frames around them. Each datagram carries a 20-byte header
(magic `EBS1`, a run id, its sequence number, its length and a check of those) and a payload
from a pseudo-random generator keyed by the run id and the sequence number. Its size is drawn
from `--sizes` the same way. So every echo is checked byte for byte without keeping a copy,
and an echo of another run counts as corrupt.

Once a second it prints the rates sent and received, the datagrams of that second, the counts
so far (lost: sent more than a second ago and not back yet; corrupt; out of order; duplicates)
and the round-trip time min/mean/max of that second's echoes. Then a summary, and:

- **PASS**: 0 corrupt and 0 lost, once the last datagram has had 0.5 s to come back.
- **FAIL** with the reasons: the corrupt count with the first corrupt datagram's sequence
  number and its first differing byte (a damaged header is reported as such: its sequence
  number can't be trusted, and that datagram also counts as lost); the lost count; "port
  unreachable" when nothing listens on the address; a send or receive error.

A rate the board can't sustain shows up as loss, and the report says so. When this computer
dropped datagrams on a full receive buffer during the soak (`Udp6RcvbufErrors` in
`/proc/net/snmp6`, a count over all of its sockets), the report adds it. When this computer
sent less than 95 % of the rate asked for, the summary notes it: that limit is the host's.
Out-of-order echoes and duplicates are counted and shown but do not fail the soak.

**A soak lasts at most 30 s** (`--secs` above 30 is refused) and a ramp at most 30 s in all,
its steps' drains included: the ramp stops at the cap and says so. On a 100 Mbit/s link the
payload rate tops out below the line rate: each datagram also costs 86 bytes of UDP, IPv6 and
Ethernet framing, so about 89.8 Mbit/s for the default sizes' mean of 758 bytes and 94.4 Mbit/s
for 1452-byte datagrams.

### The board's side

The board logs its own EMAC counters (missed frames, overflows, receive descriptor errors) and
its echo counters in every status line and at the end of each soak; read them with
`espion-bringup logs` next to the soak. A host-side loss with clean board counters points at the
link or the host, a loss the board counted points at the board.

## The boost

`espion-bringup boost --addr fe80::…%IF` drives the LED boost of a board running cam-p4's
`boost-test` image (UDP 5010, `firmware/cam-p4/README.md`, "Boost test") with an FNIRSI
FNB48S/FNB48P (USB 2e3c:0049, read over Linux hidraw; `--meter PATH`, or `none` to run without a
guard) between the board and its USB supply. Commands come from stdin, one per line:

| Command | Board |
|---|---|
| `duty <fraction>` | ramps up to the duty (from off it starts at 0.15) |
| `start` | FW-8's start from shutdown: steady high at once |
| `off` | `BST_EN` low |
| `quit` (or end of input) | off, and the session ends |

The first 2 s, with the boost off, give the baseline input current. Every meter sample after
that is held against a limit: the baseline plus `--hold-rise-ma` (40) when off or holding a set
point, plus `--ramp-rise-ma` (150) while ramping and for 0.5 s after, and `--start-peak-ma`
(1600) in the first second of a `start`. Two samples in a row above it turn the boost off and
refuse every further `duty` and `start`. Every 0.5 s a line shows the board's state, duty and
`LED_K` reading and the input current; a `start` also prints its input peak and charge. The
session queries the board every 50 ms: the board turns the boost off after 3 s without a command.

`--plot 127.0.0.1:8766` also serves a live page there: `LED_K` and the input current against
time (one point per board reply, 20 a second), the last 2 s's minimum, mean and maximum, the
sense pin, the boost's state, and buttons for `off`, the duties and `start` that go through the
same guard. A dashed line is the `LED_K` to expect: the bank follows the set point up and bleeds
through the feedback divider and the LED string into the sense divider, and `LED_K` follows the
bank on the first board's meter curve (`plot.html`; unknown until the boost has been on). The
page keeps the session open: end it with `quit` on stdin.

A file fed through `tail -f` lets another program send the commands:

```sh
: > /tmp/boost.cmd; tail -f /tmp/boost.cmd | espion-bringup boost --addr fe80::…%eth0
echo "duty 0.5" >> /tmp/boost.cmd
```

## Tests

`cargo test -p espion-bringup`: the pattern and its checker (every size, a flipped bit at every
offset, a cut or grown echo, another run), the MAC from a link-local address, the address
parsing, and soaks and ramps on loopback against `responder` (an echo service on `[::1]`, port
of the system's choice) clean, flipping a byte of every Nth datagram, flipping a header byte,
dropping every Nth datagram and with nothing listening. They take under 2 s. The boost's
current guard (a short while holding, a single spike, the charging current against the current
limit while ramping, a hard start's peak and its return), its reply parsing and the meter's
report decoding have unit tests. `find` and `boost` need a real link and board and have no test.

`tests/updates.rs` runs updates, rollbacks, restarts and the log against simulated boards on loopback
(`fake`: the firmware's own `espion-ota` behind the protocol, with its simulated flash and bootloader):
lost and repeated datagrams, images that panic, never answer or don't fit the board, several boards
with one failing and one missing.
