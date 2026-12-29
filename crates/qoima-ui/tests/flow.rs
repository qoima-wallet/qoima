//! The device flow driven through its buttons: setup, unlock, review and
//! sign from the card, refusals, card faults, PIN failures, the vault and
//! wiping.

mod common;
use common::*;

use qoima_core::review;
use qoima_storage::device::{Slot, Store};
use qoima_storage::entry::Entry;
use qoima_transport::{registry, ur};
use qoima_ui::card::{MAX_PSBT_FILE, MemCard};
use qoima_ui::input::Key;
use qoima_ui::view::Body;

const HOLD: u32 = qoima_ui::app::HOLD_SIGN_MS;

/// The PSBT signed the way the review in core does it, without the UI.
fn direct_sign(p: &qoima_core::psbt::Psbt) -> Vec<u8> {
    let a = account();
    let r = review::review(p.clone(), a.watch_only()).unwrap();
    r.approve().sign(&a).unwrap().serialize()
}

/// Opens "Sign PSBT from card" and the first file.
fn open_first_file(d: &mut D) {
    home_open(d, 0);
    assert_eq!(d.title(), "PSBT files", "{}", d.text());
    d.click(Key::Y);
    d.wait(20);
}

/// From the first review page, pages forward with Y up to the confirm
/// screen; returns the number of pages seen.
fn page_to_confirm(d: &mut D) -> usize {
    let mut pages = 0;
    while d.title() == "Sign transaction?" {
        pages += 1;
        d.click(Key::Y);
        assert!(pages < 20);
    }
    assert_eq!(d.title(), "Sign?", "{}", d.text());
    pages
}

#[test]
fn setup_sign_and_save() {
    let p = payment(account().watch_only());
    let card = MemCard::new().with("PAYMENT.PSB", &p.serialize());
    let mut d = fresh(card);
    set_up(&mut d);
    assert_eq!(d.title(), format!("{} testnet", account().watch_only().master_fingerprint()));

    open_first_file(&mut d);
    let text = d.text();
    assert!(text.contains("PAYMENT.PSB"), "{text}");
    let pages = page_to_confirm(&mut d);
    assert!(pages >= 2);

    d.press(Key::Y, HOLD + 100);
    d.wait(20);
    assert_eq!(d.title(), "Signed", "{}", d.text());
    assert_eq!(d.app.signed_psbt(), Some(direct_sign(&p).as_slice()));
    assert_eq!(d.app.signed_count(), 1);

    d.click(Key::Y);
    d.wait(20);
    assert_eq!(d.title(), "Saved", "{}", d.text());
    assert_eq!(d.app.card().files.get("PAYMEN-S.PSB").map(Vec::as_slice), Some(direct_sign(&p).as_slice()));
    d.click(Key::Y);
    assert_eq!(d.title(), "Signed");
    d.click(Key::B);
    assert!(d.text().contains("> Sign PSBT from card"));
}

#[test]
fn base64_files_are_read_too() {
    let p = payment(account().watch_only());
    let card = MemCard::new().with("B64.PSB", format!("{}\n", p.to_base64()).as_bytes());
    let mut d = prepared(card, &[]);
    unlock(&mut d);
    open_first_file(&mut d);
    page_to_confirm(&mut d);
    d.press(Key::Y, HOLD + 100);
    d.wait(20);
    assert_eq!(d.app.signed_psbt(), Some(direct_sign(&p).as_slice()));
}

#[test]
fn nothing_is_signed_before_the_last_page_and_a_full_hold() {
    let p = busy_payment(account().watch_only());
    let mut d = prepared(MemCard::new().with("TX.PSB", &p.serialize()), &[]);
    unlock(&mut d);
    open_first_file(&mut d);
    assert_eq!(d.title(), "Sign transaction?");
    let n = d.view().page.unwrap().1;
    assert!(n >= 3, "{n} pages");

    // Long presses and holds of Y on a review page do nothing.
    d.long(Key::Y);
    d.press(Key::Y, 3000);
    assert_eq!(d.view().page, Some((0, n)));
    // X and A move between pages; Y moves on one page at a time.
    d.click(Key::X);
    d.click(Key::X);
    d.click(Key::A);
    assert_eq!(d.view().page, Some((1, n)));
    for _ in 1..n - 1 {
        d.click(Key::Y);
        assert_eq!(d.title(), "Sign transaction?");
    }
    assert_eq!(d.view().page, Some((n - 1, n)));
    d.click(Key::Y);
    assert_eq!(d.title(), "Sign?");

    // Letting go early does not sign, and the bar starts over.
    d.press(Key::Y, HOLD - 300);
    assert_eq!(d.title(), "Sign?");
    match d.view().body {
        Body::Hold { progress, .. } => assert_eq!(progress, 0),
        _ => panic!("not a hold screen"),
    }
    // B goes back to the last review page, B again rejects.
    d.click(Key::B);
    assert_eq!(d.view().page, Some((n - 1, n)));
    d.click(Key::B);
    assert_eq!(d.title(), "Not signed");
    assert_eq!(d.app.signed_count(), 0);
    assert!(d.app.card().files.keys().all(|k| k == "TX.PSB"));
}

#[test]
fn every_output_shows_amount_owner_and_full_address() {
    let a = account();
    let p = busy_payment(a.watch_only());
    let r = review::review(p.clone(), a.watch_only()).unwrap();
    let mut d = prepared(MemCard::new().with("TX.PSB", &p.serialize()), &[]);
    unlock(&mut d);
    open_first_file(&mut d);
    let mut all = String::new();
    while d.title() == "Sign transaction?" {
        all.push_str(&d.text());
        d.click(Key::Y);
    }
    let flat: String = all.split_whitespace().filter(|w| *w != "+").collect();
    for o in &r.outputs {
        let qoima_core::review::Destination::Address(addr) = &o.destination else { panic!("not an address") };
        assert!(flat.contains(addr.as_str()), "address {addr} not shown in {all}");
        assert!(all.contains(&qoima_core::amount::format_btc(o.amount)));
    }
    assert!(all.contains("Output 2: change"), "{all}");
    assert!(all.contains("Verified change, index 0"));
    assert!(all.contains(&qoima_core::amount::format_btc(r.fee)));
    assert!(!all.contains("high fee"));
}

#[test]
fn warnings_are_on_the_review_and_the_confirm_screen() {
    let p = high_fee_payment(account().watch_only());
    let mut d = prepared(MemCard::new().with("TX.PSB", &p.serialize()), &[]);
    unlock(&mut d);
    open_first_file(&mut d);
    let mut all = String::new();
    while d.title() == "Sign transaction?" {
        all.push_str(&d.text());
        d.click(Key::Y);
    }
    assert!(all.contains("! high fee"), "{all}");
    assert!(d.text().contains("! 1 warning in the review"), "{}", d.text());
}

#[test]
fn refused_and_unreadable_files_sign_nothing() {
    let w = account();
    let stranger = {
        let seed = qoima_core::bip39::Mnemonic::from_entropy(&[9; 16]).unwrap().to_seed("").unwrap();
        qoima_core::account::Account::from_seed(&seed.0, qoima_core::network::Network::Testnet, 0).unwrap()
    };
    let cases: [(&str, Vec<u8>, &str); 4] = [
        ("OTHER.PSB", payment(stranger.watch_only()).serialize(), "Refused"),
        ("JUNK.PSB", b"hello, card".to_vec(), "Not a PSBT"),
        ("CUT.PSB", payment(w.watch_only()).serialize()[..200].to_vec(), "Not a PSBT"),
        ("HUGE.PSB", vec![0x70; MAX_PSBT_FILE as usize + 1], "File too large"),
    ];
    for (name, data, title) in cases {
        let mut d = prepared(MemCard::new().with(name, &data), &[]);
        unlock(&mut d);
        open_first_file(&mut d);
        assert_eq!(d.title(), title, "{name}: {}", d.text());
        assert!(d.text().contains("Nothing was signed"), "{}", d.text());
        d.click(Key::Y);
        assert!(d.text().contains("> Sign PSBT from card"));
        assert_eq!(d.app.signed_count(), 0);
    }
}

#[test]
fn card_faults_fail_safely() {
    let p = payment(account().watch_only());
    let signed = direct_sign(&p);

    // No card.
    let mut card = MemCard::new();
    card.present = false;
    let mut d = prepared(card, &[]);
    unlock(&mut d);
    home_open(&mut d, 0);
    assert_eq!(d.title(), "No card");

    // A damaged file system.
    let mut card = MemCard::new().with("TX.PSB", &p.serialize());
    card.damaged = true;
    let mut d = prepared(card, &[]);
    unlock(&mut d);
    home_open(&mut d, 0);
    assert_eq!(d.title(), "Card error");

    // No PSBT on the card.
    let mut d = prepared(MemCard::new().with("README.TXT", b"x"), &[]);
    unlock(&mut d);
    home_open(&mut d, 0);
    assert_eq!(d.title(), "No PSBT files");

    // Pulled between the file list and opening the file.
    let mut d = prepared(MemCard::new().with("TX.PSB", &p.serialize()), &[]);
    unlock(&mut d);
    home_open(&mut d, 0);
    d.app.card_mut().present = false;
    d.click(Key::Y);
    d.wait(20);
    assert_eq!(d.title(), "No card");
    assert_eq!(d.app.signed_count(), 0);

    // Pulled in the middle of writing the signed PSBT: the device says
    // so and keeps the QR code; with the card back, saving again writes
    // the whole file.
    let mut d = prepared(MemCard::new().with("TX.PSB", &p.serialize()), &[]);
    unlock(&mut d);
    open_first_file(&mut d);
    page_to_confirm(&mut d);
    d.press(Key::Y, HOLD + 100);
    d.wait(20);
    d.app.card_mut().pull_after = Some(100);
    d.click(Key::Y);
    d.wait(20);
    assert_eq!(d.title(), "Not saved", "{}", d.text());
    assert_eq!(d.app.card().files["TX-S.PSB"].len(), 100);
    d.click(Key::Y);
    assert_eq!(d.title(), "Signed");
    d.click(Key::Y);
    d.wait(20);
    assert_eq!(d.title(), "Not saved");
    d.click(Key::Y);
    d.app.card_mut().present = true;
    d.click(Key::Y);
    d.wait(20);
    assert_eq!(d.title(), "Saved");
    assert_eq!(d.app.card().files["TX-S.PSB"], signed);
}

#[test]
fn signed_qr_frames_decode_to_the_signed_psbt() {
    let p = busy_payment(account().watch_only());
    let mut d = prepared(MemCard::new().with("TX.PSB", &p.serialize()), &[]);
    unlock(&mut d);
    open_first_file(&mut d);
    page_to_confirm(&mut d);
    d.press(Key::Y, HOLD + 100);
    d.wait(20);
    let mut dec = ur::Decoder::new();
    let mut frames = 0;
    while !dec.is_complete() {
        dec.receive(d.app.qr_text().unwrap()).unwrap();
        frames += 1;
        assert!(frames < 200);
        d.wait(qoima_ui::qr::FRAME_MS);
    }
    let (t, cbor) = dec.result().unwrap().unwrap();
    assert_eq!(registry::psbt_from_ur(t, cbor).unwrap(), direct_sign(&p));
}

#[test]
fn wrong_pins_count_down_then_wipe() {
    let mut d = prepared(MemCard::new(), &[]);
    for i in 1..=10u32 {
        assert_eq!(d.title(), "Enter PIN");
        if i > 1 {
            assert!(d.text().contains(&format!("{} attempt", 11 - i)), "{}", d.text());
        }
        d.enter_pin("000000").unwrap();
        d.wait(20);
        if i < 10 {
            assert_eq!(d.title(), "Wrong PIN");
            assert!(d.text().contains(&format!("{} attempt", 10 - i)), "{}", d.text());
            assert_eq!(d.text().contains("erases the keys"), 10 - i <= 3, "{}", d.text());
            d.click(Key::Y);
        }
    }
    assert_eq!(d.title(), "Erased", "{}", d.text());
    assert!(!d.app.device().is_initialized().unwrap());
    d.click(Key::Y);
    assert_eq!(d.title(), "qoima");
}

#[test]
fn short_and_mismatched_pins() {
    let mut d = fresh(MemCard::new());
    for _ in 0..4 {
        d.click(Key::Y);
    }
    d.press(Key::Y, 1600);
    assert_eq!(d.title(), "New PIN");
    d.enter_pin("123").unwrap();
    assert_eq!(d.title(), "New PIN");
    assert!(d.text().contains("At least 6 digits"));
    for _ in 0..3 {
        d.click(Key::B);
    }
    d.enter_pin("111111").unwrap();
    assert_eq!(d.title(), "Repeat PIN");
    d.enter_pin("111112").unwrap();
    assert_eq!(d.title(), "PINs differ");
    d.click(Key::Y);
    assert_eq!(d.title(), "New PIN");
    assert!(!d.app.device().is_initialized().unwrap());
}

#[test]
fn vault_secrets_show_only_while_y_is_held() {
    let bank = Entry::BankAccount {
        name: "Household".into(),
        bank: "Example Bank".into(),
        number: "DE89 3704 0044 0532 0130 00".into(),
        card: "4111 1111 1111 1234".into(),
        notes: "".into(),
    };
    let pw = Entry::Password {
        title: "Mail".into(),
        username: "me".into(),
        password: "correct horse".into(),
        url: "".into(),
        notes: "".into(),
    };
    let mut d = prepared(MemCard::new(), &[bank, pw]);
    unlock(&mut d);
    home_open(&mut d, 2);
    assert_eq!(d.title(), "Vault");
    assert!(d.text().contains("Bank: Household"));
    assert!(d.text().contains("Password: Mail"));
    d.click(Key::Y);
    assert_eq!(d.title(), "Household");
    let hidden = d.text();
    assert!(!hidden.contains("0532"), "{hidden}");
    assert!(hidden.contains("**** **** **** 1234"));
    d.hold_down(Key::Y, 400);
    let shown = d.text();
    assert!(shown.contains("DE89 3704 0044 0532 0130 00"), "{shown}");
    assert!(shown.contains("4111 1111 1111 1234"));
    d.hold_down(Key::Y, 2000);
    assert!(d.text().contains("0532"));
    d.release(Key::Y);
    assert!(!d.text().contains("0532"));
    d.click(Key::B);
    assert_eq!(d.title(), "Vault");
}

#[test]
fn wiping_takes_two_screens_and_a_hold() {
    let mut d = prepared(MemCard::new(), &[]);
    unlock(&mut d);
    home_open(&mut d, 4);
    assert_eq!(d.title(), "Wipe device?");
    d.click(Key::B);
    assert!(d.text().contains("> Wipe device"));
    d.click(Key::Y);
    d.click(Key::Y);
    assert!(matches!(d.view().body, Body::Hold { .. }));
    d.press(Key::Y, 2500);
    assert!(d.app.device().is_initialized().unwrap());
    d.press(Key::Y, 3100);
    d.wait(20);
    assert_eq!(d.title(), "Wiped", "{}", d.text());
    assert!(!d.app.device().is_initialized().unwrap());
    assert!(!d.app.is_unlocked());
}

#[test]
fn locks_after_five_idle_minutes() {
    let mut d = prepared(MemCard::new(), &[]);
    unlock(&mut d);
    d.wait(qoima_ui::app::IDLE_LOCK_MS - 1000);
    assert!(d.app.is_unlocked());
    d.click(Key::X);
    d.wait(qoima_ui::app::IDLE_LOCK_MS - 1000);
    assert!(d.app.is_unlocked());
    d.wait(2000);
    assert!(!d.app.is_unlocked());
    assert_eq!(d.title(), "Enter PIN");
}

#[test]
fn damaged_storage_can_be_erased() {
    let mut store = qoima_storage::device::MemStore::new();
    store.write(Slot::Keys, b"not a key blob").unwrap();
    let app = qoima_ui::App::new(
        qoima_storage::device::Device::new(store),
        MemCard::new(),
        Zeros,
        qoima_crypto::zeroize::Zeroizing::new(SECRET),
        config(),
        0,
    );
    let mut d = qoima_ui::drive::Driver::new(app, 0);
    assert_eq!(d.title(), "Storage damaged");
    d.click(Key::B);
    assert_eq!(d.title(), "Storage damaged");
    d.click(Key::Y);
    d.press(Key::Y, 3100);
    d.wait(20);
    assert_eq!(d.title(), "Wiped");
    d.click(Key::Y);
    assert_eq!(d.title(), "qoima");
}

#[test]
fn account_export_is_the_crypto_account_ur() {
    let mut d = prepared(MemCard::new(), &[]);
    unlock(&mut d);
    home_open(&mut d, 1);
    assert_eq!(d.title(), "Account");
    let flat: String = d.text().split_whitespace().collect();
    assert!(flat.contains(&account().watch_only().slip132()), "{}", d.text());
    d.click(Key::Y);
    let mut dec = ur::Decoder::new();
    let mut n = 0;
    while !dec.is_complete() {
        dec.receive(d.app.qr_text().unwrap()).unwrap();
        d.wait(qoima_ui::qr::FRAME_MS);
        n += 1;
        assert!(n < 50);
    }
    let (t, cbor) = dec.result().unwrap().unwrap();
    assert_eq!(t, registry::CRYPTO_ACCOUNT);
    assert_eq!(cbor, registry::Account::for_account(account().watch_only()).to_cbor());
    d.click(Key::B);
    assert_eq!(d.title(), "Account");
}

#[test]
fn slow_work_waits_until_its_screen_is_drawn() {
    let mut d = prepared(MemCard::new(), &[]);
    for c in PIN.bytes() {
        for _ in 0..(c - b'0') {
            d.click(Key::X);
        }
        d.click(Key::Y);
        for _ in 0..(10 - (c - b'0')) % 10 {
            d.click(Key::X);
        }
    }
    // Hold Y past a long press, stepping the app without drawing.
    let mut now = d.now;
    for _ in 0..400 {
        now += 5;
        d.app.step(now, [false, false, false, true]);
    }
    assert!(d.app.is_busy(), "{}", d.text());
    assert!(!d.app.is_unlocked());
    assert!(matches!(d.view().body, Body::Busy { .. }));
    assert!(d.app.take_redraw());
    d.app.step(now + 5, [false, false, false, true]);
    assert!(!d.app.is_busy());
    assert!(d.app.is_unlocked(), "{}", d.text());
}
