# Threat model

What qoima tries to protect, against whom, and where the protection ends.
The code is at 0.x and has not been audited, so everything below is a
design claim backed by tests, not a guarantee.

## What is protected

- The wallet seed (BIP-39 entropy and passphrase) and every key derived
  from it.
- The vault: bank account numbers, card numbers, passwords, notes.
- The decision to sign: nothing is signed unless the user saw the
  transaction on the device and pressed Sign.

## Assumptions

- The device's own firmware is the code in this repository, built by the
  owner. Firmware signing and reproducible builds are on the roadmap, not
  done.
- The online computer or phone is hostile. It can send any PSBT, any QR
  code, any number of frames. It never receives secret data, only PSBTs,
  signatures and public keys.
- There is no data link apart from QR codes and the microSD card, which
  carries unsigned and signed PSBTs only. No USB data, no radio.
- The PIN is the only secret the user types. The device secret is
  32 random bytes that never leave the device (on the RP2350, OTP memory
  once provisioning exists, until then the flash; in the simulator, a file
  next to the data, which protects nothing).

## Against a hostile host

- PSBT review refuses what it cannot verify: inputs without UTXO data,
  inputs that are not ours, script types other than P2WPKH, mixed
  networks. Change is recognised only when the device derives the same
  key on its change path; a PSBT's claim of ownership is not trusted
  (`review.rs`, tests in `crates/qoima-core/tests/review.rs` and the
  regtest end-to-end test).
- Parsers of untrusted input (PSBT, transactions, addresses, CBOR, UR,
  fountain parts, stored records) are fuzzed and refuse malformed or
  non-canonical input. The fountain decoder bounds message size
  (1 MiB), fragment count (4096) and the number of mixed parts it keeps.
- Exported data is public: the account's extended public key, its
  fingerprint and derivation path. A crypto-account UR with a private key
  is refused on input.

## Against theft of the device

- Seed and vault are encrypted with XChaCha20-Poly1305 under a random data
  key. That key is wrapped under a key derived from
  Argon2id(PIN, salt) and the device secret with HMAC-SHA256
  (`docs/format.md`). Reading the flash alone gives neither the PIN nor
  the data, as long as the device secret stays in OTP.
- The failure counter is written before the PIN is checked and reset
  only after a correct PIN, so cutting power during the check costs an
  attempt. On the device the counter has its own flash store whose writes
  are atomic (`docs/format.md`, "On flash"); tests cut the power at every
  erase and program step, with the interrupted operation undone, done or
  torn, and check that the counter never goes back. After 10 wrong PINs in a row (configurable from 1 to 100) the
  key blob is erased first, which alone makes every record unreadable,
  then the records.
- Each record's type, id and format version are authenticated as
  associated data, so records cannot be swapped between slots or replayed
  as another type.

Someone who can read both flash and OTP (for example by decapping the
chip) gets an offline search over PINs, slowed only by Argon2id. A
six-digit PIN does not survive that. A longer PIN or passphrase does.

## Argon2id on the device

The RP2350 build gives Argon2id 256 KiB of memory, 24 passes and one lane
(`Settings::DEVICE`). The key blob stores the parameters, so a vault set
up with other values (0.1.0 used 16 passes) still opens.

The RAM budget, from `firmware/memory.x` and `firmware/src/budget.rs`:

| Region | Size |
|---|---|
| SRAM0 to SRAM7, used by the firmware | 512 KiB |
| Stack, top of RAM, MSPLIM set to its bottom | 32 KiB |
| Heap | 416 KiB |
| Other statics | 380 bytes; the 15 KiB display band and the vault live on the heap |
| Argon2id work area at unlock | 256 KiB of the heap, 160 KiB left over |

The linker refuses a layout where the statics reach the stack, a
compile-time check keeps room beside the work area for the display band
and a full vault (two 64 KiB copies), and the boot self-test allocates
the work area once. The static stack estimate of the firmware is 15.3 KiB
of the 32 KiB (`tools/firmware/size_report.py`, direct calls only).

Why 256 KiB is enough here:

- The key-encryption key is `HMAC-SHA256(device secret, Argon2id(PIN))`.
  Someone with a copy of the flash but not the device secret has nothing
  to search offline, whatever the Argon2id cost.
- On the device, the failure counter allows 10 guesses (by default)
  before the keys are erased. Someone who can rewrite flash can reset
  the counter (see "Known limits"); each guess then still takes about a
  second, so the million six-digit PINs take about 12 days.
- Argon2id carries the load only when flash and the device secret are
  both read out. Then each PIN guess costs 6,144 block computations over
  256 KiB. Our own code does the whole derivation in 1.6 ms on one core
  of the development machine (Apple M4), so all one million six-digit
  PINs take under half an hour there, and optimised crackers are faster.
  Against that attacker only a long PIN or passphrase helps.

More memory would leave too little heap for the rest of the firmware;
more passes would make every unlock slower for little gain.

### Unlock time, estimated

The RP2350 is not on the bench yet, so the time is an estimate:

- `tools/firmware/argon2_cycles.py` reads the disassembly of the firmware,
  counts the instructions one block executes (the compression function
  with its loops multiplied out, the 1 KiB copy and the index
  arithmetic around it): 18,289. Weighed with Cortex-M33 instruction
  timings, that is 19,800 to 29,000 cycles, 132 to 194 µs per block at
  150 MHz.
- 256 KiB and 24 passes are 6,144 blocks: **0.8 to 1.2 s, about 0.9 s
  expected**, plus about 0.1 s of flash writes for the failure counter.
- On the host, `cargo run --release -p qoima-storage --example
  kdf_timing -- 256 24 24 24` measures the same derivation at 1.6 ms
  once the clock has ramped up (the first, cold runs take up to 3.5 ms).
  The estimate is about 580 times slower, which fits a clock 29 times
  lower, 32-bit instead of 64-bit arithmetic and an in-order core.

The model assumes the code stays in the 16 KiB XIP cache and that SRAM
has no wait states. The bring-up checklist measures the real time.

## Constant time

Every function in `qoima-crypto` that handles secret data documents its
timing behaviour in a `# Constant time` section. In short:

| Code | Claim |
|---|---|
| SHA-256, SHA-512, RIPEMD-160, BLAKE2b, HMAC, PBKDF2, HMAC_DRBG | No branches or memory indices depend on data; time depends on lengths only. |
| ChaCha20, Poly1305, XChaCha20-Poly1305 | Same. The tag is compared with `ct::eq_bytes` before anything is decrypted. |
| `ct::eq_bytes`, `ct::is_zero_*` | Constant time in contents; the accumulator passes through `core::hint::black_box` so the optimizer cannot add an early exit. That barrier is best effort, not a guarantee. |
| secp256k1 field and scalar arithmetic | Fixed limb loops, masks instead of branches. Inversion uses a public exponent. |
| `Point::mul` (signing nonce, public key from secret) | Fixed sequence of 64 windows; table entries are selected by scanning all 16 with masks. |
| ECDSA signing | RFC 6979 nonce, constant-time scalar multiplication and arithmetic on the key and nonce. |
| Argon2id | Data-independent addressing only in the first half of the first pass. After that, block addresses depend on the password, as RFC 9106 specifies. An attacker watching cache or memory access during unlock learns something about the PIN; combined with the device secret, that alone does not allow an offline search. |
| BIP-39 word lookup | Scans the whole 2048-word list with a constant-time compare, so which word matched does not show in the timing. Splitting the sentence and counting words is not constant time. |

Assumptions behind the table:

- Long multiplies take a fixed time. The secp256k1 code uses 64-bit
  limbs with 128-bit products; for thumbv8m these compile to `UMULL` and
  `UMLAL` with no library calls (checked in the generated assembly). We
  assume those take a fixed number of cycles on the Cortex-M33. Older
  cores such as the Cortex-M3 end long multiplies early, so this still
  has to be measured on the RP2350. On the host, the 64-bit multiply of
  current x86-64 and Apple CPUs is fixed-time.
- The only division instructions in `qoima-crypto` for thumbv8m are in
  Argon2id, where they work on public parameters in the data-independent
  half.
- The compiler does not turn mask selection back into branches. This is
  checked by statistical timing tests (dudect) on the development
  machine, not yet on the RP2350, and not by reading the generated code.
- Code that handles only public data (PSBT parsing, signature
  verification, address encoding, UR and QR) is allowed to be variable
  time.

The dudect results are in `docs/reports/`. AEAD open with a forged tag
crossed the usual threshold of |t| = 5 in two 3-minute sessions. After
the barrier went into `ct::eq_bytes`, two 15-minute sessions stayed below
3.2. Whether the barrier fixed a real leak or the early readings were
noise is not known.

## Zeroization

Secret buffers owned by the code (keys, seeds, PIN bytes, decrypted
records, mnemonic phrases) are overwritten with volatile writes when they
are dropped. Copies the compiler keeps in registers or spills to the
stack, and copies made by the standard library in the simulator (for
example while reading a line of input), are not erased.

## Known limits

- No secure element. Power analysis, electromagnetic probing and fault
  injection (glitching the clock or supply to skip the PIN check or
  corrupt a signature) are outside what the software can defend against.
  The RP2350 has some glitch detection; qoima does not rely on it yet.
- Signing covers single-key native SegWit only. Anything else is refused.
- The failure counter is stored next to the data. An attacker who can
  rewrite flash can restore an older counter and keep guessing on the
  device (each guess still pays for Argon2id). A monotonic counter in OTP
  would close this; `docs/otp.md` has the design, the code is not written.
- Until OTP provisioning exists, the device secret sits in flash, so a
  flash dump is enough for an offline PIN search.
- The simulator's device secret is a plain file. The simulator is for
  testing the flows, not for holding real funds.

## Not done yet

- Nothing has run on a board. The firmware builds in CI and its parts
  are tested on the host; the display, card, flash and TRNG drivers are
  checked with `docs/bring-up.md` once the board is here.
- No OTP code: the device secret is in flash, and the failure counter
  can be rolled back by rewriting flash (see above).
- No secure boot or signed firmware, and the SWD debug port is open.
  Anyone holding the device can read the flash, device secret included,
  or load other firmware.
- The unlock time is an estimate, not a measurement.
- The device creates a wallet but cannot restore one from words, and
  vault entries cannot be added on the device yet.
- The card is read with embedded-sdmmc. `qoima-sd` checks the partition
  table and boot sector first and bounds every block access, and the
  crate's overflow checks are off so that bad values turn into errors.
  A crafted card may still find a panic in it. A panic zeroes the heap
  and the free stack, lights the red LED and stops; the last screen
  stays visible until the device is unplugged. It never signs.
- Only short (8.3) file names are read on the card.
- Setup writes the key blob and the seed in two steps. A power cut
  between them leaves a wallet without a seed, which asks for a wipe.
- The UF2 image lacks the extra block for the RP2350-E10 erratum;
  picotool loads the ELF if a board refuses the UF2.
