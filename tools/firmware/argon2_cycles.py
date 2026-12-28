#!/usr/bin/env python3
"""Estimates Argon2id cycles per 1 KiB block on the RP2350's Cortex-M33.

Reads the disassembly of the firmware ELF (llvm-objdump), finds the
compression function G and the per-block code around it, counts the
instructions each block executes by class (loops are unrolled by their
trip counts, read from the induction variable), and weighs them with
Cortex-M33 instruction timings in three cases. Prints JSON.

    argon2_cycles.py ELF [--objdump PATH] [--host-us-per-block X]

This is a static model, not a measurement: it assumes the code and data
are in the cache or SRAM (no XIP misses) and no interrupts.
"""

import argparse
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

COMPRESS = "qoima_crypto::argon2::compress"
CLOCK_HZ = 150_000_000

# Cycles per instruction class: (optimistic, expected, pessimistic). From
# the Cortex-M33 and Cortex-M4 timing tables: single-cycle ALU and 32x32
# multiplies (UMULL/UMLAL included), loads 1 to 2 cycles depending on
# pipelining, LDRD/STRD 2 to 3, LDM/STM 1+N, taken branches 2 to 4.
CYCLES = {
    "alu": (1, 1, 1),
    "mul": (1, 1, 2),
    "load": (1, 2, 2),
    "store": (1, 1, 2),
    "load2": (2, 3, 3),
    "store2": (2, 2, 3),
    "branch": (2, 2, 4),
    "call": (2, 3, 4),
}


def find_objdump(explicit):
    if explicit:
        return explicit
    for cand in [os.environ.get("LLVM_OBJDUMP"), shutil.which("llvm-objdump"), "/opt/homebrew/opt/llvm/bin/llvm-objdump"]:
        if cand and pathlib.Path(cand).exists():
            return cand
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True).stdout.strip()
    for p in pathlib.Path(sysroot).glob("lib/rustlib/*/bin/llvm-objdump"):
        return str(p)
    raise SystemExit("llvm-objdump not found (rustup component add llvm-tools, or set LLVM_OBJDUMP)")


def functions(dis):
    """name -> list of (address, mnemonic, operands)."""
    out, cur = {}, None
    for line in dis.splitlines():
        m = re.match(r"^([0-9a-f]+) <(.+)>:$", line)
        if m:
            cur = out.setdefault(m.group(2), [])
            continue
        m = re.match(r"^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$", line)
        if m and cur is not None:
            out_ops = m.group(3).split("@")[0].strip()
            cur.append((int(m.group(1), 16), m.group(2), out_ops))
    return out


def klass(mn, ops):
    base = re.sub(r"\.w$|\.n$", "", mn)
    if base in ("bl", "blx"):
        return "call"
    if re.match(r"^(b|bx|cbz|cbnz)(eq|ne|hs|lo|hi|ls|ge|lt|gt|le|mi|pl|cs|cc)?$", base):
        return "branch"
    if base.startswith(("ldrd", "ldm", "pop")):
        return "load2"
    if base.startswith(("strd", "stm", "push")):
        return "store2"
    if base.startswith("ldr"):
        return "load"
    if base.startswith("str"):
        return "store"
    if base in ("umull", "umlal", "smull", "smlal", "mul", "mla", "mls"):
        return "mul"
    return "alu"


def loops(insns, tails_ok=False):
    """Backward branches as (start index, end index, step, bound, counts
    down). With `tails_ok`, loops whose trip count cannot be read are
    taken as byte-tail loops that a 1 KiB length never enters."""
    found = []
    addr_index = {a: i for i, (a, _, _) in enumerate(insns)}
    for i, (a, mn, ops) in enumerate(insns):
        m = re.match(r"^b(ne|hi|lo|lt)(\.w)?$", mn)
        t = re.match(r"^0x([0-9a-f]+)", ops)
        if not (m and t):
            continue
        target = int(t.group(1), 16)
        if target >= a or target not in addr_index:
            continue
        start = addr_index[target]
        body = insns[start:i + 1]
        step = bound = None
        reg = None
        for _, bmn, bops in reversed(body):
            c = re.match(r"^cmp(\.w)?$", bmn) and re.match(r"^(r\d+|r12|lr), #0x([0-9a-f]+)$", bops)
            if c and bound is None:
                reg, bound = c.group(1), int(c.group(2), 16)
                continue
            s = re.match(r"^(adds|add|subs|sub)(\.w)?$", bmn) and re.match(rf"^{reg}, (?:{reg}, )?#0x([0-9a-f]+)$", bops or "")
            if s and reg is not None and step is None:
                step = int(s.group(1), 16)
                down = bmn.startswith("sub")
        if step is None or bound is None:
            if tails_ok:
                continue
            raise SystemExit(f"cannot read the trip count of the loop at {a:#x}")
        found.append((start, i, step, bound, down))
    return found


def count(insns, size=None):
    """Executed instruction counts by class, with loops unrolled. For
    loops that count a byte length down (memcpy), `size` is the start."""
    weights = [1] * len(insns)
    tails = []
    for start, end, step, bound, down in loops(insns, tails_ok=size is not None):
        if down:
            trips = (size - bound) // step + 1 if size else 0
        else:
            trips = bound // step
        for k in range(start, end + 1):
            weights[k] = trips
    counts = {}
    calls = []
    for (a, mn, ops), w in zip(insns, weights):
        k = klass(mn, ops)
        counts[k] = counts.get(k, 0) + w
        if k == "call":
            calls.append((re.search(r"<([^>+]+)", ops).group(1), w))
    return counts, calls


def add(a, b, times=1):
    for k, v in b.items():
        a[k] = a.get(k, 0) + v * times


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("elf")
    ap.add_argument("--objdump")
    ap.add_argument("--host-us-per-block", type=float)
    args = ap.parse_args()
    dis = subprocess.run([find_objdump(args.objdump), "-d", "-C", "--no-show-raw-insn", args.elf],
                         capture_output=True, text=True, check=True).stdout
    fns = functions(dis)
    if COMPRESS not in fns:
        raise SystemExit(f"{COMPRESS} not found as a function (inlined?)")

    total, notes = {}, []
    c_counts, c_calls = count(fns[COMPRESS])
    add(total, c_counts)
    helpers = {}
    for name, times in c_calls:
        if name not in fns:
            raise SystemExit(f"call to {name} not found")
        h, _ = count(fns[name], size=1024)
        helpers[name] = helpers.get(name, 0) + times
        add(total, h, times)
    # Per block outside G: the caller copies G's result into memory (one
    # 1 KiB memcpy), computes the reference index with one 64-bit
    # division, and runs about 80 instructions of index arithmetic
    # (counted in the caller's loop around the call).
    h, _ = count(fns["__aeabi_memcpy8"], size=1024)
    add(total, h)
    div = sum(1 for _ in fns.get("__aeabi_uldivmod", [])) + sum(1 for _ in fns.get("__udivmoddi4", []))
    add(total, {"alu": 80 + div + 40, "call": 3})
    notes.append("caller overhead: one memcpy of 1 KiB, one 64-bit division, about 80 instructions")

    cases = []
    for i, name in enumerate(("optimistic", "expected", "pessimistic")):
        cyc = sum(n * CYCLES[k][i] for k, n in total.items())
        cases.append({"case": name, "cycles_per_block": cyc, "us_per_block": round(cyc / CLOCK_HZ * 1e6, 2)})
    out = {
        "function_bytes": (fns[COMPRESS][-1][0] - fns[COMPRESS][0][0]) + 4,
        "instructions_per_block": sum(total.values()),
        "by_class": dict(sorted(total.items())),
        "clock_hz": CLOCK_HZ,
        "cases": cases,
        "notes": notes,
    }
    if args.host_us_per_block:
        out["host_us_per_block"] = args.host_us_per_block
    json.dump(out, sys.stdout, indent=1)
    print()


if __name__ == "__main__":
    main()
