//! `qoima-sim device`: the device screens from qoima-ui, scripted, on a
//! wallet set up by `init`, with a directory as the card.

use qoima_core::Network;
use qoima_core::account::{Account, Chain};
use qoima_core::bip39::Mnemonic;
use qoima_core::psbt::{Input, Output, Psbt};
use qoima_core::review;
use qoima_core::script;
use qoima_core::tx::{OutPoint, Transaction, TxIn, TxOut, Txid};
use qoima_sim::{Io, SimError, run};
use std::path::{Path, PathBuf};

const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const PIN: &str = "482916";

fn dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("qoima-sim-device-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn sim(d: &Path, args: &[&str], input: &str) -> (Result<(), SimError>, String) {
    let mut full = vec!["--dir".to_string(), d.display().to_string(), "--no-qr".to_string()];
    full.extend(args.iter().map(|s| s.to_string()));
    let mut inp = input.as_bytes();
    let mut out = Vec::new();
    let r = run(&full, &mut Io::new(&mut inp, &mut out, false));
    (r, String::from_utf8(out).unwrap())
}

fn account() -> Account {
    let seed = Mnemonic::parse(WORDS).unwrap().to_seed("").unwrap();
    Account::from_seed(&seed.0, Network::Regtest, 0).unwrap()
}

/// One coin of ours at receive index 0, paid on to someone else.
fn psbt() -> Psbt {
    let w = account();
    let w = w.watch_only();
    let prev = Transaction {
        version: 2,
        inputs: vec![TxIn {
            previous_output: OutPoint { txid: Txid([3; 32]), vout: 0 },
            script_sig: vec![],
            sequence: 0xffff_fffd,
            witness: vec![],
        }],
        outputs: vec![TxOut { value: 80_000, script_pubkey: w.script_pubkey(Chain::Receive, 0).unwrap() }],
        lock_time: 0,
    };
    let unsigned_tx = Transaction {
        version: 2,
        inputs: vec![TxIn {
            previous_output: OutPoint { txid: prev.txid(), vout: 0 },
            script_sig: vec![],
            sequence: 0xffff_fffd,
            witness: vec![],
        }],
        outputs: vec![TxOut { value: 79_000, script_pubkey: script::p2wpkh(&[0x55; 20]) }],
        lock_time: 0,
    };
    let origin =
        (w.public_key(Chain::Receive, 0).unwrap().serialize().to_vec(), w.key_source(Chain::Receive, 0).unwrap());
    Psbt {
        unsigned_tx,
        xpubs: vec![],
        unknown: vec![],
        inputs: vec![Input {
            witness_utxo: Some(prev.outputs[0].clone()),
            non_witness_utxo: Some(prev),
            bip32_derivation: vec![origin],
            ..Default::default()
        }],
        outputs: vec![Output::default()],
    }
}

#[test]
fn device_screens_sign_from_the_card_directory() {
    let d = dir("sign");
    let (r, _) = sim(&d, &["init", "--restore", "--kdf", "test"], &format!("{WORDS}\n{PIN}\n{PIN}\n"));
    r.unwrap();
    let card = d.join("card");
    std::fs::create_dir_all(&card).unwrap();
    let p = psbt();
    std::fs::write(card.join("PAY.PSB"), p.serialize()).unwrap();
    let shots = d.join("shots");

    let script = format!(
        "# unlock, open the file, page through, hold to sign, save\n\
         pin {PIN}\nwait 50\nclick y\nwait 50\nclick y\nwait 50\nshot review\n\
         click y\nclick y\nclick y\nhold y 2200\nwait 50\nshot signed\nclick y\nwait 50\n"
    );
    let (r, out) = sim(&d, &["device", "--shots", shots.to_str().unwrap()], &script);
    r.unwrap();
    assert!(out.contains("== Enter PIN =="), "{out}");
    assert!(out.contains("== Sign transaction? (1/"), "{out}");
    assert!(out.contains("== Saved =="), "{out}");

    let a = account();
    let expected = review::review(p, a.watch_only()).unwrap().approve().sign(&a).unwrap().serialize();
    assert_eq!(std::fs::read(card.join("PAY-S.PSB")).unwrap(), expected);

    for name in ["review", "signed"] {
        let data = std::fs::read(shots.join(format!("{name}.png"))).unwrap();
        let mut r = png::Decoder::new(std::io::Cursor::new(data)).read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (320, 240));
    }
}

#[test]
fn device_command_errors() {
    let d = dir("errors");
    let (r, _) = sim(&d, &["device", "--kdf", "test"], "click q\n");
    assert!(r.unwrap_err().0.contains("no button q"));
    let (r, _) = sim(&d, &["device", "--kdf", "test"], "shot x\n");
    assert!(r.unwrap_err().0.contains("--shots"));
    let (r, out) = sim(&d, &["device", "--help"], "");
    r.unwrap();
    assert!(out.contains("click KEY"));
}
