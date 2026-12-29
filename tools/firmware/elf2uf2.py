#!/usr/bin/env python3
"""Converts the firmware ELF to a UF2 file for the RP2350 boot loader.

    elf2uf2.py ELF OUT.uf2

Takes every loadable segment by its load address (so .data goes where the
start-up code copies it from), splits flash into 256-byte blocks and
writes them with the RP2350 Arm secure family ID. The result is read back
and compared with the ELF before the script exits. This is the plain
format; picotool (`picotool load -x -t elf`) is the alternative if a
board does not accept it.
"""

import struct
import sys

MAGIC0, MAGIC1, MAGIC_END = 0x0A324655, 0x9E5D5157, 0x0AB16F30
FLAG_FAMILY = 0x00002000
RP2350_ARM_S = 0xE48BFF59
PAGE = 256
FLASH = (0x10000000, 0x10000000 + 4 * 1024 * 1024)


def segments(data):
    if data[:4] != b"\x7fELF" or data[4] != 1 or data[5] != 1:
        raise SystemExit("not a 32-bit little-endian ELF")
    phoff, = struct.unpack_from("<I", data, 0x1C)
    phentsize, phnum = struct.unpack_from("<HH", data, 0x2A)
    out = []
    for i in range(phnum):
        typ, off, vaddr, paddr, filesz, memsz, flags, align = struct.unpack_from("<8I", data, phoff + i * phentsize)
        if typ == 1 and filesz:
            if not (FLASH[0] <= paddr and paddr + filesz <= FLASH[1]):
                raise SystemExit(f"segment at {paddr:#x} is not in flash")
            out.append((paddr, data[off:off + filesz]))
    return out


def pages(segs):
    out = {}
    for addr, blob in segs:
        for i, b in enumerate(blob):
            a = addr + i
            page = out.setdefault(a - a % PAGE, bytearray(PAGE))
            page[a % PAGE] = b
    return dict(sorted(out.items()))


def encode(pgs):
    n = len(pgs)
    blocks = []
    for i, (addr, payload) in enumerate(pgs.items()):
        head = struct.pack("<8I", MAGIC0, MAGIC1, FLAG_FAMILY, addr, PAGE, i, n, RP2350_ARM_S)
        blocks.append(head + bytes(payload) + bytes(476 - PAGE) + struct.pack("<I", MAGIC_END))
    return b"".join(blocks)


def decode(uf2):
    out = {}
    for k in range(0, len(uf2), 512):
        m0, m1, flags, addr, size, no, n, fam = struct.unpack_from("<8I", uf2, k)
        end, = struct.unpack_from("<I", uf2, k + 508)
        assert (m0, m1, end, flags, fam, size) == (MAGIC0, MAGIC1, MAGIC_END, FLAG_FAMILY, RP2350_ARM_S, PAGE)
        assert no == k // 512 and n == len(uf2) // 512
        out[addr] = uf2[k + 32:k + 32 + PAGE]
    return out


def main():
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    elf = open(sys.argv[1], "rb").read()
    segs = segments(elf)
    pgs = pages(segs)
    uf2 = encode(pgs)
    back = decode(uf2)
    for addr, blob in segs:
        for i in range(0, len(blob)):
            a = addr + i
            assert back[a - a % PAGE][a % PAGE] == blob[i]
    open(sys.argv[2], "wb").write(uf2)
    used = sum(len(b) for _, b in segs)
    print(f"{sys.argv[2]}: {len(pgs)} blocks, {used} bytes from {len(segs)} segments, "
          f"{min(pgs):#x} to {max(pgs) + PAGE:#x}")


if __name__ == "__main__":
    main()
