# Bringing up the board

How to wire, flash and check the first qoima board. The firmware has
been built and tested on the host only; this list is what to check once
it runs on the real parts. Use testnet, signet or regtest only (mainnet
is not offered before the audit).

## Parts

| Part | Notes |
|---|---|
| Raspberry Pi Pico 2 with male headers | RP2350A, 4 MiB flash |
| Pimoroni Pico Display Pack 2.0 | ST7789 320x240, buttons A, B, X, Y, RGB LED. Plugs onto the Pico |
| microSD breakout with SPI pins, 3.3 V | No 5 V level shifter needed. Pull-ups on the data lines help |
| Dual expander (Pimoroni Pico Omnibus) or wires soldered to the Pico | The pack covers the headers; the card needs five pins |
| microSD card, 2 to 32 GB | FAT32 or FAT16 with an MBR partition table, see below |
| Micro-USB cable | Power and flashing |

## Wiring

The display pack uses its own pins and needs no wiring. The firmware
expects this layout (`firmware/src/main.rs`):

| Function | GPIO | Pico pin |
|---|---|---|
| Display SPI0 SCK, MOSI | GP18, GP19 | 24, 25 |
| Display CS, DC, backlight | GP17, GP16, GP20 | 22, 21, 26 |
| Buttons A, B, X, Y (to ground) | GP12, GP13, GP14, GP15 | 16, 17, 19, 20 |
| LED red, green, blue (low is on) | GP6, GP7, GP8 | 9, 10, 11 |
| microSD SCK (SPI1) | GP26 | 31 |
| microSD MOSI (card DI) | GP27 | 32 |
| microSD MISO (card DO) | GP28 | 34 |
| microSD CS | GP22 | 29 |
| microSD power | 3V3_OUT | 36 |
| microSD ground | GND | 38 |

The card starts at 400 kHz and runs at 12.5 MHz after that. If it does
not start, keep the wires short and add 10 kΩ from MISO to 3.3 V.

Format the card with an MBR partition table and one FAT32 partition. On
macOS: `diskutil eraseDisk FAT32 QOIMA MBRFormat /dev/diskN` (check N
with `diskutil list` first). On Linux: an msdos partition table and
`mkfs.vfat -F 32` on the first partition. Cards without a partition
table, GPT and exFAT are refused.

## Flashing

From CI: every run of the `ci` workflow keeps the `qoima-firmware`
artifact, which holds `qoima-firmware.uf2` and the ELF.

1. Hold BOOTSEL and plug the Pico in. A drive named `RP2350` appears.
2. Copy `qoima-firmware.uf2` to it. The board restarts into qoima.

Building it yourself:

```sh
rustup target add thumbv8m.main-none-eabihf
cd firmware
cargo build --release
python3 ../tools/firmware/elf2uf2.py target/thumbv8m.main-none-eabihf/release/qoima-firmware qoima.uf2
```

With picotool installed and the board in BOOTSEL mode, `cargo run
--release` loads and starts the ELF (`picotool load -u -v -x -t elf`).
If the board does not take the UF2 by drag and drop, use picotool. With
a debug probe on SWD: `probe-rs run --chip RP235x
target/thumbv8m.main-none-eabihf/release/qoima-firmware`.

## First boot

The self-tests run at every boot, before the flash or the card is
touched: known-answer tests (SHA-256, BIP-39, BIP-84, ECDSA,
XChaCha20-Poly1305), an allocation of the 256 KiB Argon2id work area, a
store and unlock round trip in RAM, and a check that 4 KiB of stack is
left.

| Step | Expect |
|---|---|
| Plug in | "Self-tests, about 1 second", then a summary: Self-tests passed, Stack N of 32 KiB (expect N under 20), Flash store empty, Secret new, in flash. The LED stays off |
| Look at the screen | Title bar at the top and readable text. Button hints A and B on the left, X and Y on the right, next to the real buttons. Amber accents, dark background |
| Y on Welcome | Network choice, then 24 words on two pages, then a hold of Y to confirm they are written down |
| New PIN | A and X change the digit, Y adds it, holding Y finishes, B deletes. Entered twice. "Setting up" for about 2 seconds, then Home |
| Unplug and plug in | The summary says Flash store ok and Secret in flash, then Enter PIN |
| Time "Checking PIN" | Estimated 0.9 to 1.3 s (`docs/threat-model.md`). Note the real time |
| Card | Save an unsigned testnet PSBT, binary or base64, in the top folder as `TX.PSB` (a long name like `payment.psbt` shows as `PAYMEN~1.PSB`). Home, "Sign PSBT from card": the file is listed; each output shows its full address and amount, then the fee, with change marked as verified |
| Sign | Hold Y for 2 s on the last page. The animated QR code appears; note how far from the screen a phone wallet such as Sparrow still reads it. Y saves `TX-S.PSB` next to the input |
| Card out | Pull the card and choose "Sign PSBT from card": "No card", nothing signed |
| Vault | Entries added in the simulator do not move to the device yet; check that the vault list opens and says it is empty |

If the picture is wrong: text mirrored or rotated means the
`MADCTL_LANDSCAPE` value in `firmware/src/display.rs` is wrong for this
panel; blue where amber should be means the RGB/BGR bit of MADCTL; a
white background means the panel does not want `INVON`.

The red LED means the device stopped: a failed self-test, a flash error
or a panic. A self-test failure names the test on the screen. A panic
leaves the screen as it was, zeroes the RAM that held keys and halts.

## Power cuts

The PIN counter is written before the PIN is checked, and every flash
write keeps the old copy until the new one is complete. To check this on
the board:

1. Enter a wrong PIN and unplug while "Checking PIN" is on screen. After
   plugging in, Enter PIN must say "9 attempts left before the device
   erases itself". Repeat: the number only goes down.
2. Enter the right PIN: the device opens, and the next wrong PIN says
   9 attempts left again.
3. Unplug at random moments during "Setting up" on a fresh device. After
   plugging in the device shows Welcome or Enter PIN. A cut between the
   key blob and the seed leaves a wallet without a seed: after the PIN
   it shows "Storage damaged" and offers to wipe.
4. Unplug during "Erasing" while wiping: the device comes back with the
   old wallet (Enter PIN) or wiped (Welcome), nothing in between.

The summary must never say "damaged" for the flash store after these
cuts.

## Starting over

The store is the last 144 KiB of flash, `0x103DC000` to `0x10400000`.
In BOOTSEL mode, `picotool erase -r 0x103DC000 0x10400000` removes the
wallet, the counter and the development device secret; the next boot
creates a new secret. "Device secret missing" at boot means the flash
holds a vault but not its secret, for example after part of the store
was erased; erasing the whole store is the only way out.
