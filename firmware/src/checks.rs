//! Boot self-tests. Each returns `Err` with a short name for the screen.

use qoima_core::Network;
use qoima_core::account::Account;
use qoima_core::bip39::Mnemonic;
use qoima_crypto::drbg::HmacDrbg;
use qoima_storage::device::{Device, Error, MemStore, Settings};
use qoima_storage::entry::{Entry, SeedNetwork};
use qoima_storage::format::KdfParams;
use qoima_transport::qr::{Options, QrCode};
use qoima_transport::registry;
use qoima_transport::ur;

use crate::budget;

/// Runs every check, in order; the first failure ends the run.
pub fn run() -> Result<(), &'static str> {
    qoima_core::selftest::run().map_err(|_| "known-answer tests")?;
    argon2_area_fits().map_err(|_| "Argon2id work area")?;
    round_trip().map_err(|_| "storage and transport round trip")?;
    if budget::stack_high_water() + 4096 > budget::STACK_SIZE {
        return Err("stack reserve");
    }
    Ok(())
}

/// Storage and transport round trip with a fixed, non-random seed. The
/// device uses the TRNG; this only checks the code paths.
fn round_trip() -> Result<(), ()> {
    let mut rng = HmacDrbg::new(&[0x5a; 32], b"qoima-firmware", b"self-test").map_err(|_| ())?;
    let mut dev = Device::new(MemStore::new());
    let secret = [0x11u8; 32];
    let settings = Settings { kdf: KdfParams { m_cost: 64, t_cost: 1, lanes: 1 }, max_failures: 3 };
    let entry = Entry::seed(SeedNetwork::Regtest, 0, &[0x42; 16], "").map_err(|_| ())?;
    dev.initialize(b"2468", &secret, &settings, &mut rng)
        .map_err(|_| ())?
        .set_seed(&entry, &mut rng)
        .map_err(|_| ())?;
    if !matches!(dev.unlock(b"1357", &secret), Err(Error::WrongPin { remaining: 2 })) {
        return Err(());
    }
    let stored = dev.unlock(b"2468", &secret).map_err(|_| ())?.seed().map_err(|_| ())?.ok_or(())?;
    let entropy = stored.entropy().ok_or(())?;
    let seed = Mnemonic::from_entropy(entropy).map_err(|_| ())?.to_seed("").map_err(|_| ())?;
    let acct = Account::from_seed(&seed.0, Network::Regtest, 0).map_err(|_| ())?;

    let cbor = registry::Account::for_account(acct.watch_only()).to_cbor();
    let text = ur::encode(registry::CRYPTO_ACCOUNT, &cbor);
    let (t, back) = ur::decode(&text).map_err(|_| ())?;
    let parsed = registry::Account::from_cbor(&back).map_err(|_| ())?;
    if t != registry::CRYPTO_ACCOUNT || parsed.outputs[0].key.to_xpub().map_err(|_| ())? != *acct.watch_only().xpub() {
        return Err(());
    }
    QrCode::encode_text(&text.to_ascii_uppercase(), Options::default()).map_err(|_| ())?;
    Ok(())
}

/// The Argon2id work area of `Settings::DEVICE` can be allocated next to
/// the display band.
fn argon2_area_fits() -> Result<(), ()> {
    let mut v: alloc::vec::Vec<qoima_crypto::argon2::Block> = alloc::vec::Vec::new();
    v.try_reserve_exact(budget::ARGON2_BYTES / 1024).map_err(|_| ())
}
