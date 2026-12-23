#!/usr/bin/env python3
"""Runs steps on a board with cam-p4's `led-test` (or `boost-test`) build, over UDP 5010.

usage: led_test.py fe80::…%IF STEP...
  "duty 0.85"        ramp the boost and wait until it holds
  "wait 2"           hold for that many seconds
  "up"               start the boost low, for `loop`
  "loop 500 1 30"    one burst with the headroom loop: pulse in us, pulses, frames per second;
                     up to 10 minutes of pulses, with the progress printed as it goes
  "single 500 40"    that many `loop` commands of one pulse each
  "flash 100 1 30"   one burst at the duty set
  "dark 100 1 30"    the same burst with the LEDs off
  "save NAME"        the kept frames, to NAME-dark.png and NAME-lit.png
  "off"              boost off
The boost goes off at the end, on an error and on Ctrl-C. The first step the board refuses ends
the run. The board's own limits (src/led.rs) hold whatever is sent. In a long burst, `LED_K` + duty
follow the string's voltage: `string` is its change since the third second (it falls as the LEDs warm).
"""

import re
import socket
import struct
import sys
import time
import zlib

PORT, PERIOD, WIDTH, HEIGHT = 5010, 800, 1280, 800


class Board:
    def __init__(self, addr: str):
        self.to = socket.getaddrinfo(addr, PORT, socket.AF_INET6, socket.SOCK_DGRAM)[0][4]
        self.sock = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)

    def ask(self, cmd: str, timeout: float = 0.5, tries: int = 4, prefix: bytes = b"") -> bytes:
        """Sends `cmd`; the reply that starts with `prefix`. Drops the late ones first."""
        for _ in range(tries):
            self.sock.setblocking(False)
            try:
                while True:
                    self.sock.recv(2048)
            except BlockingIOError:
                pass
            self.sock.sendto(cmd.encode(), self.to)
            end = time.monotonic() + timeout
            while (left := end - time.monotonic()) > 0:
                self.sock.settimeout(left)
                try:
                    reply = self.sock.recv(2048)
                except TimeoutError:
                    break
                if reply.startswith(prefix):
                    return reply
        raise SystemExit(f"no reply to `{cmd}`")

    def text(self, cmd: str, **kw) -> str:
        reply = self.ask(cmd, **kw).decode(errors="replace")
        if not reply.startswith("ok"):
            raise SystemExit(f"refused: {reply}")
        return reply

    def wait(self, seconds: float) -> str:
        """Keeps the board's 3 s watchdog fed."""
        end = time.monotonic() + seconds
        reply = self.text("ping")
        while time.monotonic() < end:
            time.sleep(0.1)
            reply = self.text("ping")
        return reply

    def burst(self, line: str) -> str:
        """One burst, sent once only: a repeat after a lost reply would light a second one."""
        _, count, fps = map(int, line.split()[1:])
        self.sock.sendto(line.encode(), self.to)
        start = last = time.monotonic()
        end = start + count / fps * 1.1 + 4
        shown, first = 0, None
        while (now := time.monotonic()) < end:
            # Fed twice a second; never in the first second, whose first pulse must be judged.
            if now - last > (1.0 if last == start else 0.5):
                self.sock.sendto(b"ping", self.to)
                last = now
            self.sock.settimeout(0.1)
            try:
                reply = self.sock.recv(2048).decode(errors="replace")
            except TimeoutError:
                continue
            if reply.startswith("ok"):
                return reply
            if not reply.startswith("run"):
                raise SystemExit(f"stopped: {reply}")
            m = re.search(r"duty=(\d+) in=(\d+)mV .* between=(\d+)mV judged=(\d+)", reply)
            if count > 2 * fps and m and int(m[4]):
                # A duty tick is 41 mV on +32V.
                string = int(m[1]) * 41 - int(m[2])
                if first is None and now - start > 4:
                    first = string
                shown += 1
                # Every second, or 60 lines in a longer burst.
                if shown % (2 * max(1, count // fps // 60)) == 0:
                    change = "" if first is None else f" string={string - first:+d}mV"
                    print(f"  {now - start:5.1f} s {reply[4:]}{change}", flush=True)
        raise SystemExit("the board did not answer at the end of the burst")

    def duty(self, fraction: float) -> str:
        ticks = round(fraction * PERIOD)
        self.text(f"duty {ticks}")
        for _ in range(100):
            reply = self.wait(0.1)
            if f"state=on duty={ticks} " in reply:
                return reply
            if "state=off" in reply:
                break
        raise SystemExit(f"the boost does not hold {fraction}: {reply}")

    def frame(self, which: str) -> bytes:
        data = bytearray()
        while len(data) < WIDTH * HEIGHT:
            at = struct.pack(">I", len(data))
            chunk = self.ask(f"frame {which} {len(data)}", prefix=at)[4:]
            if not chunk:
                raise SystemExit("the frame ended early")
            data += chunk
        return bytes(data)


def png(path: str, pixels: bytes) -> None:
    def chunk(kind: bytes, body: bytes) -> bytes:
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    rows = b"".join(b"\0" + pixels[y * WIDTH : (y + 1) * WIDTH] for y in range(HEIGHT))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
        f.write(chunk(b"IHDR", struct.pack(">IIBBBBB", WIDTH, HEIGHT, 8, 0, 0, 0, 0)))
        f.write(chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def step(board: Board, line: str) -> None:
    word, *args = line.split()
    match word, args:
        case "duty", [f]:
            out = board.duty(float(f))
        case "wait", [s]:
            out = board.wait(float(s))
        case "up", []:
            out = board.text(line, timeout=5, tries=1)
        case "single", [us, n]:
            for i in range(int(n)):
                step(board, f"loop {us} 1 30")
            return
        case "flash" | "dark" | "loop", [_, _, _]:
            board.text("ping")
            out = board.burst(line)
        case "save", [name]:
            for which in ("dark", "lit"):
                png(f"{name}-{which}.png", board.frame(which))
            out = f"{name}-dark.png {name}-lit.png"
        case "off", []:
            out = board.text("off")
        case _:
            raise SystemExit(f"unknown step: {line}")
    print(f"{line:18} {re.sub(r' ms=[0-9]+', '', out)}", flush=True)


def main() -> None:
    if len(sys.argv) < 3 or sys.argv[1] in ("-h", "--help"):
        raise SystemExit(__doc__)
    board = Board(sys.argv[1])
    try:
        for line in sys.argv[2:]:
            step(board, line)
    finally:
        board.ask("off")
        print("boost off", flush=True)


if __name__ == "__main__":
    main()
