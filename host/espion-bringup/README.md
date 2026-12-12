# espion-bringup

Ethernet checks of an espion-cam board running the bring-up firmware (`firmware/cam-p4`). The
firmware answers UDP echo (RFC 862) on port 7 at its IPv6 link-local address and nothing else:
every datagram goes back to its sender unchanged, up to 1452 bytes of payload (a 1500-byte IPv6
packet). This tool finds the boards, then loads the link with checked datagrams for a short,
bounded time.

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
its echo counters over USB, in every status line and at the end of each soak; read them with
`espflash monitor` next to the soak. A host-side loss with clean board counters points at the
link or the host, a loss the board counted points at the board.

## Tests

`cargo test -p espion-bringup`: the pattern and its checker (every size, a flipped bit at every
offset, a cut or grown echo, another run), the MAC from a link-local address, the address
parsing, and soaks and ramps on loopback against `responder` (an echo service on `[::1]`, port
of the system's choice) clean, flipping a byte of every Nth datagram, flipping a header byte,
dropping every Nth datagram and with nothing listening. They take under 2 s. `find` needs a
real link and has no test.
