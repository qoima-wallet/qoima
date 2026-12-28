//! The Argon2id settings the RP2350 uses: the key-encryption key matches
//! RustCrypto's argon2 and hmac with exactly these parameters, a vault
//! made with them opens, a vault made with the 0.1.0 device settings
//! still opens, and the work area matches the firmware's memory budget.

use hmac::Mac;
use qoima_crypto::argon2::Params;
use qoima_crypto::drbg::HmacDrbg;
use qoima_storage::device::{Device, Error, MemStore, Settings, Slot, Store, derive_kek};
use qoima_storage::entry::{Entry, SeedNetwork};
use qoima_storage::format::{KdfParams, KeyBlob};

const DS: [u8; 32] = [0x3c; 32];

fn rng(tag: u8) -> HmacDrbg {
    HmacDrbg::new(&[tag; 32], b"device kdf tests", b"").unwrap()
}

fn rustcrypto_kek(pin: &[u8], ds: &[u8; 32], kdf: &KdfParams, salt: &[u8]) -> [u8; 32] {
    let mut b = argon2::ParamsBuilder::new();
    b.m_cost(kdf.m_cost).t_cost(kdf.t_cost).p_cost(kdf.lanes).output_len(32);
    let a2 = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, b.build().unwrap());
    let mut stretched = [0u8; 32];
    a2.hash_password_into(pin, salt, &mut stretched).unwrap();
    let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::KeyInit>::new_from_slice(ds).unwrap();
    mac.update(b"qoima/kek/v1");
    mac.update(&stretched);
    mac.finalize().into_bytes().into()
}

#[test]
fn device_parameters_are_the_documented_ones() {
    // docs/threat-model.md, "Argon2id on the device"; firmware/src/budget.rs.
    let k = Settings::DEVICE.kdf;
    assert_eq!((k.m_cost, k.t_cost, k.lanes), (256, 24, 1));
    let p = Params { m_cost: k.m_cost, t_cost: k.t_cost, lanes: k.lanes };
    assert_eq!(p.blocks() * 1024, 256 * 1024, "work area in bytes");
    // The firmware heap is 416 KiB; keep at least 128 KiB of it free
    // while Argon2id runs.
    assert!(p.blocks() * 1024 + 128 * 1024 <= 416 * 1024);
}

#[test]
fn device_kek_matches_rustcrypto() {
    let kdf = Settings::DEVICE.kdf;
    let mut n = 0;
    for (i, pin) in [&b"0000"[..], b"482916", b"correct horse battery staple"].iter().enumerate() {
        let salt = [i as u8 ^ 0xa5; 16];
        let ours = derive_kek(pin, &DS, &kdf, &salt).unwrap();
        assert_eq!(*ours, rustcrypto_kek(pin, &DS, &kdf, &salt), "pin {i}");
        n += 1;
    }
    eprintln!("QOIMA-TALLY|Device KDF|Argon2id m=256 t=24 p=1 and HMAC, against RustCrypto|{n}");
}

fn seed() -> Entry {
    Entry::seed(SeedNetwork::Regtest, 0, &[0x42; 16], "").unwrap()
}

#[test]
fn vault_with_device_settings_round_trips() {
    let mut d = Device::new(MemStore::new());
    d.initialize(b"482916", &DS, &Settings::DEVICE, &mut rng(1)).unwrap().set_seed(&seed(), &mut rng(2)).unwrap();
    let blob = KeyBlob::parse(&d.store().read(Slot::Keys).unwrap().unwrap()).unwrap();
    assert_eq!(blob.kdf, Settings::DEVICE.kdf, "the key blob records the parameters");
    assert_eq!(d.unlock(b"123456", &DS).err(), Some(Error::WrongPin { remaining: 9 }));
    assert_eq!(d.unlock(b"482916", &DS).unwrap().seed().unwrap(), Some(seed()));
}

#[test]
fn vault_made_with_earlier_device_settings_still_opens() {
    // qoima 0.1.0 set up devices with 256 KiB and 16 passes.
    let old = Settings { kdf: KdfParams { m_cost: 256, t_cost: 16, lanes: 1 }, max_failures: 10 };
    let mut d = Device::new(MemStore::new());
    d.initialize(b"2468", &DS, &old, &mut rng(3)).unwrap().set_seed(&seed(), &mut rng(4)).unwrap();
    let mut d = Device::new(d.into_store());
    assert_eq!(d.unlock(b"2468", &DS).unwrap().seed().unwrap(), Some(seed()));
    let blob = KeyBlob::parse(&d.store().read(Slot::Keys).unwrap().unwrap()).unwrap();
    assert_eq!(blob.kdf, old.kdf, "opening does not rewrite the parameters");
}
