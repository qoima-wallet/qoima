# Changelog

All notable changes are listed here. The project follows
[Semantic Versioning](https://semver.org/); before 1.0 any release may
change formats and APIs.

## [Unreleased]

## [0.2.1] - 2026-12-29

### Fixed

- Release metadata for Zenodo in `.zenodo.json`. Zenodo did not accept the
  list of licenses in `CITATION.cff`, so 0.2.0 was not archived. No code
  changes.

## [0.2.0] - 2026-12-29

### Added

- `qoima-storage`: a store on NOR flash that survives power loss. Each
  blob is kept in two copies with sequence numbers and a SHA-256, so a
  write is atomic; old key blobs are erased once a new one is in place.
  The PIN counter, the vault and a configuration blob each get one
  (`docs/format.md`, "On flash"). Tested with simulated power cuts at
  every erase and program step, torn writes included, and a new fuzz
  target, `flash_parse`.
- Interfaces for the device secret and a monotonic counter in OTP, with
  a design in `docs/otp.md`. Nothing writes OTP yet.
- `qoima-ui`: the device's screens and buttons for the 320x240 display
  and the four buttons of the Pico Display Pack. Setup with 24 words,
  PIN entry, the review of a PSBT from the microSD card page by page,
  hold-to-sign, the signed PSBT as an animated BC-UR QR code (version 9
  at most, 4 pixels per module), the vault with secrets shown only while
  Y is held, and wiping. Drawn in 24-row bands, so the firmware needs a
  15 KiB pixel buffer. Every screen has a PNG snapshot test.
- `qoima-sim device`: the same screens on the desktop, driven by a script
  of button presses, with a directory as the card and PNG screenshots.
- Firmware for the Pico 2 with the Pimoroni Pico Display Pack 2.0 and a
  microSD breakout on SPI1: ST7789 display drawn in bands, the four
  buttons, the flash store in the last 144 KiB of flash (boot ROM
  functions through embassy-rp), the card, the TRNG reseeding an
  HMAC-DRBG on every request, and the device flow of `qoima-ui`. Boot
  screens show the self-tests, the stack used and the flash store state.
  A panic zeroes the heap and the unused stack, lights the red LED and
  stops. It builds and is size-checked in CI. It has not run on a board
  yet.
- A development device secret in the flash configuration store until OTP
  provisioning exists (`development_secret`), created on first boot and
  never replaced under an existing vault.
- CI reports flash, RAM and a static stack estimate for the firmware and
  uploads a UF2 image (`tools/firmware/`).
- `qoima-sd`: PSBT files on a FAT16 or FAT32 microSD card, through
  embedded-sdmmc. The partition table and boot sector are checked before
  use. Listing and reading never write to the card. A failed block
  access fails the whole operation, and a written file only counts as
  saved once it reads back the same. Tested against FAT images with the
  card missing, pulled or tearing a block at every write, losing writes,
  failing reads, and damaged at random.
- `docs/bring-up.md`: parts, wiring with pin numbers, flashing, and the
  checks for the first boot and for power cuts on the board.
- A device verification report (`docs/reports/qoima-device-verification.pdf`,
  `tools/report/device_report.py`): RAM budget, Argon2id timing
  estimate, power-cut and microSD fault counts, screens and firmware
  size.

### Changed

- embedded-sdmmc is built without overflow checks in every profile. It
  does arithmetic on values read from the card, and with the checks on a
  damaged card could panic the device. Block numbers that wrap land
  outside the card, and `qoima-sd` refuses them.
- Review screens list each output as one item (amount, owner, address),
  so a display can keep an output on one page.
- Device Argon2id settings are 256 KiB and 24 passes (16 before). Vaults
  keep the parameters they were made with. The firmware's RAM layout is
  in `firmware/src/budget.rs`: a 32 KiB stack guarded by MSPLIM and a
  416 KiB heap; the unlock time estimate is in `docs/threat-model.md`.

## [0.1.0] - 2026-12-24

### Added

- `qoima-crypto`: SHA-256, SHA-512, RIPEMD-160, BLAKE2b, HMAC, PBKDF2,
  HMAC_DRBG, ChaCha20, Poly1305, XChaCha20-Poly1305, Argon2id and
  secp256k1 ECDSA, written from the specifications with no dependencies.
- `qoima-core`: BIP-39, BIP-32, BIP-84 accounts, addresses (BIP-173,
  BIP-350), output descriptors, PSBT version 0, the review model shown
  before signing, P2WPKH signing, screens as data and boot self-tests.
- `qoima-storage`: encrypted seed and vault (bank accounts, passwords,
  notes) with a PIN, a device secret and a failure counter that wipes the
  keys after 10 wrong PINs. Format in `docs/format.md`.
- `qoima-transport`: CBOR subset, Bytewords, multi-part UR with fountain
  codes, `crypto-psbt`, `crypto-account`, `crypto-output`, and a QR code
  encoder.
- `qoima-sim`: command-line simulator of the device.
- `qoima-firmware`: RP2350 skeleton that boots and runs the self-tests.
- Tests against official vectors, Wycheproof, differential tests against
  libsecp256k1, RustCrypto, rust-bitcoin, the `ur` crate, `qrcode` and
  `rqrr`, fuzz targets, timing checks, and an end-to-end test against
  Bitcoin Core on regtest. Reports in `docs/reports/`.

[Unreleased]: https://github.com/qoima-wallet/qoima/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/qoima-wallet/qoima/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/qoima-wallet/qoima/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/qoima-wallet/qoima/releases/tag/v0.1.0
