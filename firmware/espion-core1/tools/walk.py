#!/usr/bin/env python3
"""The call-graph walk of core 1's code (../README.md, "Rules for code on core 1").

    walk.py FIRMWARE.elf [--list]

Disassembles the firmware with llvm-objdump (LLVM_OBJDUMP, else the one on PATH), follows the
direct calls and jumps from core 1's entry, and fails if core 1 can reach what the rules forbid: a
lock shared with core 0, the scheduler, the logger, a software interrupt, an indirect call. Their
variables count too: the compiler may have built the call in. A panic is the one way out it allows:
its call sites are counted, and not followed.
"""

import os
import re
import subprocess
import sys

ENTRY = re.compile(r"start_core1_run::<espion_core1::runner::start")
BANNED = re.compile(
    r"critical_section|CRITICAL_SECTION|SCHEDULER|esp_println|SoftwareInterrupt|::raise\b"
    r"|\blog::|esp_rtos|embassy|_critical_section"
)
PANIC = re.compile(r"core::panicking|core::option::(unwrap|expect)_failed|core::result::unwrap_failed"
                   r"|core::slice::.*(fail|do_panic)|panic_fmt|rust_begin_unwind")
SYMBOL = re.compile(r"^([0-9a-f]+) <(.*)>:$")
LINE = re.compile(r"^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$")
# A branch or jump: "…, 0x4009abc2 <symbol+0x90>".
NEAR = re.compile(r"(?:^|\s)0x([0-9a-f]+) <")
# A call or jump through a register: "0x634(ra)", "t0", "ra, 0x634(ra)".
FAR = re.compile(r"(?:(-?)0x([0-9a-f]+)\()?([a-z][a-z0-9]*)\)?(?: <.*)?$")
# An access and an address relative to a register: "a0, 0x108(a1)"; "a0, a1, -0x800".
MEMORY = re.compile(r"(-?)0x([0-9a-f]+)\(([a-z][a-z0-9]*)\)$")
ADDRESS = re.compile(r"^[a-z0-9]+, ([a-z][a-z0-9]*), (-?)0x([0-9a-f]+)$")
# "address flags section size name" of a variable.
OBJECT = re.compile(r"^([0-9a-f]+) .{6}O \S+\s+([0-9a-f]+)\s+(?:\.hidden )?(.*)$")
# The chip's ROM, reached through its fixed addresses.
ROM = range(0x4FC0_0000, 0x4FC2_0000)


def functions(elf):
    """{name: [(address, mnemonic, operands)]} and {address: name}."""
    objdump = os.environ.get("LLVM_OBJDUMP", "llvm-objdump")
    text = subprocess.run(
        [objdump, "-d", "--demangle", "--no-show-raw-insn", elf],
        check=True, capture_output=True, text=True,
    ).stdout
    code, start, name = {}, {}, None
    for line in text.splitlines():
        if m := SYMBOL.match(line):
            name = m[2]
            # Names repeat (monomorphisations): the address tells them apart.
            if name in code:
                name = f"{name}@{m[1]}"
            code[name] = []
            start[int(m[1], 16)] = name
        elif name and (m := LINE.match(line)):
            code[name].append((int(m[1], 16), m[2], m[3]))
    return code, start


def variables(elf):
    """The start, end and name of each variable the rules forbid."""
    objdump = os.environ.get("LLVM_OBJDUMP", "llvm-objdump")
    text = subprocess.run(
        [objdump, "-t", "--demangle", elf], check=True, capture_output=True, text=True
    ).stdout
    found, gp = [], None
    for line in text.splitlines():
        if line.endswith("__global_pointer$"):
            gp = int(line[:8], 16)
        elif (m := OBJECT.match(line)) and BANNED.search(m[3]):
            at = int(m[1], 16)
            found.append((at, at + max(int(m[2], 16), 1), m[3]))
    return found, gp


def data(body, gp):
    """The addresses a function forms or accesses, from the constants its registers hold. Read in the
    order of the code, whatever jumps where: a constant is mostly used right after it is made."""
    known = {"gp": gp}
    for _, op, rest in body:
        reg = rest.split(",")[0]
        if m := MEMORY.search(rest):
            sign, offset, base = m.groups()
            if base in known:
                yield (known[base] + number(sign, offset)) & 0xFFFF_FFFF, f"{op} {rest}"
        if op in ("sb", "sh", "sw", "fsw", "j", "jr", "jal", "jalr", "ret") or op.startswith("b"):
            continue
        value = None
        if op == "lui":
            value = int(rest.split(", ")[1], 16) << 12
        elif op == "mv":
            value = known.get(rest.split(", ")[1])
        elif op == "addi" and (m := ADDRESS.match(rest)) and m[1] in known:
            value = (known[m[1]] + number(m[2], m[3])) & 0xFFFF_FFFF
            yield value, f"{op} {rest}"
        if value is None:
            known.pop(reg, None)
        else:
            known[reg] = value


def number(sign, digits):
    return int(digits, 16) * (-1 if sign else 1)


def calls(body):
    """The target of every jump of a function: an address, or None for one only known at run time."""
    upper = {}
    for at, op, rest in body:
        if op == "auipc":
            reg, imm = rest.split(", ")
            upper[reg] = (at + (int(imm, 16) << 12)) & 0xFFFF_FFFF
        elif op in ("jalr", "jr"):
            sign, offset, reg = FAR.search(rest).groups()
            if reg in upper:
                yield (upper[reg] + number(sign, offset or "0")) & 0xFFFF_FFFE, f"{op} {rest}"
            elif (op, reg) != ("jr", "ra"):
                yield None, f"{op} {rest}"
        elif m := NEAR.search(rest):
            yield int(m[1], 16), f"{op} {rest}"


def main():
    args = [a for a in sys.argv[1:] if a != "--list"]
    if len(args) != 1:
        sys.exit(__doc__)
    code, start = functions(args[0])
    forbidden, gp = variables(args[0])
    if not any("CRITICAL_SECTION" in v[2] for v in forbidden) or gp is None:
        sys.exit("no symbols: is it the release build with debug information?")
    entries = [n for n in code if ENTRY.search(n)]
    if len(entries) != 1:
        sys.exit(f"core 1's entry: {len(entries)} candidates")
    reached, todo, bad, rom, panics = set(), entries, [], {}, 0
    while todo:
        f = todo.pop()
        if f in reached:
            continue
        reached.add(f)
        if BANNED.search(f):
            bad.append(f"reaches {f}")
            continue
        bad += [f"{f}: {op} {rest}" for _, op, rest in code[f] if BANNED.search(rest)]
        for at, text in data(code[f], gp):
            bad += [f"{f}: {name}: {text}" for lo, hi, name in forbidden if lo <= at < hi]
        for target, text in calls(code[f]):
            if target is None:
                bad.append(f"{f}: known at run time only: {text}")
            elif target in ROM:
                rom.setdefault(target, set()).add(f)
            elif (callee := start.get(target)) is None or callee == f:
                # Inside the function.
                continue
            elif PANIC.search(callee):
                panics += 1
            else:
                todo.append(callee)
    if "--list" in sys.argv:
        print("\n".join(sorted(reached)))
    for a, users in sorted(rom.items()):
        print(f"ROM {a:#x} from {', '.join(sorted(users))}")
    print(f"{len(reached)} functions, {panics} panic call sites, {len(bad)} against the rules")
    for b in bad[:40]:
        print("  " + b)
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
