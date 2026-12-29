# Device secret and counter in OTP (design)

Status: design only. The firmware reads nothing from OTP yet and has no
code that writes OTP. OTP bits can be set once and never cleared, so a
wrong row number or a wrong bit costs the chip; every step below needs
testing on a spare board before it goes into a release.

## What goes there

The RP2350 has 8 KiB of one-time programmable memory: 4,096 rows of
24 raw bits (16 data bits when ECC is used), in 64 pages of 64 rows. The
boot ROM defines the rows at the bottom (chip ID, random ID at rows
0x04 to 0x0b, CRIT1 at 0x40 with SECURE_BOOT_ENABLE, DEBUG_DISABLE and
SECURE_DEBUG_DISABLE) and the boot keys and page locks at the top (page
lock rows from 0xf80). qoima would use two user pages between them; the
exact pages are picked at bring-up from the datasheet's table of OTP
rows.

- **Device secret.** 32 random bytes from the TRNG, written with ECC into
  one page, read back and compared, then that page locked: `PAGEn_LOCK1`
  set so that non-secure code cannot read it (LOCK_NS inaccessible) and
  secure code can only read it (LOCK_S read-only). The firmware runs in
  secure mode and keeps reading it.
- **Monotonic counter.** A run of raw rows used as a thermometer: every
  PIN attempt sets one more bit, the value is the number of bits set
  (`qoima_storage::otp::Thermometer`). Bits cannot be cleared, so the
  value cannot be rolled back by rewriting flash, and a torn write leaves
  the old value or one more.

## How the counter is used

The flash counter today can be reset by someone who rewrites flash. With
OTP:

1. Before each PIN check, set one more OTP bit. If that fails, do not
   check the PIN.
2. After a correct PIN, store in flash the OTP value at that moment, with
   an HMAC-SHA256 under a key derived from the device secret.
3. Failures since the last correct PIN = OTP value - stored value. An
   attacker can replay an older stored value, but older values are
   smaller and give more failures, not fewer; a forged value fails the
   HMAC without the device secret.

Every unlock burns a bit, so the counter is a finite resource: 8 pages
of raw rows are 512 rows, 12,288 attempts. Two unlocks a day last about
16 years. `MonotonicCounter::remaining` reports what is left, and the
device should warn well before it runs out.

## What else it needs

- Secure boot (SECURE_BOOT_ENABLE and a boot key) and debug disabled
  (DEBUG_DISABLE or SECURE_DEBUG_DISABLE). Without them, a debugger or
  other firmware reads the OTP secret like any other memory, and the
  lock protects nothing.
- A provisioning step behind an explicit build feature and an on-device
  confirmation, since every write is permanent.

Until then the firmware keeps a randomly generated device secret in the
flash configuration store (`qoima_storage::flash::development_secret`,
format in `docs/format.md`). It is drawn from the TRNG on the first boot
and is never replaced once a vault exists; a vault without it stops the
boot with a "Device secret missing" screen. That protects nothing against
someone who reads the flash, and the boot and setup screens say so.

## Interfaces

`qoima_storage::otp` defines `DeviceSecret`, `MonotonicCounter` and
`OtpRows` (raw 24-bit rows), the `Thermometer` counter over `OtpRows`,
and `SimOtp` for host tests. An RP2350 `OtpRows` would wrap the boot ROM's
`otp_access` function (the HAL's `otp::read_raw_word` and
`otp::write_raw_word`); it is not written yet.
