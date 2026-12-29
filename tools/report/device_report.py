#!/usr/bin/env python3
"""Builds docs/reports/qoima-device-verification.{json,html,pdf}.

    collect  builds the firmware and reads its size and stack estimate,
             runs the Argon2id timing example and the cycle model, runs the
             qoima-storage, qoima-ui, qoima-sd and simulator device tests,
             reads a flash_parse fuzz log, and writes the numbers to JSON.
    render   turns that JSON into HTML and prints it to PDF with headless
             Chrome.

Only numbers, names and versions go into the JSON. The HTML is checked for
local paths, the user name and e-mail addresses before it is printed.
"""

import argparse
import datetime
import json
import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from reportlib import (OUT, ROOT, cargo_test, esc, fmt_int, host_info, page_start, parse_fuzz,  # noqa: E402
                       passed_tests, run, run2, table, tallies, write_pdf)

STEM = "qoima-device-verification"
FIRMWARE = ROOT / "firmware"
ELF = FIRMWARE / "target" / "thumbv8m.main-none-eabihf" / "release" / "qoima-firmware"
CRATES = ["qoima-storage", "qoima-ui", "qoima-sd"]
KDF_ROUNDS = 12

# Snapshot goldens by part of the flow; every golden must be in one group.
SCREENS = [
    ("Boot", ["boot_selftests", "boot_summary", "boot_summary_new", "boot_selftest_failed", "boot_secret_missing"]),
    ("Setup", ["welcome", "network", "words_1", "words_2", "backup_hold", "new_pin", "new_pin_short", "pins_differ",
               "busy_setup"]),
    ("PIN entry and home", ["enter_pin", "enter_pin_short", "enter_pin_retry", "wrong_pin", "wrong_pin_warning",
                            "erased", "home"]),
    ("Card and review", ["files", "no_files", "no_card", "too_large", "not_a_psbt", "review_1", "review_2", "review_3",
                         "review_4", "review_warning", "refused"]),
    ("Signing and QR", ["confirm", "confirm_hold", "busy_signing", "not_signed", "signed_qr", "signed_qr_2", "saved",
                        "not_saved"]),
    ("Account export", ["account", "account_qr"]),
    ("Vault", ["vault", "vault_empty", "vault_bank", "vault_bank_shown", "vault_password"]),
    ("Wipe and damage", ["wipe_warning", "wipe_hold", "busy_wipe", "wiped", "damaged"]),
]

SD_TESTS = {
    "lists_reads_and_writes_on_fat16_and_fat32": "list, read and write on FAT16 and FAT32 images",
    "listing_and_reading_never_write": "listing and reading issue no block write",
    "a_file_starting_outside_the_volume_is_refused": "a directory entry pointing outside the volume is refused",
    "listing_is_bounded": "a directory with many files lists at most 64",
    "missing_files_and_bad_names_are_not_found": "missing files and names that are not PSBT inputs",
    "huge_file_is_refused_before_its_data_is_read": "a file over 64 KiB is refused with no data block read",
    "no_card": "no card: every operation says so",
    "a_loop_in_the_fat_ends_in_an_error": "a cluster chain that loops ends in an error, not a hang",
    "lost_writes_are_caught_by_the_read_back": "writes the card acknowledged but lost are caught by the read-back",
    "a_read_that_fails_part_way_returns_nothing": "a read that fails part way returns no data",
    "sign_and_save_on_a_fat_card": "device flow: review, sign and save on a FAT image",
    "what_is_signed_is_what_was_shown_even_if_the_card_changes": "the card changes after review: the shown PSBT is signed",
    "a_card_pulled_during_save_keeps_the_qr_and_saves_again": "card pulled while saving: QR stays, saving again works",
    "an_unreadable_card_signs_nothing": "a card that fails to read: nothing is signed",
}

NOT_ON_HARDWARE = [
    ("ST7789 set-up", "Orientation (MADCTL 0x70), colour order and inversion follow Pimoroni's driver for the pack; "
     "SPI0 at 37.5 MHz."),
    ("microSD over SPI", "Card start-up at 400 kHz, 12.5 MHz afterwards, re-initialisation after a pulled card; only "
     "the FAT layer above the block device is tested."),
    ("Flash through the boot ROM", "Erase and program of the last 144 KiB through embassy-rp; the store logic is "
     "tested on a simulated flash."),
    ("TRNG", "Seeding and reseeding of the HMAC-DRBG from the RP2350 TRNG."),
    ("Unlock time", "Estimated with the cycle model above, not measured."),
    ("Stack use", "The estimate follows direct calls only; the boot screen shows the measured high-water mark."),
    ("UF2 by drag and drop", "Plain UF2 without the RP2350-E10 workaround block; picotool is the fallback."),
    ("OTP", "No OTP code runs. The device secret is kept in the flash configuration store."),
]


def consts(path, names):
    """Values of `const NAME: usize = a * b * ...;` in a Rust file."""
    text = pathlib.Path(path).read_text()
    out = {}
    for n in names:
        m = re.search(rf"const {n}: (?:usize|u32) = ([\d_ *]+);", text)
        if not m:
            raise SystemExit(f"{path}: no constant {n}")
        v = 1
        for f in m.group(1).split("*"):
            v *= int(f.strip().replace("_", ""))
        out[n] = v
    return out


def collect(args):
    env = {"CARGO_BUILD_JOBS": "3", "QOIMA_SD_DAMAGE_RUNS": str(args.sd_damage_runs)}

    run(["cargo", "build", "--release", "--locked"], cwd=FIRMWARE)
    size = json.loads(run2([sys.executable, str(ROOT / "tools/firmware/size_report.py"), "--json", str(ELF)])[0])
    cycles = json.loads(run2([sys.executable, str(ROOT / "tools/firmware/argon2_cycles.py"), str(ELF)])[0])

    dev = re.search(r"DEVICE: Settings =\s*Settings \{ kdf: KdfParams \{ m_cost: (\d+), t_cost: (\d+), lanes: (\d+)",
                    (ROOT / "crates/qoima-storage/src/device.rs").read_text())
    m, t, p = (int(x) for x in dev.groups())
    # The first runs are slow while the CPU clock ramps up; keep the best
    # of KDF_ROUNDS rounds of seven.
    out = run(["cargo", "run", "--release", "--locked", "-q", "-p", "qoima-storage", "--example", "kdf_timing", "--",
               str(m)] + [str(t)] * KDF_ROUNDS, env=env)
    kdf = min((dict(kv.split("=", 1) for kv in x) for x in tallies(out, "QOIMA-KDF|")), key=lambda x: float(x["seconds"]))

    suites, outs, errs = [], "", ""
    for c in CRATES:
        s, o, e = cargo_test(["cargo", "test", "-p", c, "--locked", "--", "--nocapture", "--test-threads=3"],
                             ROOT / "crates" / c / "tests", env=env)
        for x in s:
            x["crate"] = c
        suites += s
        outs += o
        errs += e
    o, e = run2(["cargo", "test", "-p", "qoima-sim", "--locked", "--test", "device", "--", "--test-threads=3"], env=env)
    sim = re.search(r"^test result: ok\. (\d+) passed; (\d+) failed", o, re.M)
    suites.append({"crate": "qoima-sim", "suite": "tests/device.rs", "passed": int(sim.group(1)),
                   "failed": int(sim.group(2)), "ignored": 0, "seconds": 0.0})

    budget = consts(FIRMWARE / "src/budget.rs", ["STACK_SIZE", "HEAP_SIZE", "VAULT_RAM"])
    strip = consts(ROOT / "crates/qoima-ui/src/strip.rs", ["STRIP_ROWS"])
    width = consts(ROOT / "crates/qoima-ui/src/layout.rs", ["WIDTH"])["WIDTH"]
    goldens = sorted(f.stem for f in (ROOT / "crates/qoima-ui/tests/snapshots").glob("*.png"))
    grouped = [n for _, names in SCREENS for n in names]
    if sorted(grouped) != goldens:
        raise SystemExit(f"snapshot groups out of date: {sorted(set(goldens) ^ set(grouped))}")

    passed = passed_tests(outs)
    data = {
        "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d"),
        "commit": run(["git", "rev-parse", "HEAD"]).strip()[:12],
        **host_info(),
        "size": size,
        "cycles": cycles,
        "kdf": {"m": m, "t": t, "p": p, "blocks": int(float(kdf["blocks"])), "host_seconds": float(kdf["seconds"]),
                "rounds": KDF_ROUNDS},
        "budget": {**budget, "argon2": m * 1024, "band": width * strip["STRIP_ROWS"] * 2},
        "suites": suites,
        "powercut": [{"what": w, "cases": int(n)} for w, n in tallies(errs, "QOIMA-POWERCUT|")],
        "tallies": [{"area": a, "source": s, "passed": int(n)} for a, s, n in tallies(outs + errs)],
        "sd_tests": [t for t in SD_TESTS if any(x.endswith(t) for x in passed)],
        "sd_damage_runs_per_fs": args.sd_damage_runs,
        "screens": [{"group": g, "names": names} for g, names in SCREENS],
        "fuzz": [f for f in parse_fuzz(args.fuzz_logs) if f["target"] == "flash_parse"] if args.fuzz_logs else [],
    }
    OUT.mkdir(parents=True, exist_ok=True)
    path = OUT / f"{STEM}.json"
    path.write_text(json.dumps(data, indent=1) + "\n")
    print(f"wrote {path.relative_to(ROOT)}")


def kib(n):
    return f"{n / 1024:,.1f} KiB" if n % 1024 else f"{n // 1024:,} KiB"


def render(args):
    d = json.loads(pathlib.Path(args.json).read_text())
    s, b, k, c = d["size"], d["budget"], d["kdf"], d["cycles"]
    title = "qoima device verification report"
    parts = [page_start(title), "<style>td,th{font-size:8pt;padding-top:1.4pt;padding-bottom:1.4pt}"
             "p.note{font-size:7.5pt}</style>", f"<h1>{title}</h1>"]
    parts.append(f"<div class='meta'>Date {esc(d['date'])} &middot; code at commit <code>{esc(d['commit'])}</code> "
                 f"&middot; {esc(d['rustc'])} &middot; host {esc(d['host'])}"
                 f"{(' (' + esc(d['cpu']) + ')') if d['cpu'] else ''} &middot; firmware for thumbv8m.main-none-eabihf, "
                 "not yet run on a board</div>")

    est = {x["case"]: x["us_per_block"] * k["blocks"] / 1e6 for x in c["cases"]}
    cuts = sum(x["cases"] for x in d["powercut"])
    sd = [t for t in d["tallies"] if t["area"] == "SD card"]
    snaps = next(t["passed"] for t in d["tallies"] if t["source"].startswith("snapshots compared"))
    parts.append("<h2>Summary</h2>")
    rows = []
    for crate in ["qoima-storage", "qoima-ui", "qoima-sd", "qoima-sim"]:
        x = [y for y in d["suites"] if y["crate"] == crate]
        what = " (device tests)" if crate == "qoima-sim" else ""
        rows.append([f"cargo test -p {crate}{what}",
                     f"{sum(y['passed'] for y in x)} passed, {sum(y['failed'] for y in x)} failed"])
    rows.append(["Power cuts on simulated flash", f"{fmt_int(cuts)} cut points, each opened to a state the store passed through"])
    rows.append(["microSD faults on FAT images", f"{fmt_int(sum(t['passed'] for t in sd))} faulty cards and cut points, "
                 "no panic, nothing signed that was not shown"])
    rows.append(["Screens", f"{snaps} snapshot goldens compared pixel for pixel"])
    if d["fuzz"]:
        f = d["fuzz"][0]
        rows.append(["Fuzzing flash_parse", f"{fmt_int(f['runs'])} executions in {f['seconds']} s, "
                     f"{f['crashes']} failures"])
    rows.append(["Argon2id at unlock", f"m={k['m']} KiB, t={k['t']}, p={k['p']}: estimated {est['optimistic']:.1f} to "
                 f"{est['pessimistic']:.1f} s on the RP2350"])
    rows.append(["Firmware image", f"{kib(s['flash_bytes'])} of {kib(s['flash_region'])} flash; stack estimate "
                 f"{fmt_int(s['stack_estimate_bytes'])} B of {kib(s['stack_bytes'])}"])
    parts.append(table(["Check", "Result"], rows))

    parts.append("<h2>RAM budget</h2>")
    spare = b["HEAP_SIZE"] - b["argon2"] - b["band"] - b["VAULT_RAM"]
    rows = [
        ["RAM used by the firmware (SRAM0 to SRAM7)", kib(s["ram_region"]), "memory.x"],
        ["Stack, top of RAM, MSPLIM at its bottom", kib(s["stack_bytes"]), "budget.rs"],
        ["Heap", kib(s["heap_bytes"]), "budget.rs"],
        ["  Argon2id work area, during unlock", kib(b["argon2"]), "Settings::DEVICE"],
        ["  Display band, 24 rows of RGB565", kib(b["band"]), "strip.rs"],
        ["  Vault, two copies of the largest blob", kib(b["VAULT_RAM"]), "budget.rs"],
        ["  Heap left with all three at once", kib(spare), "compile-time check"],
        [".data and .bss", f"{fmt_int(s['other_statics_bytes'])} B", "ELF"],
        ["RAM not assigned", kib(s["ram_free_bytes"]), "ELF"],
    ]
    parts.append(table(["Region", "Size", "Source"], rows, numeric=(1,)))

    parts.append("<h2>Argon2id at unlock</h2>")
    rows = [
        ["Parameters", f"m = {k['m']} KiB, t = {k['t']} passes, p = {k['p']} lane, {fmt_int(k['blocks'])} blocks"],
        ["Host measurement", f"{k['host_seconds'] * 1e3:.2f} ms, best of {k['rounds']} x 7 runs "
         f"(examples/kdf_timing.rs, one core of the {esc(d['cpu'])})"],
        ["Instructions per block", f"{fmt_int(c['instructions_per_block'])}, from the firmware disassembly "
         "(tools/firmware/argon2_cycles.py)"],
    ]
    for x in c["cases"]:
        rows.append([f"Estimate, {x['case']}", f"{fmt_int(x['cycles_per_block'])} cycles per block, "
                     f"{x['us_per_block']:.0f} µs at 150 MHz: {est[x['case']]:.2f} s"])
    parts.append(table(["Item", "Value"], rows))
    kat = [t for t in d["tallies"] if t["area"] == "Device KDF"]
    parts.append("<p class='note'>The estimate is a static model: Cortex-M33 instruction timings, code in the XIP "
                 "cache, no SRAM wait states. About 0.1 s of flash writes for the failure counter comes on top. "
                 + (f"The device parameters agree with RustCrypto's argon2 in {kat[0]['passed']} derivations. "
                    if kat else "") + "The key-encryption key is HMAC-SHA256(device secret, Argon2id(PIN)).</p>")

    parts.append("<h2>Power cuts on the flash store</h2>")
    rows = [[x["what"], fmt_int(x["cases"])] for x in d["powercut"]]
    parts.append(table(["Scenario", "Cut points"], rows, numeric=(1,)))
    parts.append("<p class='note'>Each cut stops the simulated flash at one sector erase or page program, with ten outcomes: "
                 "the operation not started, finished, or torn in eight different ways (a prefix written, random bits "
                 "set or cleared). After every cut the store opens to a state it passed through, and the PIN counter "
                 "never goes back.</p>")
    if d["fuzz"]:
        f = d["fuzz"][0]
        parts.append(table(["Fuzz target", "Input", "Executions", "Seconds", "Coverage", "Failures"],
                           [[f["target"], "raw flash contents for the A/B store and the device on top", fmt_int(f["runs"]),
                             f["seconds"], f["coverage"], f["crashes"]]], numeric=(2, 3, 4, 5)))

    parts.append("<h2>microSD card</h2>")
    rows = [[t["source"], fmt_int(t["passed"])] for t in sd]
    parts.append(table(["Fault", "Cases"], rows, numeric=(1,)))
    parts.append(table(["Test", "What it checks"], [[t, SD_TESTS[t]] for t in d["sd_tests"]]))
    parts.append(f"<p class='note'>FAT16, FAT32 and FAT12 images are made with the fatfs crate behind an MBR. Random "
                 f"damage: {fmt_int(d['sd_damage_runs_per_fs'])} images per file system, bytes changed in the partition "
                 "entry, boot sector, FSInfo, FATs and root directory.</p>")

    parts.append("<h2>Screens</h2>")
    rows = [[g["group"], len(g["names"]), ", ".join(g["names"])] for g in d["screens"]]
    parts.append(table(["Part of the flow", "Goldens", "Snapshots"], rows, numeric=(1,)))
    ui = [t for t in d["tallies"] if t["area"] == "Screens" and not t["source"].startswith("snapshots")]
    parts.append("<p class='note'>Each golden is compared with the full frame and with the 24-row bands the firmware "
                 "draws. " + " ".join(f"{t['source'][0].upper()}{t['source'][1:]}: {fmt_int(t['passed'])}." for t in ui)
                 + "</p>")

    parts.append("<h2>Firmware image</h2>")
    rows = [
        ["Flash, code and constants", f"{kib(s['text_bytes'])} + {kib(s['rodata_bytes'])}",
         f"{kib(s['flash_bytes'])} of {kib(s['flash_region'])}"],
        ["Stack estimate, deepest path", f"main {fmt_int(s['stack_main_bytes'])} B, interrupt "
         f"{fmt_int(s['stack_irq_bytes'])} B", f"{fmt_int(s['stack_estimate_bytes'])} B of {kib(s['stack_bytes'])}"],
    ]
    for fr in s["largest_frames_on_chain"][:4]:
        name = fr["function"]
        if name.startswith("<"):
            name = re.split(r"[< ]", name[1:])[0] + ", a method"
        rows.append(["  frame on that path", name, f"{fmt_int(fr['frame'])} B"])
    parts.append(table(["Item", "Detail", "Size"], rows, numeric=(2,)))
    parts.append(f"<p class='note'>tools/firmware/size_report.py: frame sizes from the disassembly, direct calls "
                 f"only ({s['indirect_calls_not_followed']} indirect calls not followed), plus the exception frame. "
                 "CI prints this table and uploads a UF2 image.</p>")

    parts.append("<h2>Not tested until the board arrives</h2>")
    parts.append(table(["Part", "State"], NOT_ON_HARDWARE))
    parts.append("<p class='note'>The checks for these are in docs/bring-up.md.</p>")

    parts.append("<p class='note' style='margin-top:8pt;color:#666'>Generated by tools/report/device_report.py from "
                 f"test output, the firmware ELF and a libFuzzer log. Data: {STEM}.json.</p></body></html>")
    write_pdf("".join(parts), STEM)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("collect")
    c.add_argument("--fuzz-logs", help="directory with flash_parse.log")
    c.add_argument("--sd-damage-runs", type=int, default=10000, help="randomly damaged images per file system")
    r = sub.add_parser("render")
    r.add_argument("json", nargs="?", default=str(OUT / f"{STEM}.json"))
    args = ap.parse_args()
    collect(args) if args.cmd == "collect" else render(args)


if __name__ == "__main__":
    main()
