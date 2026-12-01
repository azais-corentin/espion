#!/usr/bin/env python3
"""Test hooks of the poc-p4-stream camera stream service (src/stream/diag.rs, UDP 5010).
Python standard library only. The socket is bound to the link-local address of one interface
(by default the one the board answers a ping on), so nothing leaves elsewhere.

  streamdiag.py mark            start a measurement window (CPU accounts, network counters)
  streamdiag.py report          the board's report since the mark, one key=value per line
  streamdiag.py irq             each interrupt handler's calls and cycles since the mark
  streamdiag.py net             the send path since the mark: chunk copies, driver cycles
  streamdiag.py path            the frame path since the mark: prefetch, encode set-up, wake, end
  streamdiag.py prefetch N      cache prefetch mode N for the PSRAM reads (src/prefetch.rs)
  streamdiag.py fault 1|2       the next mode change fails: 1 sensor bus, 2 no first frame
  streamdiag.py stall           sensor stream off behind the receiver's back
  streamdiag.py done            the board logs "stream: host done" (board-run.sh stops on it)
  streamdiag.py garbage N       N malformed datagrams to the camera port 5009, back to back
  streamdiag.py small N         the next N JPEG encodes get a 4 KiB output (OutputTooSmall)
  streamdiag.py encodeonly 1|0  JPEG files made and dropped, not sent (1), or sent again (0)
  streamdiag.py autoload 1|0    L1 data autoload over each chunk core 1's detector reads
  streamdiag.py jcheck N        the next N JPEG frames encoded a second time in the other form
                                (whole frames: in random bands; live encodes: whole), compared
  streamdiag.py check           that comparison's counts since the last jcheck
"""

import argparse
import os
import socket
import sys

DIAG_PORT = 5010
CAM_PORT = 5009


def link_local(iface):
    """The link-local IPv6 address of `iface`, from /proc/net/if_inet6."""
    with open("/proc/net/if_inet6") as f:
        for line in f:
            addr, _idx, _plen, scope, _flags, name = line.split()
            if name == iface and scope == "20":
                return socket.inet_ntop(socket.AF_INET6, bytes.fromhex(addr))
    sys.exit(f"no link-local address on {iface}")


def find_iface(board):
    """The first interface with a link-local address on which `board` answers an ICMPv6 echo
    (an unprivileged ping socket: net.ipv4.ping_group_range must hold the user's group)."""
    with open("/proc/net/if_inet6") as f:
        names = dict.fromkeys(l.split()[5] for l in f if l.split()[3] == "20")
    for name in names:
        try:
            with socket.socket(socket.AF_INET6, socket.SOCK_DGRAM, socket.IPPROTO_ICMPV6) as s:
                s.settimeout(0.3)
                s.sendto(b"\x80\0\0\0\0\0\0\x01", (board, 0, 0, socket.if_nametoindex(name)))
                s.recv(64)
                return name
        except OSError:
            continue
    sys.exit(f"{board} answers a ping on no interface; name one with --iface")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    p.add_argument("--iface", help="default: the interface the board answers a ping on")
    p.add_argument("--board", default="fe80::82f1:b2ff:feda:e467", help="the board's link-local address, the EUI-64 of its MAC (default: the bench board, 80:f1:b2:da:e4:67)")
    p.add_argument(
        "command",
        choices=[
            "mark",
            "report",
            "irq",
            "net",
            "path",
            "strips",
            "prefetch",
            "fault",
            "stall",
            "done",
            "garbage",
            "small",
            "encodeonly",
            "autoload",
            "jcheck",
            "check",
        ],
    )
    p.add_argument("arg", nargs="?", default="")
    args = p.parse_args()

    args.iface = args.iface or find_iface(args.board)
    scope = socket.if_nametoindex(args.iface)
    s = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    s.bind((link_local(args.iface), 0, 0, scope))
    s.settimeout(1.0)

    if args.command == "garbage":
        n = int(args.arg or "1000")
        for i in range(n):
            # Wrong magic, right magic with a wrong version, truncated, random bytes.
            d = [b"XX\x02\x20" + bytes(20), b"ES\x09\x20" + bytes(20), b"ES", os.urandom(64)][i % 4]
            s.sendto(d, (args.board, CAM_PORT, 0, scope))
        print(f"sent {n} malformed datagrams to port {CAM_PORT}")
        return

    cmd = {
        "mark": b"M",
        "report": b"R",
        "irq": b"I",
        "net": b"N",
        "path": b"P",
        "strips": b"T",
        "prefetch": b"A" + args.arg.encode(),
        "fault": b"F" + args.arg.encode(),
        "stall": b"S",
        "done": b"D",
        "small": b"C" + args.arg.encode(),
        "encodeonly": b"X" + args.arg.encode(),
        "autoload": b"L" + args.arg.encode(),
        "jcheck": b"J" + args.arg.encode(),
        "check": b"K",
    }[args.command]
    for _ in range(5):
        s.sendto(cmd, (args.board, DIAG_PORT, 0, scope))
        try:
            reply = s.recv(2048).decode(errors="replace")
        except socket.timeout:
            continue
        if args.command in ("report", "irq", "net", "path", "strips", "check"):
            print("\n".join(reply.split()))
        else:
            print(reply)
        return
    sys.exit("no answer from the board")


if __name__ == "__main__":
    main()
