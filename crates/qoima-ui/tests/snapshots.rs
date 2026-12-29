//! Every screen of the flow, rendered to pixels and compared with the
//! checked-in PNG files in `tests/snapshots/`. Each screen is also drawn
//! band by band, the way the firmware does it, and must give the same
//! pixels.
//!
//! After an intended change, run with `QOIMA_BLESS=1` to rewrite the
//! files (and `docs/assets/screens.png`), then look at them.

mod common;
use common::*;

use qoima_storage::device::{Slot, Store};
use qoima_storage::entry::Entry;
use qoima_ui::card::{MAX_PSBT_FILE, MemCard};
use qoima_ui::input::Key;
use qoima_ui::strip::{Frame, STRIP_ROWS};
use qoima_ui::view::{Body, View};
use qoima_ui::{HEIGHT, WIDTH};
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots")
}

fn bless() -> bool {
    std::env::var_os("QOIMA_BLESS").is_some()
}

fn write_png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    let f = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::High);
    enc.write_header().unwrap().write_image_data(rgb).unwrap();
}

fn read_png(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let data = std::fs::read(path).ok()?;
    let dec = png::Decoder::new(std::io::Cursor::new(data));
    let mut r = dec.read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgb || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some((info.width, info.height, buf))
}

/// Writes `rgb` to `path` when blessing (only if the pixels changed),
/// otherwise compares; returns an error text on a difference.
fn compare(path: &Path, w: u32, h: u32, rgb: &[u8]) -> Result<(), String> {
    let old = read_png(path);
    let same = old.as_ref().is_some_and(|(ow, oh, o)| (*ow, *oh) == (w, h) && o == rgb);
    if same {
        return Ok(());
    }
    if bless() {
        write_png(path, w, h, rgb);
        return Ok(());
    }
    let actual = Path::new(env!("CARGO_TARGET_TMPDIR")).join(path.file_name().unwrap());
    write_png(&actual, w, h, rgb);
    let diff = match old {
        Some((_, _, o)) if o.len() == rgb.len() => {
            format!("{} pixels differ", o.chunks(3).zip(rgb.chunks(3)).filter(|(a, b)| a != b).count())
        }
        Some(_) => String::from("size differs"),
        None => String::from("no golden file"),
    };
    Err(format!("{}: {diff}; actual in {}", path.display(), actual.display()))
}

struct Shots {
    taken: Vec<(String, Frame)>,
    failures: Vec<String>,
}

impl Shots {
    fn take(&mut self, name: &str, view: &View) {
        let frame = Frame::of(view);
        // The firmware's way: 24-row bands, and an odd band height whose
        // last band is short.
        assert!(Frame::by_strips(view, STRIP_ROWS) == frame, "{name}: bands differ from the full frame");
        assert!(Frame::by_strips(view, 7) == frame, "{name}: 7-row bands differ from the full frame");
        if let Err(e) = compare(&dir().join(format!("{name}.png")), WIDTH, HEIGHT, &frame.to_rgb8()) {
            self.failures.push(e);
        }
        assert!(!self.taken.iter().any(|(n, _)| n == name), "{name} taken twice");
        self.taken.push((String::from(name), frame));
    }

    fn get(&self, name: &str) -> &Frame {
        &self.taken.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("no shot {name}")).1
    }
}

/// Steps with `key` held until the view matches `f`.
fn hold_until(d: &mut D, key: Key, f: impl Fn(&View) -> bool) {
    d.hold_down(key, 0);
    for _ in 0..2000 {
        d.step();
        if f(&d.view()) {
            return;
        }
    }
    panic!("never reached: {}", d.text());
}

fn is_busy(v: &View) -> bool {
    matches!(v.body, Body::Busy { .. })
}

fn bank() -> Entry {
    Entry::BankAccount {
        name: "Household".into(),
        bank: "Example Bank".into(),
        number: "DE89 3704 0044 0532 0130 00".into(),
        card: "4111 1111 1111 1234".into(),
        notes: "Joint account, statements by post.".into(),
    }
}

fn mail() -> Entry {
    Entry::Password {
        title: "Mail".into(),
        username: "me@example.org".into(),
        password: "correct horse battery".into(),
        url: "mail.example.org".into(),
        notes: "".into(),
    }
}

fn setup_screens(s: &mut Shots) {
    let mut d = fresh(MemCard::new());
    s.take("welcome", &d.view());
    d.click(Key::Y);
    s.take("network", &d.view());
    d.click(Key::Y);
    s.take("words_1", &d.view());
    d.click(Key::Y);
    s.take("words_2", &d.view());
    d.click(Key::Y);
    d.hold_down(Key::Y, 800);
    s.take("backup_hold", &d.view());
    d.release(Key::Y);
    d.press(Key::Y, 1600);
    for _ in 0..3 {
        d.click(Key::X);
    }
    d.click(Key::Y);
    d.click(Key::Y);
    for _ in 0..4 {
        d.click(Key::X);
    }
    s.take("new_pin", &d.view());
    d.long(Key::Y);
    s.take("new_pin_short", &d.view());
    for _ in 0..2 {
        d.click(Key::B);
    }
    d.enter_pin(PIN).unwrap();
    d.enter_pin("111111").unwrap();
    s.take("pins_differ", &d.view());
    d.click(Key::Y);
    d.enter_pin(PIN).unwrap();
    // Repeat the PIN, stopping on the busy screen.
    for c in PIN.bytes() {
        let cur = match d.view().body {
            Body::Pin { digit, .. } => digit,
            _ => panic!(),
        };
        for _ in 0..((c - b'0') + 10 - cur) % 10 {
            d.click(Key::X);
        }
        d.click(Key::Y);
    }
    hold_until(&mut d, Key::Y, is_busy);
    s.take("busy_setup", &d.view());
    d.release(Key::Y);
    s.take("home", &d.view());
}

fn pin_screens(s: &mut Shots) {
    let mut d = prepared(MemCard::new(), &[]);
    for _ in 0..2 {
        d.click(Key::X);
        d.click(Key::Y);
    }
    s.take("enter_pin", &d.view());
    d.long(Key::Y);
    s.take("enter_pin_short", &d.view());
    d.click(Key::Y);
    d.click(Key::Y);
    d.long(Key::Y);
    d.wait(20);
    // One wrong PIN so far.
    s.take("wrong_pin", &d.view());
    d.click(Key::Y);
    s.take("enter_pin_retry", &d.view());
    for _ in 0..5 {
        d.enter_pin("0000").unwrap();
        d.wait(20);
        d.click(Key::Y);
    }
    // The seventh: three left, and the warning turns red.
    d.enter_pin("0000").unwrap();
    d.wait(20);
    s.take("wrong_pin_warning", &d.view());
    d.click(Key::Y);
    for _ in 0..2 {
        d.enter_pin("0000").unwrap();
        d.wait(20);
        d.click(Key::Y);
    }
    d.enter_pin("0000").unwrap();
    d.wait(20);
    s.take("erased", &d.view());
}

fn sign_screens(s: &mut Shots) {
    let w = account();
    let p = busy_payment(w.watch_only());
    let card = MemCard::new()
        .with("PAYMENT.PSB", &p.serialize())
        .with("TOOMUCH.PSB", &high_fee_payment(w.watch_only()).serialize());
    let mut d = prepared(card, &[]);
    unlock(&mut d);
    home_open(&mut d, 0);
    s.take("files", &d.view());
    d.click(Key::Y);
    d.wait(20);
    let n = d.view().page.unwrap().1;
    for i in 0..n {
        s.take(&format!("review_{}", i + 1), &d.view());
        d.click(Key::Y);
    }
    s.take("confirm", &d.view());
    d.hold_down(Key::Y, 1100);
    s.take("confirm_hold", &d.view());
    hold_until(&mut d, Key::Y, is_busy);
    s.take("busy_signing", &d.view());
    d.release(Key::Y);
    assert_eq!(d.title(), "Signed");
    s.take("signed_qr", &d.view());
    d.wait(qoima_ui::qr::FRAME_MS);
    s.take("signed_qr_2", &d.view());
    d.click(Key::Y);
    d.wait(20);
    s.take("saved", &d.view());
    d.click(Key::Y);
    d.app.card_mut().present = false;
    d.click(Key::Y);
    d.wait(20);
    s.take("not_saved", &d.view());
    d.click(Key::Y);
    d.click(Key::B);

    // A fee the review warns about: the warning is on the last page.
    d.app.card_mut().present = true;
    home_open(&mut d, 0);
    d.click(Key::X);
    d.click(Key::Y);
    d.wait(20);
    let n = d.view().page.unwrap().1;
    for _ in 1..n {
        d.click(Key::Y);
    }
    s.take("review_warning", &d.view());
    d.click(Key::B);
    s.take("not_signed", &d.view());
}

fn refusal_screens(s: &mut Shots) {
    let other = {
        let seed = qoima_core::bip39::Mnemonic::from_entropy(&[9; 16]).unwrap().to_seed("").unwrap();
        qoima_core::account::Account::from_seed(&seed.0, qoima_core::network::Network::Testnet, 0).unwrap()
    };
    let cases: [(&str, &str, Vec<u8>); 3] = [
        ("refused", "OTHER.PSB", payment(other.watch_only()).serialize()),
        ("not_a_psbt", "NOTES.PSB", b"meeting notes".to_vec()),
        ("too_large", "HUGE.PSB", vec![0; MAX_PSBT_FILE as usize + 1]),
    ];
    for (shot, name, data) in cases {
        let mut d = prepared(MemCard::new().with(name, &data), &[]);
        unlock(&mut d);
        home_open(&mut d, 0);
        d.click(Key::Y);
        d.wait(20);
        s.take(shot, &d.view());
    }
    let mut card = MemCard::new();
    card.present = false;
    let mut d = prepared(card, &[]);
    unlock(&mut d);
    home_open(&mut d, 0);
    s.take("no_card", &d.view());
    d.click(Key::Y);
    d.app.card_mut().present = true;
    home_open(&mut d, 0);
    s.take("no_files", &d.view());
}

fn account_and_vault_screens(s: &mut Shots) {
    let mut d = prepared(MemCard::new(), &[bank(), mail()]);
    unlock(&mut d);
    home_open(&mut d, 1);
    s.take("account", &d.view());
    d.click(Key::Y);
    s.take("account_qr", &d.view());
    d.click(Key::B);
    d.click(Key::B);
    home_open(&mut d, 2);
    s.take("vault", &d.view());
    d.click(Key::Y);
    s.take("vault_bank", &d.view());
    d.hold_down(Key::Y, 300);
    s.take("vault_bank_shown", &d.view());
    d.release(Key::Y);
    d.click(Key::B);
    d.click(Key::X);
    d.click(Key::Y);
    s.take("vault_password", &d.view());
    d.click(Key::B);
    d.click(Key::B);

    let mut empty = prepared(MemCard::new(), &[]);
    unlock(&mut empty);
    home_open(&mut empty, 2);
    s.take("vault_empty", &empty.view());

    home_open(&mut d, 4);
    s.take("wipe_warning", &d.view());
    d.click(Key::Y);
    d.hold_down(Key::Y, 1500);
    s.take("wipe_hold", &d.view());
    hold_until(&mut d, Key::Y, is_busy);
    s.take("busy_wipe", &d.view());
    d.release(Key::Y);
    s.take("wiped", &d.view());
}

fn damaged_screen(s: &mut Shots) {
    let mut store = qoima_storage::device::MemStore::new();
    store.write(Slot::Keys, b"garbage").unwrap();
    let app = qoima_ui::App::new(
        qoima_storage::device::Device::new(store),
        MemCard::new(),
        Zeros,
        qoima_crypto::zeroize::Zeroizing::new(SECRET),
        config(),
        0,
    );
    let d = qoima_ui::drive::Driver::new(app, 0);
    s.take("damaged", &d.view());
}

/// The firmware's boot screens.
fn boot_screens(s: &mut Shots) {
    use qoima_ui::boot::{self, BootInfo, StoreState};
    s.take("boot_selftests", &boot::starting("0.1.0"));
    let info = BootInfo {
        version: "0.1.0",
        stack_bytes: 9_000,
        stack_size: 32 * 1024,
        store: StoreState::Ok,
        secret_created: false,
    };
    s.take("boot_summary", &boot::summary(&info));
    s.take("boot_summary_new", &boot::summary(&BootInfo { store: StoreState::Empty, secret_created: true, ..info }));
    s.take("boot_selftest_failed", &boot::halted("Self-test failed", &["Failed: known-answer tests"]));
    s.take(
        "boot_secret_missing",
        &boot::halted(
            "Device secret missing",
            &[
                "There is a vault but no device",
                "secret in flash, so the vault",
                "cannot be opened. See",
                "docs/bring-up.md.",
            ],
        ),
    );
}

/// Six key screens on one image for the README, two columns.
const GALLERY: [&str; 6] = ["enter_pin", "review_1", "review_3", "confirm_hold", "signed_qr", "vault_bank"];

fn gallery(s: &Shots) -> Result<(), String> {
    let (gap, cols, rows) = (12u32, 2u32, 3u32);
    let w = cols * WIDTH + (cols + 1) * gap;
    let h = rows * HEIGHT + (rows + 1) * gap;
    let mut img = vec![0xffu8; (w * h * 3) as usize];
    for (i, name) in GALLERY.iter().enumerate() {
        let rgb = s.get(name).to_rgb8();
        let (x0, y0) = (gap + (i as u32 % cols) * (WIDTH + gap), gap + (i as u32 / cols) * (HEIGHT + gap));
        for y in 0..HEIGHT {
            let src = &rgb[(y * WIDTH * 3) as usize..((y + 1) * WIDTH * 3) as usize];
            let at = (((y0 + y) * w + x0) * 3) as usize;
            img[at..at + src.len()].copy_from_slice(src);
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/assets/screens.png");
    compare(&path, w, h, &img)
}

#[test]
fn every_screen_matches_its_snapshot() {
    let mut s = Shots { taken: Vec::new(), failures: Vec::new() };
    setup_screens(&mut s);
    pin_screens(&mut s);
    sign_screens(&mut s);
    refusal_screens(&mut s);
    account_and_vault_screens(&mut s);
    damaged_screen(&mut s);
    boot_screens(&mut s);
    if let Err(e) = gallery(&s) {
        s.failures.push(e);
    }
    // Golden files nobody takes any more.
    for f in std::fs::read_dir(dir()).unwrap() {
        let name = f.unwrap().file_name().into_string().unwrap();
        let stem = name.trim_end_matches(".png");
        if !s.taken.iter().any(|(n, _)| n == stem) {
            s.failures.push(format!("{name} is not a screen any more"));
        }
    }
    eprintln!("QOIMA-TALLY|Screens|snapshots compared, full frame and bands|{}", s.taken.len());
    assert!(s.failures.is_empty(), "{}", s.failures.join("\n"));
}
