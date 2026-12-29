# Storage format, version 1

This is what `qoima-storage` writes. The test vectors in
`crates/qoima-storage/tests/vectors/storage_format.json` follow it, and a
test decrypts them with RustCrypto using only this document.

All integers are little-endian. Lengths are in bytes.

## Slots

The device keeps three kinds of blobs. How they map to storage is up to the
platform: the simulator uses one file per slot, written to a temporary file,
synced, and renamed over the old one. Every write must be atomic.

| Slot | Contents |
|---|---|
| keys | KDF parameters, failure limit, salt, wrapped data key |
| counter | wrong PINs since the last correct one |
| entry 0 | the seed |
| entry 1, 2, ... | vault entries |

## Header

Every blob starts with 10 bytes:

| Offset | Length | Field |
|---|---|---|
| 0 | 4 | magic `51 4f 49 4d` ("QOIM") |
| 4 | 1 | format version, `01` |
| 5 | 1 | record type |
| 6 | 4 | record id |

| Type | Name | Id |
|---|---|---|
| `01` | keys | 0 |
| `02` | counter | 0 |
| `10` | seed | 0 |
| `20` | bank account | 1 or more |
| `21` | password | 1 or more |
| `22` | note | 1 or more |

A reader rejects an unknown version, an unknown type, and an id outside the
range for its type.

## Keys (114 bytes)

| Offset | Length | Field |
|---|---|---|
| 0 | 10 | header, type `01`, id 0 |
| 10 | 4 | Argon2id memory, KiB (64 to 1,048,576) |
| 14 | 4 | Argon2id passes (1 to 64) |
| 18 | 4 | Argon2id lanes (1 to 16) |
| 22 | 4 | failure limit (1 to 100, default 10) |
| 26 | 16 | salt |
| 42 | 24 | nonce |
| 66 | 32 | wrapped data key |
| 98 | 16 | tag |

Bytes 0 to 41 are the associated data. The data key is 32 random bytes,
encrypted with XChaCha20-Poly1305 under the key-encryption key:

```text
S   = Argon2id(password = PIN, salt, memory, passes, lanes, tag length 32,
               version 0x13, no secret, no associated data)      RFC 9106
KEK = HMAC-SHA256(key = device secret, "qoima/kek/v1" || S)     RFC 2104
```

The device secret is 32 bytes that never leave the device: a file next to
the slots in the simulator, OTP memory on the RP2350. Changing the PIN
writes a new keys blob (new salt and nonce) around the same data key.

## Counter (14 bytes)

| Offset | Length | Field |
|---|---|---|
| 0 | 10 | header, type `02`, id 0 |
| 10 | 4 | failures |

The counter is not encrypted. Unlocking goes like this:

1. Read keys and counter. A missing or malformed counter counts as
   `limit - 1`.
2. If failures ≥ limit, erase everything and stop.
3. Write failures + 1. If the write fails, stop without checking the PIN.
4. Derive the KEK and open the data key.
5. On success write 0. On failure, if failures + 1 = limit, erase
   everything.

Erasing removes the keys blob first, then the counter and the entries.

## Entry records

| Offset | Length | Field |
|---|---|---|
| 0 | 10 | header |
| 10 | 24 | nonce |
| 34 | n | ciphertext |
| 34 + n | 16 | tag |

XChaCha20-Poly1305 under the data key, with the 10-byte header as
associated data, so a record copied to another slot or relabelled with
another type fails to open. The nonce is random. n is at most 65,536.

## Entry payloads

A payload is a fixed list of fields for its type. A field is a 2-byte length
and that many bytes. Text is UTF-8. Nothing may follow the last field.

| Type | Fields |
|---|---|
| seed | network (1 byte: 0 mainnet, 1 testnet, 2 signet, 3 regtest), BIP-84 account (4 bytes, below 2^31), then fields: BIP-39 entropy (16, 20, 24, 28 or 32 bytes), passphrase (printable ASCII, may be empty) |
| bank account | name, bank, account number or IBAN, card number, notes |
| password | title, user name, password, URL, notes |
| note | title, text |

Card numbers are stored in full and shown masked (every digit but the last
four replaced by `*`) unless the user asks to see them.

## On flash

On the RP2350 the slots live in the last 144 KiB of the 4 MiB flash
(`qoima_storage::flash`, `Layout::standard`). Flash is erased in 4 KiB
sectors and programmed in 256-byte pages; programming only clears bits.

| Sectors | Store | Contents |
|---|---|---|
| 0, 1 | counter, copies A and B | the counter blob |
| 2, 3 | configuration, A and B | device settings kept across a wipe |
| 4 to 19, 20 to 35 | vault, A and B | the key blob and all entry records, as one image |

Each store keeps its contents in two copies. A copy starts with a
56-byte header:

| Offset | Length | Field |
|---|---|---|
| 0 | 4 | magic `51 4f 46 53` ("QOFS") |
| 4 | 1 | version, `01` |
| 5 | 1 | store: `01` counter, `02` configuration, `03` vault |
| 6 | 2 | zero |
| 8 | 8 | sequence number, from 1 |
| 16 | 4 | length of the contents |
| 20 | 4 | zero |
| 24 | 32 | SHA-256 of bytes 0 to 23 and the contents |

The contents follow the header. A copy is valid if the header fields are
in range and the hash matches; the valid copy with the higher sequence
number is current.

A write goes to the other region: its sectors are erased, the new copy
is programmed with the next sequence number, read back and checked. Only
then does it count. Power lost at any point leaves either the old copy or
the new one current. The vault and configuration stores then erase the
older copy, so a key blob wrapped under an old PIN does not stay in
flash; this also happens when the store is opened, in case power was
lost before. The counter keeps its older copy, which holds nothing
secret, and saves an erase on every PIN attempt.

The hash only detects copies that were not completely written. It is not
a MAC: anyone who can write the flash can write a valid copy. The records
inside are authenticated on their own (see above).

In a development build the configuration blob holds the device secret
until OTP provisioning exists (`docs/otp.md`): the 8 bytes `QOIMADS1`,
then the 32-byte secret, 40 bytes in all. The firmware creates it on the
first boot and never replaces it once a key blob exists
(`qoima_storage::flash::development_secret`).

The vault image is a 4-byte item count, then for each item a type byte
(`01` key blob, `02` entry), a 4-byte id (0 for the key blob), a 4-byte
length and that many bytes. Items are sorted by type and id, appear once,
and nothing follows the last one. Each copy holds up to 65,480 bytes.
