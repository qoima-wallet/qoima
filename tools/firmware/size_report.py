#!/usr/bin/env python3
"""Flash and RAM use of the firmware ELF, and a static stack estimate.

    size_report.py ELF [--objdump PATH] [--json]

Sizes come from the ELF section headers. The stack estimate reads the
disassembly (llvm-objdump): each function's frame is what its prologue
pushes and subtracts from SP, and the estimate is the deepest chain of
direct calls (BL, and B.W into another function) from the entry point,
plus the deepest interrupt handler. Calls through pointers (BLX) are not
followed, so the number is a lower bound for those paths; the count of
such call sites is printed. The device measures the real high-water mark
at boot and shows it on the summary screen.
"""

import argparse
import json
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys

FLASH = (0x10000000, 3952 * 1024)
RAM = (0x20000000, 512 * 1024)
STACK = 32 * 1024
HEAP = 416 * 1024
ENTRY = "qoima_firmware::__cortex_m_rt_main"
IRQ_HINTS = ("_IRQ", "IRQ_", "HardFault", "SysTick", "PendSV")


def sections(path):
    data = pathlib.Path(path).read_bytes()
    if data[:4] != b"\x7fELF" or data[4] != 1 or data[5] != 1:
        raise SystemExit("not a 32-bit little-endian ELF")
    shoff, = struct.unpack_from("<I", data, 0x20)
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x2E)
    hdrs = [struct.unpack_from("<IIIIIIIIII", data, shoff + i * shentsize) for i in range(shnum)]
    strtab = hdrs[shstrndx]
    names = data[strtab[4]:strtab[4] + strtab[5]]
    out = []
    for name, typ, flags, addr, off, size, *_ in hdrs:
        n = names[name:names.index(b"\0", name)].decode()
        out.append({"name": n, "type": typ, "flags": flags, "addr": addr, "size": size})
    return out


def sizes(secs):
    alloc = [s for s in secs if s["flags"] & 2 and s["size"]]
    in_flash = lambda s: FLASH[0] <= s["addr"] < FLASH[0] + FLASH[1]
    in_ram = lambda s: RAM[0] <= s["addr"] < RAM[0] + RAM[1]
    text = sum(s["size"] for s in alloc if in_flash(s) and s["name"] != ".rodata")
    rodata = sum(s["size"] for s in alloc if s["name"] == ".rodata")
    data = sum(s["size"] for s in alloc if s["name"] == ".data")
    bss = sum(s["size"] for s in alloc if in_ram(s) and s["type"] == 8 and s["name"] != ".uninit")
    uninit = sum(s["size"] for s in alloc if s["name"] == ".uninit")
    flash_used = text + rodata + data
    statics = data + bss + uninit - HEAP
    return {
        "flash_bytes": flash_used,
        "flash_region": FLASH[1],
        "text_bytes": text,
        "rodata_bytes": rodata,
        "data_bytes": data,
        "bss_bytes": bss,
        "heap_bytes": HEAP,
        "other_statics_bytes": statics,
        "stack_bytes": STACK,
        "ram_region": RAM[1],
        "ram_free_bytes": RAM[1] - (data + bss + uninit) - STACK,
    }


def find_objdump(explicit):
    if explicit:
        return explicit
    for cand in [os.environ.get("LLVM_OBJDUMP"), shutil.which("llvm-objdump"), "/opt/homebrew/opt/llvm/bin/llvm-objdump"]:
        if cand and os.path.exists(cand):
            return cand
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True).stdout.strip()
    for p in pathlib.Path(sysroot).glob("lib/rustlib/*/bin/llvm-objdump"):
        return str(p)
    raise SystemExit("llvm-objdump not found (rustup component add llvm-tools, or set LLVM_OBJDUMP)")


HEAD = re.compile(r"^([0-9a-f]{8}) <(.+)>:$")
INSN = re.compile(r"^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$")
CALL = re.compile(r"^(bl|b\.w|b)\s+0x([0-9a-f]+)")
REGLIST = re.compile(r"\{([^}]*)\}")


def reg_count(ops):
    m = REGLIST.search(ops)
    if not m:
        return 0
    n = 0
    for part in m.group(1).split(","):
        part = part.strip()
        if "-" in part:
            a, b = part.split("-")
            n += int(re.sub(r"\D", "", b)) - int(re.sub(r"\D", "", a)) + 1
        elif part:
            n += 1
    return n


def imm(text):
    m = re.search(r"#(-?(?:0x[0-9a-f]+|\d+))", text)
    return int(m.group(1), 0) if m else None


def disassemble(elf, objdump):
    out = subprocess.run([objdump, "-d", "-C", "--no-show-raw-insn", elf], capture_output=True, text=True, check=True).stdout
    funcs, cur = {}, None
    for line in out.splitlines():
        h = HEAD.match(line)
        if h:
            cur = int(h.group(1), 16)
            funcs[cur] = {"name": h.group(2), "insns": []}
            continue
        i = INSN.match(line)
        if i and cur is not None:
            funcs[cur]["insns"].append((int(i.group(1), 16), i.group(2), i.group(3)))
    return funcs


def frame(insns):
    """Bytes the prologue reserves: pushes, vpushes and SP subtractions."""
    size, regs = 0, {}
    for _, mn, ops in insns[:24]:
        if mn in ("push", "push.w", "stmdb") and ("sp!" in ops or mn.startswith("push")):
            size += 4 * reg_count(ops)
        elif mn == "vpush":
            per = 8 if "d" in ops.split("{")[1] else 4
            size += per * reg_count(ops)
        elif mn in ("sub", "sub.w", "subw") and ops.startswith("sp"):
            v = imm(ops)
            if v is None:
                r = ops.split(",")[-1].strip()
                v = regs.get(r, 0)
            size += v
        elif mn in ("movw", "mov.w", "mov") and "#" in ops:
            regs[ops.split(",")[0].strip()] = imm(ops) or 0
        elif mn == "movt":
            r = ops.split(",")[0].strip()
            regs[r] = (regs.get(r, 0) & 0xFFFF) | ((imm(ops) or 0) << 16)
    return size


def stack_estimate(elf, objdump):
    funcs = disassemble(elf, objdump)
    starts = set(funcs)
    info = {}
    indirect = 0
    for addr, f in funcs.items():
        calls = set()
        for _, mn, ops in f["insns"]:
            c = CALL.match(f"{mn} {ops}")
            if c:
                t = int(c.group(2), 16)
                if t in starts and t != addr and (mn == "bl" or mn == "b.w"):
                    calls.add(t)
            elif mn == "blx" and not ops.startswith("0x"):
                indirect += 1
        info[addr] = (frame(f["insns"]), calls)

    memo, onpath = {}, set()

    def depth(a):
        if a in memo:
            return memo[a]
        if a in onpath:
            return (0, [])
        onpath.add(a)
        own, calls = info[a]
        best = (0, [])
        for c in calls:
            d = depth(c)
            if d[0] > best[0]:
                best = d
        onpath.discard(a)
        memo[a] = (own + best[0], [a] + best[1])
        return memo[a]

    by_name = {f["name"]: a for a, f in funcs.items()}
    entry = by_name.get(ENTRY)
    if entry is None:
        raise SystemExit(f"{ENTRY} not found")
    main_bytes, path = depth(entry)
    irqs = [(depth(a)[0], funcs[a]["name"]) for a in funcs if any(h in funcs[a]["name"] for h in IRQ_HINTS)]
    irq_bytes, irq_name = max(irqs, default=(0, "none"))
    # An exception pushes 8 words (26 with the FPU context) before the handler.
    exception_frame = 26 * 4
    total = main_bytes + irq_bytes + exception_frame
    chain = [{"function": short(funcs[a]["name"]), "frame": info[a][0]} for a in path]
    big = sorted(((info[a][0], short(funcs[a]["name"])) for a in path), reverse=True)[:5]
    return {
        "stack_estimate_bytes": total,
        "stack_main_bytes": main_bytes,
        "stack_irq_bytes": irq_bytes,
        "stack_irq_handler": short(irq_name),
        "indirect_calls_not_followed": indirect,
        "deepest_chain_length": len(chain),
        "largest_frames_on_chain": [{"function": n, "frame": s} for s, n in big],
    }


def short(name):
    name = re.sub(r"::h[0-9a-f]{16}$", "", name)
    return name if len(name) <= 70 else name[:67] + "..."


def kib(n):
    return f"{n / 1024:.1f} KiB"


def markdown(r):
    lines = [
        "| Item | Size |",
        "|---|---|",
        f"| Flash used (code {kib(r['text_bytes'])}, constants {kib(r['rodata_bytes'])}) | {kib(r['flash_bytes'])} of {kib(r['flash_region'])} |",
        f"| RAM: heap | {kib(r['heap_bytes'])} |",
        f"| RAM: stack | {kib(r['stack_bytes'])} |",
        f"| RAM: other statics (.data, .bss) | {r['other_statics_bytes']} B |",
        f"| RAM: free | {kib(r['ram_free_bytes'])} of {kib(r['ram_region'])} |",
        f"| Stack estimate (direct calls, main + deepest IRQ + exception frame) | {r['stack_estimate_bytes']} B |",
        f"| Calls through pointers, not followed | {r['indirect_calls_not_followed']} |",
        "",
        "Largest frames on the deepest call chain:",
        "",
    ]
    lines += [f"- {f['frame']} B `{f['function']}`" for f in r["largest_frames_on_chain"]]
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("elf")
    ap.add_argument("--objdump")
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args()
    r = sizes(sections(a.elf))
    r.update(stack_estimate(a.elf, find_objdump(a.objdump)))
    if r["stack_estimate_bytes"] > STACK:
        print(f"stack estimate {r['stack_estimate_bytes']} B exceeds the {STACK} B stack", file=sys.stderr)
    print(json.dumps(r, indent=2) if a.json else markdown(r))
    return 0 if r["stack_estimate_bytes"] <= STACK else 1


if __name__ == "__main__":
    sys.exit(main())
