//! The flash store treats flash contents as untrusted: whatever the
//! regions hold, opening and reading never panic, and a write afterwards
//! reads back. Mode 1 wraps the input in a copy header with a correct
//! hash, so the vault image parser behind the hash gets the input too.

#![no_main]

use libfuzzer_sys::fuzz_target;
use qoima_crypto::hash::HashFunction;
use qoima_crypto::sha256::Sha256;
use qoima_storage::device::{Slot, Store};
use qoima_storage::flash::{
    COPY_HEADER_LEN, COPY_MAGIC, COPY_VERSION, FlashStore, Layout, Region, SECTOR_SIZE, SimFlash,
};

const fn r(sector: u32, sectors: u32) -> Region {
    Region { offset: sector * SECTOR_SIZE, sectors }
}

/// A smaller layout than the device's, so inputs stay short.
const LAYOUT: Layout = Layout { counter: [r(0, 1), r(1, 1)], config: [r(2, 1), r(3, 1)], vault: [r(4, 2), r(6, 2)] };
const SIZE: u32 = 8 * SECTOR_SIZE;

/// A copy of `payload` with a valid header, as the store writes it.
fn copy(kind: u8, seq: u64, payload: &[u8]) -> Vec<u8> {
    let mut h = [0u8; 24];
    h[..4].copy_from_slice(&COPY_MAGIC);
    h[4] = COPY_VERSION;
    h[5] = kind;
    h[8..16].copy_from_slice(&seq.to_le_bytes());
    h[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    let mut s = Sha256::new();
    s.update(&h);
    s.update(payload);
    let mut v = h.to_vec();
    v.extend_from_slice(&s.finalize());
    v.extend_from_slice(payload);
    assert_eq!(v.len(), COPY_HEADER_LEN + payload.len());
    v
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else { return };
    let mut flash = SimFlash::new(SIZE);
    let put = |f: &mut SimFlash, region: Region, bytes: &[u8]| {
        let start = region.offset as usize;
        let n = bytes.len().min(region.sectors as usize * SECTOR_SIZE as usize);
        f.bytes_mut()[start..start + n].copy_from_slice(&bytes[..n]);
    };
    match mode % 4 {
        0 => put(&mut flash, LAYOUT.vault[0], rest),
        1 => put(&mut flash, LAYOUT.vault[(mode >> 2) as usize & 1], &copy(3, 1 + (mode >> 3) as u64, rest)),
        2 => put(&mut flash, LAYOUT.counter[0], &copy(1, 1, rest)),
        _ => {
            // Two valid vault copies with different contents.
            let half = rest.len() / 2;
            put(&mut flash, LAYOUT.vault[0], &copy(3, 2, &rest[..half]));
            put(&mut flash, LAYOUT.vault[1], &copy(3, 1 + (mode >> 2) as u64, &rest[half..]));
        }
    }
    let Ok(mut store) = FlashStore::open(flash, &LAYOUT) else { return };
    let _ = store.health();
    let _ = store.read(Slot::Counter);
    let _ = store.read(Slot::Keys);
    let _ = store.config();
    if let Ok(ids) = store.entry_ids() {
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
        for id in ids {
            assert!(store.read(Slot::Entry(id)).unwrap().is_some());
        }
    }
    let item = b"fuzz record";
    if store.write(Slot::Entry(7), item).is_ok() {
        let store = FlashStore::open(store.into_flash(), &LAYOUT).unwrap();
        assert_eq!(store.read(Slot::Entry(7)).unwrap().as_deref(), Some(&item[..]));
    }
});
