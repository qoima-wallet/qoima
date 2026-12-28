//! Shared by the UI tests: a device with a test wallet, PSBTs for it, and
//! the driver.

#![allow(dead_code)]

use qoima_core::account::{Account, Chain, WatchOnly};
use qoima_core::bip32::KeySource;
use qoima_core::bip39::Mnemonic;
use qoima_core::network::Network;
use qoima_core::psbt::{Input, Output, Psbt};
use qoima_core::script;
use qoima_core::tx::{OutPoint, Transaction, TxIn, TxOut, Txid};
use qoima_crypto::zeroize::Zeroizing;
use qoima_storage::device::{Device, MemStore, Rng, Settings};
use qoima_storage::entry::{Entry, SeedNetwork};
use qoima_storage::format::KdfParams;
use qoima_ui::card::{Card, MemCard};
use qoima_ui::drive::Driver;
use qoima_ui::input::Key;
use qoima_ui::{App, Config};

/// The PIN the tests set.
pub const PIN: &str = "135790";
/// The device secret of the test device.
pub const SECRET: [u8; 32] = [7; 32];

/// A generator that gives zeros: the new wallet's 24 words are then the
/// BIP-39 test vector "abandon ... art", which no one should mistake for
/// a real wallet. Never used outside tests.
pub struct Zeros;

impl Rng for Zeros {
    fn fill(&mut self, out: &mut [u8]) {
        out.fill(0);
    }
}

pub type D = Driver<MemStore, MemCard, Zeros>;

/// Fast Argon2id; the device parameters are tested in qoima-storage.
pub fn settings() -> Settings {
    Settings { kdf: KdfParams { m_cost: 64, t_cost: 1, lanes: 1 }, max_failures: 10 }
}

pub fn config() -> Config {
    Config { settings: settings(), ..Config::device() }
}

/// The account the test wallet has after setup.
pub fn account() -> Account {
    let seed = Mnemonic::from_entropy(&[0; 32]).unwrap().to_seed("").unwrap();
    Account::from_seed(&seed.0, Network::Testnet, 0).unwrap()
}

/// A device that is not set up.
pub fn fresh(card: MemCard) -> D {
    let app = App::new(Device::new(MemStore::new()), card, Zeros, Zeroizing::new(SECRET), config(), 1000);
    Driver::new(app, 1000)
}

/// A device set up with the test wallet and PIN, plus `entries` in the
/// vault, locked.
pub fn prepared(card: MemCard, entries: &[Entry]) -> D {
    prepared_with(card, entries)
}

/// [`prepared`] with any card.
pub fn prepared_with<C: Card>(card: C, entries: &[Entry]) -> Driver<MemStore, C, Zeros> {
    let mut dev = Device::new(MemStore::new());
    let mut u = dev.initialize(PIN.as_bytes(), &SECRET, &settings(), &mut Zeros).unwrap();
    let seed = Entry::seed(SeedNetwork::Testnet, 0, &[0; 32], "").unwrap();
    u.set_seed(&seed, &mut Zeros).unwrap();
    for e in entries {
        u.add(e, &mut Zeros).unwrap();
    }
    drop(u);
    let app = App::new(Device::new(dev.into_store()), card, Zeros, Zeroizing::new(SECRET), config(), 1000);
    Driver::new(app, 1000)
}

/// Goes through setup on a fresh device: welcome, testnet, both word
/// pages, the backup hold, the PIN twice.
pub fn set_up(d: &mut D) {
    assert_eq!(d.title(), "qoima");
    d.click(Key::Y);
    assert_eq!(d.title(), "Network");
    d.click(Key::Y);
    assert_eq!(d.title(), "Words 1-12");
    d.click(Key::Y);
    assert_eq!(d.title(), "Words 13-24");
    d.click(Key::Y);
    assert_eq!(d.title(), "Backup written?");
    d.press(Key::Y, 1600);
    assert_eq!(d.title(), "New PIN");
    d.enter_pin(PIN).unwrap();
    assert_eq!(d.title(), "Repeat PIN");
    d.enter_pin(PIN).unwrap();
    d.wait(20);
    assert!(d.app.is_unlocked(), "{}", d.text());
}

/// Unlocks a locked device with the test PIN.
pub fn unlock<C: Card>(d: &mut Driver<MemStore, C, Zeros>) {
    assert_eq!(d.title(), "Enter PIN", "{}", d.text());
    d.enter_pin(PIN).unwrap();
    d.wait(20);
    assert!(d.app.is_unlocked(), "{}", d.text());
}

/// From the home menu, opens item `n`.
pub fn home_open<C: Card>(d: &mut Driver<MemStore, C, Zeros>, n: usize) {
    assert!(d.text().contains("> Sign PSBT from card") || d.text().contains("Show account"), "{}", d.text());
    for _ in 0..4 {
        d.click(Key::A);
    }
    for _ in 0..n {
        d.click(Key::X);
    }
    d.click(Key::Y);
    d.wait(20);
}

fn origin(w: &WatchOnly, chain: Chain, index: u32) -> (Vec<u8>, KeySource) {
    (w.public_key(chain, index).unwrap().serialize().to_vec(), w.key_source(chain, index).unwrap())
}

/// A PSBT spending one coin per `(amount, chain, index)` of `w` to
/// `outputs`; each coin comes with its funding transaction and our key
/// origin.
pub fn build(w: &WatchOnly, coins: &[(u64, Chain, u32)], outputs: &[(u64, Vec<u8>)]) -> Psbt {
    let mut inputs = Vec::new();
    let mut txins = Vec::new();
    for (k, &(amount, chain, index)) in coins.iter().enumerate() {
        let prev = Transaction {
            version: 2,
            inputs: vec![TxIn {
                previous_output: OutPoint { txid: Txid([k as u8 + 1; 32]), vout: 0 },
                script_sig: vec![],
                sequence: 0xffff_fffd,
                witness: vec![],
            }],
            outputs: vec![
                TxOut { value: 5_000, script_pubkey: script::p2wpkh(&[0xee; 20]) },
                TxOut { value: amount, script_pubkey: w.script_pubkey(chain, index).unwrap() },
            ],
            lock_time: 0,
        };
        txins.push(TxIn {
            previous_output: OutPoint { txid: prev.txid(), vout: 1 },
            script_sig: vec![],
            sequence: 0xffff_fffd,
            witness: vec![],
        });
        inputs.push(Input {
            witness_utxo: Some(prev.outputs[1].clone()),
            non_witness_utxo: Some(prev),
            bip32_derivation: vec![origin(w, chain, index)],
            ..Default::default()
        });
    }
    let unsigned_tx = Transaction {
        version: 2,
        inputs: txins,
        outputs: outputs.iter().map(|(v, s)| TxOut { value: *v, script_pubkey: s.clone() }).collect(),
        lock_time: 0,
    };
    Psbt { unsigned_tx, xpubs: vec![], unknown: vec![], inputs, outputs: vec![Output::default(); outputs.len()] }
}

/// Someone else's P2WPKH script.
pub fn external(tag: u8) -> Vec<u8> {
    script::p2wpkh(&[tag; 20])
}

/// Two coins, one payment, change with our origin.
pub fn payment(w: &WatchOnly) -> Psbt {
    let mut p = build(
        w,
        &[(100_000, Chain::Receive, 0), (50_000, Chain::Receive, 3)],
        &[(120_000, external(0x11)), (29_000, w.script_pubkey(Chain::Change, 2).unwrap())],
    );
    p.outputs[1].bip32_derivation.push(origin(w, Chain::Change, 2));
    p
}

/// A payment to two others, with change.
pub fn busy_payment(w: &WatchOnly) -> Psbt {
    let mut p = build(
        w,
        &[(400_000, Chain::Receive, 1)],
        &[
            (150_000, external(0x22)),
            (20_000, script::p2wpkh(&[0x33; 20])),
            (228_590, w.script_pubkey(Chain::Change, 0).unwrap()),
        ],
    );
    p.outputs[2].bip32_derivation.push(origin(w, Chain::Change, 0));
    p
}

/// A payment whose fee is 13% of the inputs: the review warns.
pub fn high_fee_payment(w: &WatchOnly) -> Psbt {
    let mut p = build(
        w,
        &[(150_000, Chain::Receive, 5)],
        &[(120_000, external(0x44)), (10_000, w.script_pubkey(Chain::Change, 1).unwrap())],
    );
    p.outputs[1].bip32_derivation.push(origin(w, Chain::Change, 1));
    p
}
