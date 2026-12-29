//! Storage on NOR flash that survives power loss.
//!
//! [`Flash`] is what the store needs from the chip: read, erase a 4 KiB
//! sector, program a 256-byte page. That is how the RP2350's XIP flash is
//! written through the boot ROM, and what [`SimFlash`] simulates, power
//! cuts and torn writes included.
//!
//! [`AbStore`] keeps one blob in two regions, A and B. Each copy carries a
//! sequence number and a SHA-256 over its header and contents. A write
//! goes to the region that does not hold the current copy and is read back
//! before it counts, so a power cut at any point leaves the old copy or the
//! new one, never a mix: a copy that was not completely programmed fails
//! its hash. With `scrub` set, the older copy is erased once the new one is
//! in place, so old key blobs do not linger.
//!
//! [`FlashStore`] puts the device's slots on three such stores: the PIN
//! failure counter, the vault (key blob and records, one image) and a small
//! configuration blob. The layout is in `docs/format.md`.
//!
//! The SHA-256 detects incomplete writes; it is not a MAC. Anyone who can
//! write the flash can also write a valid copy, which is why the parsers
//! here treat flash contents as untrusted and the records inside are
//! authenticated on their own (`crate::device`).

use crate::device::{Rng, Slot, Store, StoreError};
use crate::format::{HEADER_LEN as RECORD_HEADER_LEN, MAX_PLAINTEXT, NONCE_LEN, TAG_LEN};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use qoima_crypto::hash::HashFunction;
use qoima_crypto::sha256::Sha256;
use qoima_crypto::zeroize::Zeroizing;

/// Erase unit, bytes.
pub const SECTOR_SIZE: u32 = 4096;
/// Program unit, bytes.
pub const PAGE_SIZE: usize = 256;

/// A flash operation failed. Carries no data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlashError;

impl From<FlashError> for StoreError {
    fn from(_: FlashError) -> StoreError {
        StoreError
    }
}

/// NOR flash as the store sees it. Offsets are relative to the start of
/// the area the store may use.
pub trait Flash {
    /// Size of the area in bytes, a multiple of [`SECTOR_SIZE`].
    fn size(&self) -> u32;
    /// Reads `buf.len()` bytes at `offset`.
    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), FlashError>;
    /// Sets the sector at `offset` (a multiple of [`SECTOR_SIZE`]) to `0xff`.
    fn erase_sector(&mut self, offset: u32) -> Result<(), FlashError>;
    /// Programs the page at `offset` (a multiple of [`PAGE_SIZE`]).
    /// Programming only clears bits: the page becomes `old & data`.
    fn program_page(&mut self, offset: u32, data: &[u8; PAGE_SIZE]) -> Result<(), FlashError>;
}

/// A run of whole sectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// First byte, a multiple of [`SECTOR_SIZE`].
    pub offset: u32,
    /// Number of sectors, at least 1.
    pub sectors: u32,
}

impl Region {
    fn len(&self) -> u32 {
        self.sectors * SECTOR_SIZE
    }

    fn end(&self) -> u32 {
        self.offset + self.len()
    }

    /// Largest blob a copy in this region can hold.
    pub fn capacity(&self) -> usize {
        self.len() as usize - COPY_HEADER_LEN
    }
}

/// Magic at the start of every copy.
pub const COPY_MAGIC: [u8; 4] = *b"QOFS";
/// Version of the copy header.
pub const COPY_VERSION: u8 = 1;
/// Length of the copy header: magic, version, kind, two zero bytes,
/// sequence number (8), length (4), four zero bytes, SHA-256 (32).
pub const COPY_HEADER_LEN: usize = 56;

/// How an [`AbStore`] looked when it was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// Both regions erased: nothing was ever written.
    Blank,
    /// A valid copy was found.
    Ok,
    /// Neither region holds a valid copy, and at least one is not erased.
    /// Power cuts cannot cause this once a first write has completed; it
    /// means the flash was damaged or changed. The store reads as empty.
    Unreadable,
}

/// One blob, kept in two regions so that replacing it is atomic.
#[derive(Clone, Debug)]
pub struct AbStore {
    kind: u8,
    regions: [Region; 2],
    scrub: bool,
    current: Option<Current>,
    health: Health,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Current {
    index: usize,
    seq: u64,
    len: u32,
}

fn header_bytes(kind: u8, seq: u64, len: u32) -> [u8; 24] {
    let mut h = [0u8; 24];
    h[..4].copy_from_slice(&COPY_MAGIC);
    h[4] = COPY_VERSION;
    h[5] = kind;
    h[8..16].copy_from_slice(&seq.to_le_bytes());
    h[16..20].copy_from_slice(&len.to_le_bytes());
    h
}

/// The valid copy in `r`, if there is one.
fn check<F: Flash>(flash: &mut F, kind: u8, r: Region) -> Result<Option<(u64, u32)>, FlashError> {
    let mut h = [0u8; COPY_HEADER_LEN];
    flash.read(r.offset, &mut h)?;
    if h[..4] != COPY_MAGIC || h[4] != COPY_VERSION || h[5] != kind || h[6..8] != [0, 0] || h[20..24] != [0; 4] {
        return Ok(None);
    }
    let seq = u64::from_le_bytes(h[8..16].try_into().expect("8 bytes"));
    let len = u32::from_le_bytes(h[16..20].try_into().expect("4 bytes"));
    if len as usize > r.capacity() || seq == 0 {
        return Ok(None);
    }
    let mut hash = Sha256::new();
    hash.update(&h[..24]);
    let mut buf = [0u8; PAGE_SIZE];
    let mut pos = 0u32;
    while pos < len {
        let n = (len - pos).min(PAGE_SIZE as u32) as usize;
        flash.read(r.offset + COPY_HEADER_LEN as u32 + pos, &mut buf[..n])?;
        hash.update(&buf[..n]);
        pos += n as u32;
    }
    Ok(if hash.finalize() == h[24..56] { Some((seq, len)) } else { None })
}

fn sector_is_blank<F: Flash>(flash: &mut F, offset: u32) -> Result<bool, FlashError> {
    let mut buf = [0u8; PAGE_SIZE];
    for p in 0..SECTOR_SIZE / PAGE_SIZE as u32 {
        flash.read(offset + p * PAGE_SIZE as u32, &mut buf)?;
        if buf.iter().any(|&b| b != 0xff) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn region_is_blank<F: Flash>(flash: &mut F, r: Region) -> Result<bool, FlashError> {
    for s in 0..r.sectors {
        if !sector_is_blank(flash, r.offset + s * SECTOR_SIZE)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Erases every sector of `r` that is not already erased.
fn erase_region<F: Flash>(flash: &mut F, r: Region) -> Result<(), FlashError> {
    for s in 0..r.sectors {
        let off = r.offset + s * SECTOR_SIZE;
        if !sector_is_blank(flash, off)? {
            flash.erase_sector(off)?;
        }
    }
    Ok(())
}

impl AbStore {
    /// Opens the store kept in `a` and `b`. `kind` tells the stores on one
    /// chip apart. With `scrub`, the region that does not hold the current
    /// copy is erased here and after every write.
    pub fn open<F: Flash>(flash: &mut F, kind: u8, a: Region, b: Region, scrub: bool) -> Result<AbStore, FlashError> {
        let regions = [a, b];
        let ca = check(flash, kind, a)?;
        let cb = check(flash, kind, b)?;
        let current = match (ca, cb) {
            (Some((sa, la)), Some((sb, _))) if sa >= sb => Some(Current { index: 0, seq: sa, len: la }),
            (Some(_), Some((sb, lb))) => Some(Current { index: 1, seq: sb, len: lb }),
            (Some((s, l)), None) => Some(Current { index: 0, seq: s, len: l }),
            (None, Some((s, l))) => Some(Current { index: 1, seq: s, len: l }),
            (None, None) => None,
        };
        let health = match current {
            Some(_) => Health::Ok,
            None if region_is_blank(flash, a)? && region_is_blank(flash, b)? => Health::Blank,
            None => Health::Unreadable,
        };
        let s = AbStore { kind, regions, scrub, current, health };
        if scrub && let Some(c) = s.current {
            erase_region(flash, regions[1 - c.index])?;
        }
        Ok(s)
    }

    /// How the store looked when it was opened.
    pub fn health(&self) -> Health {
        self.health
    }

    /// Largest blob it can hold.
    pub fn capacity(&self) -> usize {
        self.regions[0].capacity().min(self.regions[1].capacity())
    }

    /// Length of the current blob; `None` when there is none.
    pub fn blob_len(&self) -> Option<u32> {
        self.current.map(|c| c.len)
    }

    /// Sequence number of the current copy (0 when there is none).
    pub fn seq(&self) -> u64 {
        self.current.map_or(0, |c| c.seq)
    }

    /// Reads `buf.len()` bytes of the current blob from `offset`.
    pub fn read<F: Flash>(&self, flash: &mut F, offset: u32, buf: &mut [u8]) -> Result<(), FlashError> {
        let c = self.current.ok_or(FlashError)?;
        let end = offset.checked_add(buf.len() as u32).ok_or(FlashError)?;
        if end > c.len {
            return Err(FlashError);
        }
        flash.read(self.regions[c.index].offset + COPY_HEADER_LEN as u32 + offset, buf)
    }

    /// The whole current blob, or `None`.
    pub fn read_all<F: Flash>(&self, flash: &mut F) -> Result<Option<Vec<u8>>, FlashError> {
        match self.current {
            None => Ok(None),
            Some(c) => {
                let mut v = vec![0u8; c.len as usize];
                self.read(flash, 0, &mut v)?;
                Ok(Some(v))
            }
        }
    }

    /// Replaces the blob. When this returns `Ok`, the new blob is in flash
    /// and read back; if power fails before that, the next [`open`] finds
    /// the old blob or the new one.
    ///
    /// [`open`]: AbStore::open
    pub fn write<F: Flash>(&mut self, flash: &mut F, data: &[u8]) -> Result<(), FlashError> {
        if data.len() > self.capacity() {
            return Err(FlashError);
        }
        let target = self.current.map_or(0, |c| 1 - c.index);
        let seq = self.current.map_or(1, |c| c.seq + 1);
        let r = self.regions[target];
        let len = data.len() as u32;
        let head = header_bytes(self.kind, seq, len);
        let mut hash = Sha256::new();
        hash.update(&head);
        hash.update(data);
        let digest = hash.finalize();

        erase_region(flash, r)?;
        let total = COPY_HEADER_LEN + data.len();
        let byte = |i: usize| -> u8 {
            if i < 24 {
                head[i]
            } else if i < COPY_HEADER_LEN {
                digest[i - 24]
            } else {
                data[i - COPY_HEADER_LEN]
            }
        };
        let mut page = [0xffu8; PAGE_SIZE];
        for p in 0..total.div_ceil(PAGE_SIZE) {
            for (k, b) in page.iter_mut().enumerate() {
                let i = p * PAGE_SIZE + k;
                *b = if i < total { byte(i) } else { 0xff };
            }
            flash.program_page(r.offset + (p * PAGE_SIZE) as u32, &page)?;
        }
        // Read back: the hash, and the bytes themselves.
        if check(flash, self.kind, r)? != Some((seq, len)) {
            return Err(FlashError);
        }
        let mut buf = [0u8; PAGE_SIZE];
        for (k, chunk) in data.chunks(PAGE_SIZE).enumerate() {
            flash.read(r.offset + (COPY_HEADER_LEN + k * PAGE_SIZE) as u32, &mut buf[..chunk.len()])?;
            if buf[..chunk.len()] != *chunk {
                return Err(FlashError);
            }
        }
        self.current = Some(Current { index: target, seq, len });
        self.health = Health::Ok;
        if self.scrub {
            // The new copy is in place; a failure here only delays the
            // erase until the next open.
            let _ = erase_region(flash, self.regions[1 - target]);
        }
        Ok(())
    }

    /// Erases both copies. The older one goes first: erasing the current
    /// copy first would let a power cut bring the older one back.
    pub fn clear<F: Flash>(&mut self, flash: &mut F) -> Result<(), FlashError> {
        let current = self.current.map_or(0, |c| c.index);
        erase_region(flash, self.regions[1 - current])?;
        erase_region(flash, self.regions[current])?;
        self.current = None;
        self.health = Health::Blank;
        Ok(())
    }
}

/// Where the three stores of a [`FlashStore`] live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// PIN failure counter, A and B.
    pub counter: [Region; 2],
    /// Configuration blob, A and B.
    pub config: [Region; 2],
    /// Vault image (key blob and records), A and B.
    pub vault: [Region; 2],
}

/// Sectors per vault copy in [`Layout::standard`] (64 KiB).
pub const VAULT_SECTORS: u32 = 16;

impl Layout {
    /// 36 sectors (144 KiB) from `offset`: counter A and B, configuration
    /// A and B, one sector each, then the vault, 16 sectors per copy.
    pub const fn standard(offset: u32) -> Layout {
        const fn s(base: u32, i: u32, n: u32) -> Region {
            Region { offset: base + i * SECTOR_SIZE, sectors: n }
        }
        Layout {
            counter: [s(offset, 0, 1), s(offset, 1, 1)],
            config: [s(offset, 2, 1), s(offset, 3, 1)],
            vault: [s(offset, 4, VAULT_SECTORS), s(offset, 4 + VAULT_SECTORS, VAULT_SECTORS)],
        }
    }

    /// Bytes used by [`Layout::standard`].
    pub const STANDARD_SIZE: u32 = (4 + 2 * VAULT_SECTORS) * SECTOR_SIZE;

    /// Bytes from the first region's start to the last one's end.
    pub fn span(&self) -> (u32, u32) {
        let all = self.regions();
        let start = all.iter().map(|r| r.offset).min().unwrap_or(0);
        let end = all.iter().map(|r| r.end()).max().unwrap_or(0);
        (start, end)
    }

    fn regions(&self) -> [Region; 6] {
        [self.counter[0], self.counter[1], self.config[0], self.config[1], self.vault[0], self.vault[1]]
    }

    /// Whole sectors, no overlaps, inside a flash of `size` bytes.
    pub fn is_valid(&self, size: u32) -> bool {
        let all = self.regions();
        let ok = all.iter().all(|r| {
            r.sectors > 0
                && r.offset.is_multiple_of(SECTOR_SIZE)
                && r.offset.checked_add(r.sectors.saturating_mul(SECTOR_SIZE)).is_some_and(|e| e <= size)
                && r.len() as usize > COPY_HEADER_LEN
        });
        ok && all
            .iter()
            .enumerate()
            .all(|(i, a)| all[i + 1..].iter().all(|b| a.end() <= b.offset || b.end() <= a.offset))
    }
}

const KIND_COUNTER: u8 = 1;
const KIND_CONFIG: u8 = 2;
const KIND_VAULT: u8 = 3;

/// Largest item in the vault image: a full record.
pub const MAX_ITEM_LEN: usize = RECORD_HEADER_LEN + NONCE_LEN + MAX_PLAINTEXT + TAG_LEN;
/// Most items in the vault image.
pub const MAX_ITEMS: usize = 4096;
const TAG_KEYS: u8 = 1;
const TAG_ENTRY: u8 = 2;

fn slot_key(s: Slot) -> Option<(u8, u32)> {
    match s {
        Slot::Keys => Some((TAG_KEYS, 0)),
        Slot::Entry(id) => Some((TAG_ENTRY, id)),
        Slot::Counter => None,
    }
}

/// One item of the vault image: where its bytes are in the blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Item {
    tag: u8,
    id: u32,
    start: u32,
    len: u32,
}

/// Parses the vault image's directory: a 4-byte item count, then for each
/// item a tag (1 keys, 2 entry), a 4-byte id, a 4-byte length and the
/// bytes. Items are in strictly increasing (tag, id) order; keys has id 0;
/// nothing follows the last item.
/// Reads bytes of the vault image at an offset.
type ReadAt<'a> = &'a mut dyn FnMut(u32, &mut [u8]) -> Result<(), FlashError>;

fn parse_items(read: ReadAt<'_>, len: u32) -> Option<Vec<Item>> {
    let mut b4 = [0u8; 4];
    if len < 4 || read(0, &mut b4).is_err() {
        return None;
    }
    let count = u32::from_le_bytes(b4) as usize;
    if count > MAX_ITEMS {
        return None;
    }
    let mut items: Vec<Item> = Vec::with_capacity(count);
    let mut pos = 4u32;
    for _ in 0..count {
        let mut h = [0u8; 9];
        if pos.checked_add(9)? > len || read(pos, &mut h).is_err() {
            return None;
        }
        let tag = h[0];
        let id = u32::from_le_bytes(h[1..5].try_into().ok()?);
        let n = u32::from_le_bytes(h[5..9].try_into().ok()?);
        let ok_tag = match tag {
            TAG_KEYS => id == 0,
            TAG_ENTRY => true,
            _ => false,
        };
        if !ok_tag || n as usize > MAX_ITEM_LEN || n == 0 {
            return None;
        }
        if let Some(prev) = items.last()
            && (prev.tag, prev.id) >= (tag, id)
        {
            return None;
        }
        let start = pos + 9;
        let end = start.checked_add(n)?;
        if end > len {
            return None;
        }
        items.push(Item { tag, id, start, len: n });
        pos = end;
    }
    (pos == len).then_some(items)
}

fn encode_items(items: &[(u8, u32, Vec<u8>)]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for (tag, id, data) in items {
        v.push(*tag);
        v.extend_from_slice(&id.to_le_bytes());
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(data);
    }
    v
}

struct Inner<F: Flash> {
    flash: F,
    counter: AbStore,
    config: AbStore,
    vault: AbStore,
    /// The vault image's directory, read at open and after every write.
    items: Vec<Item>,
}

/// The device's [`Store`] on flash. See the module documentation.
pub struct FlashStore<F: Flash> {
    inner: RefCell<Inner<F>>,
}

impl<F: Flash> FlashStore<F> {
    /// Opens the stores in `layout`. Fails if the layout does not fit the
    /// flash or a read fails. A vault image whose directory does not parse
    /// is treated like a missing one ([`Health::Unreadable`]).
    pub fn open(mut flash: F, layout: &Layout) -> Result<FlashStore<F>, FlashError> {
        if !layout.is_valid(flash.size()) {
            return Err(FlashError);
        }
        let [ca, cb] = layout.counter;
        let [fa, fb] = layout.config;
        let [va, vb] = layout.vault;
        let counter = AbStore::open(&mut flash, KIND_COUNTER, ca, cb, false)?;
        let config = AbStore::open(&mut flash, KIND_CONFIG, fa, fb, true)?;
        let mut vault = AbStore::open(&mut flash, KIND_VAULT, va, vb, true)?;
        let parsed = match vault.blob_len() {
            None => Some(Vec::new()),
            Some(len) => {
                let v = &vault;
                let f = &mut flash;
                parse_items(&mut |off, buf| v.read(f, off, buf), len)
            }
        };
        let items = parsed.unwrap_or_else(|| {
            vault.current = None;
            vault.health = Health::Unreadable;
            Vec::new()
        });
        Ok(FlashStore { inner: RefCell::new(Inner { flash, counter, config, vault, items }) })
    }

    /// How the counter, configuration and vault stores looked at open.
    pub fn health(&self) -> [Health; 3] {
        let i = self.inner.borrow();
        [i.counter.health(), i.config.health(), i.vault.health()]
    }

    /// Largest vault image, in bytes.
    pub fn vault_capacity(&self) -> usize {
        self.inner.borrow().vault.capacity()
    }

    /// Bytes the vault image uses now.
    pub fn vault_used(&self) -> usize {
        self.inner.borrow().vault.blob_len().unwrap_or(0) as usize
    }

    /// The configuration blob.
    pub fn config(&self) -> Result<Option<Vec<u8>>, StoreError> {
        let i = &mut *self.inner.borrow_mut();
        Ok(i.config.read_all(&mut i.flash)?)
    }

    /// Replaces the configuration blob. It is not touched by a wipe.
    pub fn set_config(&mut self, data: &[u8]) -> Result<(), StoreError> {
        let i = self.inner.get_mut();
        Ok(i.config.write(&mut i.flash, data)?)
    }

    /// Erases all three stores, the vault first.
    pub fn erase_all(&mut self) -> Result<(), StoreError> {
        let i = self.inner.get_mut();
        i.vault.clear(&mut i.flash)?;
        i.items.clear();
        i.counter.clear(&mut i.flash)?;
        i.config.clear(&mut i.flash)?;
        Ok(())
    }

    /// Gives the flash back.
    pub fn into_flash(self) -> F {
        self.inner.into_inner().flash
    }

    fn load_items(i: &mut Inner<F>) -> Result<Vec<(u8, u32, Vec<u8>)>, StoreError> {
        let mut out = Vec::with_capacity(i.items.len());
        for it in &i.items {
            let mut v = vec![0u8; it.len as usize];
            i.vault.read(&mut i.flash, it.start, &mut v)?;
            out.push((it.tag, it.id, v));
        }
        Ok(out)
    }

    fn save_items(i: &mut Inner<F>, items: &[(u8, u32, Vec<u8>)]) -> Result<(), StoreError> {
        let image = encode_items(items);
        if image.len() > i.vault.capacity() {
            return Err(StoreError);
        }
        // Until the write succeeds the old directory stays valid: a
        // failed write leaves the old copy current.
        i.vault.write(&mut i.flash, &image)?;
        let v = &i.vault;
        let f = &mut i.flash;
        i.items = parse_items(&mut |off, buf| v.read(f, off, buf), image.len() as u32).ok_or(StoreError)?;
        Ok(())
    }
}

impl<F: Flash> Store for FlashStore<F> {
    fn read(&self, slot: Slot) -> Result<Option<Vec<u8>>, StoreError> {
        let i = &mut *self.inner.borrow_mut();
        let Some((tag, id)) = slot_key(slot) else {
            return Ok(i.counter.read_all(&mut i.flash)?);
        };
        let Some(it) = i.items.iter().find(|it| it.tag == tag && it.id == id).copied() else {
            return Ok(None);
        };
        let mut v = vec![0u8; it.len as usize];
        i.vault.read(&mut i.flash, it.start, &mut v)?;
        Ok(Some(v))
    }

    fn write(&mut self, slot: Slot, data: &[u8]) -> Result<(), StoreError> {
        let i = self.inner.get_mut();
        let Some((tag, id)) = slot_key(slot) else {
            return Ok(i.counter.write(&mut i.flash, data)?);
        };
        if data.is_empty() || data.len() > MAX_ITEM_LEN {
            return Err(StoreError);
        }
        let mut items = Self::load_items(i)?;
        match items.binary_search_by_key(&(tag, id), |(t, n, _)| (*t, *n)) {
            Ok(k) => items[k].2 = data.to_vec(),
            Err(k) => items.insert(k, (tag, id, data.to_vec())),
        }
        Self::save_items(i, &items)
    }

    fn remove(&mut self, slot: Slot) -> Result<(), StoreError> {
        let i = self.inner.get_mut();
        let Some((tag, id)) = slot_key(slot) else {
            return Ok(i.counter.clear(&mut i.flash)?);
        };
        if !i.items.iter().any(|it| it.tag == tag && it.id == id) {
            return Ok(());
        }
        let mut items = Self::load_items(i)?;
        items.retain(|(t, n, _)| (*t, *n) != (tag, id));
        Self::save_items(i, &items)
    }

    fn entry_ids(&self) -> Result<Vec<u32>, StoreError> {
        Ok(self.inner.borrow().items.iter().filter(|it| it.tag == TAG_ENTRY).map(|it| it.id).collect())
    }

    fn remove_entries(&mut self) -> Result<(), StoreError> {
        let i = self.inner.get_mut();
        if !i.items.iter().any(|it| it.tag == TAG_ENTRY) {
            return Ok(());
        }
        let mut items = Self::load_items(i)?;
        items.retain(|(t, _, _)| *t != TAG_ENTRY);
        Self::save_items(i, &items)
    }
}

/// Configuration blob of a development build: this magic, then the
/// 32-byte device secret (`docs/otp.md`, `docs/format.md`).
pub const DEV_SECRET_MAGIC: [u8; 8] = *b"QOIMADS1";

/// Why [`development_secret`] gave no secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretError {
    /// The flash could not be read or written.
    Store,
    /// The configuration blob is not a development secret.
    Malformed,
    /// There is a key blob but no secret: the vault cannot be opened.
    Missing,
}

impl From<StoreError> for SecretError {
    fn from(_: StoreError) -> SecretError {
        SecretError::Store
    }
}

/// The device secret of a development build, kept in the configuration
/// blob until OTP provisioning exists. On first use it is drawn from
/// `rng`, written, and read back; the flag says whether it was created
/// now. It protects nothing against someone who reads the flash.
///
/// A power cut while creating it leaves no secret, and the next boot
/// creates another one. That is harmless because nothing is encrypted
/// with it yet; once a key blob exists, a missing secret is an error,
/// never replaced.
pub fn development_secret<F: Flash, R: Rng>(
    store: &mut FlashStore<F>,
    rng: &mut R,
) -> Result<(Zeroizing<[u8; 32]>, bool), SecretError> {
    let parse = |blob: &[u8]| -> Result<Zeroizing<[u8; 32]>, SecretError> {
        match blob.split_at_checked(DEV_SECRET_MAGIC.len()) {
            Some((magic, secret)) if magic == DEV_SECRET_MAGIC && secret.len() == 32 => {
                let mut out = Zeroizing::new([0u8; 32]);
                out.copy_from_slice(secret);
                Ok(out)
            }
            _ => Err(SecretError::Malformed),
        }
    };
    if let Some(blob) = store.config()? {
        let blob = Zeroizing::new(blob);
        return Ok((parse(&blob)?, false));
    }
    if store.read(Slot::Keys)?.is_some() {
        return Err(SecretError::Missing);
    }
    let mut blob = Zeroizing::new([0u8; 40]);
    blob[..8].copy_from_slice(&DEV_SECRET_MAGIC);
    rng.fill(&mut blob[8..]);
    store.set_config(&blob[..])?;
    let back = Zeroizing::new(store.config()?.ok_or(SecretError::Store)?);
    if back[..] != blob[..] {
        return Err(SecretError::Store);
    }
    Ok((parse(&back)?, true))
}

/// When a [`SimFlash`] loses power.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    /// Index of the erase or program operation that is interrupted,
    /// counting from 0.
    pub at: u64,
    /// What that operation leaves behind.
    pub tear: Tear,
}

/// What an interrupted operation leaves behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tear {
    /// Nothing: power failed just before it started.
    Before,
    /// All of it: power failed just after it finished.
    After,
    /// Part of it, chosen by the seed: a prefix done with one byte half
    /// done, or a scatter of done bytes, or bits half erased.
    Partial(u64),
}

/// Flash in memory with power cuts, for tests and fuzzing.
///
/// Every erase or program counts as one step. At the step given by
/// [`SimFlash::cut`] the operation is torn as asked and the power goes off:
/// that call and every later one fail until [`SimFlash::power_on`].
#[derive(Clone, Debug)]
pub struct SimFlash {
    mem: Vec<u8>,
    steps: u64,
    cut: Option<Cut>,
    off: bool,
}

/// xorshift64*, enough to pick torn bytes.
fn next(state: &mut u64) -> u64 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    state.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

impl SimFlash {
    /// `size` bytes, erased.
    pub fn new(size: u32) -> SimFlash {
        SimFlash { mem: vec![0xff; size as usize], steps: 0, cut: None, off: false }
    }

    /// Flash holding `bytes` (padded with `0xff` to whole sectors).
    pub fn from_bytes(bytes: &[u8]) -> SimFlash {
        let mut mem = bytes.to_vec();
        mem.resize(bytes.len().div_ceil(SECTOR_SIZE as usize).max(1) * SECTOR_SIZE as usize, 0xff);
        SimFlash { mem, steps: 0, cut: None, off: false }
    }

    /// Arms a power cut.
    pub fn cut(&mut self, cut: Cut) {
        self.cut = Some(cut);
    }

    /// Turns the power back on: clears the cut and the step count.
    pub fn power_on(&mut self) {
        self.off = false;
        self.cut = None;
        self.steps = 0;
    }

    /// Erase and program operations so far.
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// True after the cut.
    pub fn is_off(&self) -> bool {
        self.off
    }

    /// The contents.
    pub fn bytes(&self) -> &[u8] {
        &self.mem
    }

    /// Mutable contents, for tests that damage the flash on purpose.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.mem
    }

    /// Counts a step; returns the tear when this step is the cut.
    fn step(&mut self) -> Result<Option<Tear>, FlashError> {
        if self.off {
            return Err(FlashError);
        }
        let i = self.steps;
        self.steps += 1;
        match self.cut {
            Some(c) if c.at == i => {
                self.off = true;
                Ok(Some(c.tear))
            }
            _ => Ok(None),
        }
    }

    fn range(&self, offset: u32, len: usize) -> Result<core::ops::Range<usize>, FlashError> {
        let start = offset as usize;
        let end = start.checked_add(len).ok_or(FlashError)?;
        if end > self.mem.len() { Err(FlashError) } else { Ok(start..end) }
    }
}

/// Applies `want` to `cells` partly: what a torn operation leaves.
fn tear(cells: &mut [u8], want: &[u8], erase: bool, seed: u64) {
    let mut s = seed | 1;
    let n = cells.len();
    let half = |old: u8, new: u8, r: u8| -> u8 {
        if erase {
            // Some bits that were 0 have come back to 1.
            old | (r & !old)
        } else {
            // Some bits that should be 0 are cleared.
            old & !(r & !new)
        }
    };
    match next(&mut s) % 3 {
        0 => {
            let at = (next(&mut s) % n as u64) as usize;
            cells[..at].copy_from_slice(&want[..at]);
            cells[at] = half(cells[at], want[at], next(&mut s) as u8);
        }
        1 => {
            for k in 0..n {
                if next(&mut s) & 1 == 1 {
                    cells[k] = want[k];
                }
            }
        }
        _ => {
            for k in 0..n {
                cells[k] = half(cells[k], want[k], next(&mut s) as u8);
            }
        }
    }
}

impl Flash for SimFlash {
    fn size(&self) -> u32 {
        self.mem.len() as u32
    }

    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), FlashError> {
        if self.off {
            return Err(FlashError);
        }
        let r = self.range(offset, buf.len())?;
        buf.copy_from_slice(&self.mem[r]);
        Ok(())
    }

    fn erase_sector(&mut self, offset: u32) -> Result<(), FlashError> {
        if !offset.is_multiple_of(SECTOR_SIZE) {
            return Err(FlashError);
        }
        let r = self.range(offset, SECTOR_SIZE as usize)?;
        let want = [0xffu8; SECTOR_SIZE as usize];
        match self.step()? {
            None => {
                self.mem[r].fill(0xff);
                Ok(())
            }
            Some(Tear::Before) => Err(FlashError),
            Some(Tear::After) => {
                self.mem[r].fill(0xff);
                Err(FlashError)
            }
            Some(Tear::Partial(seed)) => {
                tear(&mut self.mem[r], &want, true, seed);
                Err(FlashError)
            }
        }
    }

    fn program_page(&mut self, offset: u32, data: &[u8; PAGE_SIZE]) -> Result<(), FlashError> {
        if !(offset as usize).is_multiple_of(PAGE_SIZE) {
            return Err(FlashError);
        }
        let r = self.range(offset, PAGE_SIZE)?;
        let mut want = [0u8; PAGE_SIZE];
        for (w, (o, d)) in want.iter_mut().zip(self.mem[r.clone()].iter().zip(data)) {
            *w = o & d;
        }
        match self.step()? {
            None => {
                self.mem[r].copy_from_slice(&want);
                Ok(())
            }
            Some(Tear::Before) => Err(FlashError),
            Some(Tear::After) => {
                self.mem[r].copy_from_slice(&want);
                Err(FlashError)
            }
            Some(Tear::Partial(seed)) => {
                tear(&mut self.mem[r], &want, false, seed);
                Err(FlashError)
            }
        }
    }
}
