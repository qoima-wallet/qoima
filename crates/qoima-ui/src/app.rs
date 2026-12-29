//! The device's flow, as a state machine.
//!
//! [`App`] owns the device (its store), the card, the random generator
//! and the device secret. The platform calls [`App::step`] every few
//! milliseconds with the raw button levels, and draws [`App::view`]
//! whenever [`App::take_redraw`] says so.
//!
//! Slow work (Argon2id, signing, the card) runs inside `step`, but only
//! after the screen saying so has been drawn: a state that starts such
//! work shows a busy view first, and the work runs on the next call after
//! `take_redraw` returned `true`.
//!
//! What the flow guarantees, and the tests check:
//!
//! - the only way to sign is: a PSBT from the card passes
//!   [`qoima_core::review::review`], every page of its review is shown in
//!   order, then Y is held for [`HOLD_SIGN_MS`]. What gets signed is the
//!   reviewed PSBT in memory; the card is not read again;
//! - wiping takes two screens and a [`HOLD_WIPE_MS`] hold;
//! - secret vault fields show only while Y is held;
//! - the device locks itself after [`IDLE_LOCK_MS`] without input.

use crate::card::{Card, CardError, FileInfo, MAX_PSBT_FILE, signed_name};
use crate::input::{Buttons, Event, Key};
use crate::layout::{self, BIG_COLS, CONTENT_HEIGHT, TEXT_COLS, grouped_lines, wrap};
use crate::qr::{Anim, FRAME_MS};
use crate::view::{Body, Row, Tone, View};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use qoima_core::account::Account;
use qoima_core::amount::format_btc;
use qoima_core::bip39::Mnemonic;
use qoima_core::network::Network;
use qoima_core::psbt::{MAGIC, Psbt};
use qoima_core::review::{self, Review};
use qoima_core::screen::{Line, Screen};
use qoima_crypto::zeroize::Zeroizing;
use qoima_storage::device::{Device, Error as DeviceError, Listed, Rng, Session, Settings, Store};
use qoima_storage::entry::{Entry, Kind, SeedNetwork, Text, mask_card};
use qoima_transport::registry;

/// Fewest digits for a new PIN.
pub const MIN_PIN: usize = 6;
/// Fewest digits accepted when unlocking (PINs set by the simulator may
/// be shorter than [`MIN_PIN`]).
pub const MIN_UNLOCK_PIN: usize = 4;
/// Most digits in a PIN.
pub const MAX_PIN: usize = 16;
/// Hold to sign.
pub const HOLD_SIGN_MS: u32 = 2000;
/// Hold to wipe.
pub const HOLD_WIPE_MS: u32 = 3000;
/// Hold to confirm the words are written down.
pub const HOLD_WORDS_MS: u32 = 1500;
/// Lock after this long without a button press.
pub const IDLE_LOCK_MS: u32 = 5 * 60 * 1000;
/// Words in a new seed.
pub const WORDS: usize = 24;
/// Words per page when showing them.
const WORDS_PER_PAGE: usize = 12;

/// How the platform sets the flow up.
#[derive(Clone, Debug)]
pub struct Config {
    /// Networks offered at setup, first one preselected. Mainnet is never
    /// offered before the audit; it is removed if listed.
    pub networks: Vec<Network>,
    /// Argon2id and failure-limit settings for a new wallet.
    pub settings: Settings,
    /// The device secret is kept in flash (development builds without
    /// OTP provisioning). The setup screen says so.
    pub secret_in_flash: bool,
}

impl Config {
    /// The firmware's settings: testnet, signet and regtest, device
    /// Argon2id parameters, the secret in flash.
    pub fn device() -> Config {
        Config {
            networks: vec![Network::Testnet, Network::Signet, Network::Regtest],
            settings: Settings::DEVICE,
            secret_in_flash: true,
        }
    }
}

/// How the screen names a network.
pub fn network_name(n: Network) -> &'static str {
    match n {
        Network::Bitcoin => "mainnet",
        Network::Testnet => "testnet",
        Network::Signet => "signet",
        Network::Regtest => "regtest",
    }
}

fn to_seed_network(n: Network) -> SeedNetwork {
    match n {
        Network::Bitcoin => SeedNetwork::Bitcoin,
        Network::Testnet => SeedNetwork::Testnet,
        Network::Signet => SeedNetwork::Signet,
        Network::Regtest => SeedNetwork::Regtest,
    }
}

fn from_seed_network(n: SeedNetwork) -> Network {
    match n {
        SeedNetwork::Bitcoin => Network::Bitcoin,
        SeedNetwork::Testnet => Network::Testnet,
        SeedNetwork::Signet => Network::Signet,
        SeedNetwork::Regtest => Network::Regtest,
    }
}

/// The account a stored seed entry describes.
fn account_from(e: &Entry) -> Option<Account> {
    let Entry::Seed { network, account, passphrase, .. } = e else { return None };
    let m = Mnemonic::from_entropy(e.entropy()?).ok()?;
    let seed = m.to_seed(passphrase.as_str()).ok()?;
    Account::from_seed(&seed.0, from_seed_network(*network), *account).ok()
}

/// Reads a PSBT file: binary (starting with the PSBT magic) or base64
/// text.
pub fn decode_psbt_file(bytes: &[u8]) -> Result<Psbt, String> {
    if bytes.starts_with(&MAGIC) {
        return Psbt::parse(bytes).map_err(|e| format!("{e}"));
    }
    let text = core::str::from_utf8(bytes).map_err(|_| String::from("neither binary PSBT nor base64 text"))?;
    let raw = qoima_core::base64::decode(text.trim()).ok_or_else(|| String::from("neither binary PSBT nor base64"))?;
    Psbt::parse(&raw).map_err(|e| format!("{e}"))
}

fn btc(sats: u64) -> String {
    format!("{} BTC", format_btc(sats))
}

fn text_rows(s: &str, tone: Tone) -> Vec<Row> {
    wrap(s, TEXT_COLS).into_iter().map(|t| Row::text(t, tone)).collect()
}

fn rows(parts: &[(&str, Tone)]) -> Vec<Row> {
    let mut out = Vec::new();
    for (i, (s, tone)) in parts.iter().enumerate() {
        if i > 0 {
            out.push(Row::Gap);
        }
        out.extend(text_rows(s, *tone));
    }
    out
}

/// Digits being entered.
struct Pin {
    digits: Zeroizing<Vec<u8>>,
    cur: u8,
    short: bool,
}

enum PinAction {
    None,
    Submit,
    Cancel,
}

impl Pin {
    fn new() -> Pin {
        Pin { digits: Zeroizing::new(Vec::new()), cur: 0, short: false }
    }

    fn event(&mut self, e: Event, min: usize) -> PinAction {
        match e {
            Event::Click(Key::X) => self.cur = (self.cur + 1) % 10,
            Event::Click(Key::A) => self.cur = (self.cur + 9) % 10,
            Event::Click(Key::Y) => {
                if self.digits.len() < MAX_PIN {
                    self.digits.push(b'0' + self.cur);
                }
                self.short = false;
            }
            Event::Click(Key::B) => {
                self.digits.pop();
            }
            Event::Long(Key::Y) => {
                if self.digits.len() >= min {
                    return PinAction::Submit;
                }
                self.short = true;
            }
            Event::Long(Key::B) => return PinAction::Cancel,
            _ => {}
        }
        PinAction::None
    }

    fn take(&mut self) -> Zeroizing<Vec<u8>> {
        core::mem::replace(&mut self.digits, Zeroizing::new(Vec::new()))
    }
}

/// What the unlocked device keeps between presses.
struct Open {
    session: Session,
    account: Account,
}

enum State {
    Damaged,
    Welcome,
    Network { sel: usize },
    Words { m: Mnemonic, net: Network, page: usize },
    WordsCheck { m: Mnemonic, net: Network },
    NewPin { m: Mnemonic, net: Network, pin: Pin, first: Option<Zeroizing<Vec<u8>>> },
    Locked { pin: Pin, failures: u32, max: u32 },
    Message { title: String, tone: Tone, rows: Vec<Row>, then: Box<State> },
    Home { sel: usize },
    Files { files: Vec<FileInfo>, sel: usize },
    Review { r: Box<Review>, file: String, pages: Vec<Vec<Row>>, page: usize },
    Confirm { r: Box<Review>, file: String, pages: Vec<Vec<Row>> },
    Signed { anim: Box<Anim>, psbt: Vec<u8>, out: String, next: u32 },
    Account { pages: Vec<Vec<Row>>, page: usize },
    AccountQr { anim: Box<Anim>, next: u32 },
    Vault { items: Vec<Listed>, sel: usize },
    Entry { entry: Entry, page: usize, reveal: bool },
    WipeWarn,
    WipeHold { damaged: bool },
    Busy { what: &'static str, detail: &'static str },
}

enum Job {
    Unlock(Zeroizing<Vec<u8>>),
    Create { m: Mnemonic, net: Network, pin: Zeroizing<Vec<u8>> },
    ListFiles,
    Read(FileInfo),
    Sign { r: Box<Review>, file: String },
    Save { anim: Box<Anim>, psbt: Vec<u8>, out: String },
    Wipe,
}

/// The device's flow. See the module documentation.
pub struct App<S: Store, C: Card, R: Rng> {
    dev: Device<S>,
    card: C,
    rng: R,
    secret: Zeroizing<[u8; 32]>,
    cfg: Config,
    buttons: Buttons,
    state: State,
    open: Option<Open>,
    pending: Option<Job>,
    drawn: bool,
    redraw: bool,
    hold: Option<u32>,
    hold_shown: u32,
    now: u32,
    last_input: u32,
    signed: usize,
}

const MENU_HINTS: [(Key, &str); 4] = [(Key::A, "Up"), (Key::X, "Down"), (Key::B, "Back"), (Key::Y, "Open")];
const HOME_ITEMS: [&str; 5] = ["Sign PSBT from card", "Show account", "Vault", "Lock", "Wipe device"];

fn menu(title: impl Into<String>, items: Vec<String>, sel: usize, hints: &[(Key, &'static str)]) -> View {
    let n = items.len();
    let mut v = View::new(title, Tone::Normal, Body::Menu { items, selected: sel });
    for (k, h) in hints {
        v = v.hint(*k, h);
    }
    v.page = Some((sel, n));
    v
}

/// Moves a menu selection; returns the key that chose or left.
fn menu_event(sel: &mut usize, len: usize, e: Event) -> Option<Key> {
    match e {
        Event::Click(Key::A) => *sel = sel.saturating_sub(1),
        Event::Click(Key::X) => *sel = (*sel + 1).min(len.saturating_sub(1)),
        Event::Click(k @ (Key::Y | Key::B)) => return Some(k),
        _ => {}
    }
    None
}

impl<S: Store, C: Card, R: Rng> App<S, C, R> {
    /// The flow for a device, starting at `now` milliseconds.
    pub fn new(dev: Device<S>, card: C, rng: R, secret: Zeroizing<[u8; 32]>, mut cfg: Config, now: u32) -> Self {
        cfg.networks.retain(|n| *n != Network::Bitcoin);
        if cfg.networks.is_empty() {
            cfg.networks.push(Network::Testnet);
        }
        let mut app = App {
            dev,
            card,
            rng,
            secret,
            cfg,
            buttons: Buttons::new(),
            state: State::Welcome,
            open: None,
            pending: None,
            drawn: false,
            redraw: true,
            hold: None,
            hold_shown: 0,
            now,
            last_input: now,
            signed: 0,
        };
        app.state = app.start();
        app
    }

    /// Feeds the button levels sampled at `now` and runs whatever is due.
    pub fn step(&mut self, now: u32, raw: [bool; 4]) {
        self.now = now;
        let mut events = [None; 16];
        let mut n = 0;
        self.buttons.update(now, raw, |e| {
            if n < events.len() {
                events[n] = Some(e);
                n += 1;
            }
        });
        for e in events.into_iter().flatten() {
            self.last_input = now;
            if self.pending.is_none() {
                self.event(e);
            }
        }
        self.tick();
    }

    /// Whether the screen must be drawn again. Returning `true` also
    /// tells the flow that the current view will be on screen, which lets
    /// waiting work start on the next [`App::step`].
    pub fn take_redraw(&mut self) -> bool {
        if self.redraw {
            self.redraw = false;
            self.drawn = true;
            true
        } else {
            false
        }
    }

    /// Whether the device is unlocked.
    pub fn is_unlocked(&self) -> bool {
        self.open.is_some()
    }

    /// Whether slow work is waiting to run.
    pub fn is_busy(&self) -> bool {
        self.pending.is_some()
    }

    /// The card.
    pub fn card(&self) -> &C {
        &self.card
    }

    /// The card, mutably (tests pull it out).
    pub fn card_mut(&mut self) -> &mut C {
        &mut self.card
    }

    /// The device.
    pub fn device(&self) -> &Device<S> {
        &self.dev
    }

    /// Number of PSBTs signed since start.
    pub fn signed_count(&self) -> usize {
        self.signed
    }

    /// The account, while unlocked.
    pub fn account(&self) -> Option<&Account> {
        self.open.as_ref().map(|o| &o.account)
    }

    /// The signed PSBT on screen, if any.
    pub fn signed_psbt(&self) -> Option<&[u8]> {
        match &self.state {
            State::Signed { psbt, .. } => Some(psbt),
            _ => None,
        }
    }

    /// The UR text of the QR code on screen, if any.
    pub fn qr_text(&self) -> Option<&str> {
        match &self.state {
            State::Signed { anim, .. } | State::AccountQr { anim, .. } => Some(anim.text()),
            _ => None,
        }
    }

    fn set(&mut self, s: State) {
        self.state = s;
        self.redraw = true;
        self.drawn = false;
        if self.hold_needed().is_none() {
            self.hold = None;
        }
    }

    fn start(&mut self) -> State {
        match self.dev.is_initialized() {
            Ok(true) => self.locked(),
            Ok(false) => State::Welcome,
            Err(_) => State::Damaged,
        }
    }

    fn locked(&mut self) -> State {
        match self.dev.failures() {
            Ok((failures, max)) => State::Locked { pin: Pin::new(), failures, max },
            Err(_) => State::Damaged,
        }
    }

    fn lock(&mut self) -> State {
        self.open = None;
        self.locked()
    }

    fn busy(&mut self, what: &'static str, detail: &'static str, job: Job) -> State {
        self.pending = Some(job);
        State::Busy { what, detail }
    }

    fn message(title: &str, tone: Tone, rows: Vec<Row>, then: State) -> State {
        State::Message { title: String::from(title), tone, rows, then: Box::new(then) }
    }

    fn hold_needed(&self) -> Option<u32> {
        match self.state {
            State::WordsCheck { .. } => Some(HOLD_WORDS_MS),
            State::Confirm { .. } => Some(HOLD_SIGN_MS),
            State::WipeHold { .. } => Some(HOLD_WIPE_MS),
            _ => None,
        }
    }

    fn event(&mut self, e: Event) {
        if self.hold_needed().is_some() {
            match e {
                Event::Press(Key::Y) => {
                    self.hold = Some(self.now);
                    self.hold_shown = 0;
                    self.redraw = true;
                    return;
                }
                Event::Release(Key::Y) => {
                    self.hold = None;
                    self.redraw = true;
                    return;
                }
                _ => {}
            }
        }
        if let State::Entry { reveal, .. } = &mut self.state {
            match e {
                Event::Press(Key::Y) => {
                    *reveal = true;
                    self.redraw = true;
                    return;
                }
                Event::Release(Key::Y) => {
                    *reveal = false;
                    self.redraw = true;
                    return;
                }
                _ => {}
            }
        }
        if matches!(e, Event::Press(_) | Event::Release(_)) {
            return;
        }
        let st = core::mem::replace(&mut self.state, State::Welcome);
        let next = self.handle(st, e);
        self.set(next);
    }

    fn handle(&mut self, st: State, e: Event) -> State {
        match st {
            State::Damaged => match e {
                Event::Click(Key::B) => self.start(),
                Event::Click(Key::Y) => State::WipeHold { damaged: true },
                _ => State::Damaged,
            },
            State::Welcome => match e {
                Event::Click(Key::Y) if self.cfg.networks.len() == 1 => self.new_words(self.cfg.networks[0]),
                Event::Click(Key::Y) => State::Network { sel: 0 },
                _ => State::Welcome,
            },
            State::Network { mut sel } => match menu_event(&mut sel, self.cfg.networks.len(), e) {
                Some(Key::Y) => self.new_words(self.cfg.networks[sel]),
                Some(_) => State::Welcome,
                None => State::Network { sel },
            },
            State::Words { m, net, mut page } => {
                let pages = WORDS / WORDS_PER_PAGE;
                match e {
                    Event::Click(Key::A) => page = page.saturating_sub(1),
                    Event::Click(Key::X) => page = (page + 1).min(pages - 1),
                    Event::Click(Key::Y) if page + 1 < pages => page += 1,
                    Event::Click(Key::Y) => return State::WordsCheck { m, net },
                    Event::Long(Key::B) => return State::Welcome,
                    _ => {}
                }
                State::Words { m, net, page }
            }
            State::WordsCheck { m, net } => match e {
                Event::Click(Key::B) => State::Words { m, net, page: 0 },
                _ => State::WordsCheck { m, net },
            },
            State::NewPin { m, net, mut pin, first } => match pin.event(e, MIN_PIN) {
                PinAction::None => State::NewPin { m, net, pin, first },
                PinAction::Cancel => State::WordsCheck { m, net },
                PinAction::Submit => match first {
                    None => State::NewPin { m, net, first: Some(pin.take()), pin: Pin::new() },
                    Some(f) if *f == *pin.digits => {
                        let p = pin.take();
                        self.busy("Setting up", "about 2 seconds", Job::Create { m, net, pin: p })
                    }
                    Some(_) => Self::message(
                        "PINs differ",
                        Tone::Bad,
                        text_rows("The two PINs were not the same. Enter the new PIN again.", Tone::Normal),
                        State::NewPin { m, net, pin: Pin::new(), first: None },
                    ),
                },
            },
            State::Locked { mut pin, failures, max } => match pin.event(e, MIN_UNLOCK_PIN) {
                PinAction::Submit => {
                    let p = pin.take();
                    self.busy("Checking PIN", "about 1 second", Job::Unlock(p))
                }
                _ => State::Locked { pin, failures, max },
            },
            State::Message { title, tone, rows, then } => match e {
                Event::Click(Key::Y | Key::B) => *then,
                _ => State::Message { title, tone, rows, then },
            },
            State::Home { mut sel } => match e {
                Event::Click(Key::B) => self.lock(),
                _ => match menu_event(&mut sel, HOME_ITEMS.len(), e) {
                    Some(Key::Y) => match sel {
                        0 => self.busy("Reading card", "", Job::ListFiles),
                        1 => self.account_pages(),
                        2 => self.vault_list(),
                        3 => self.lock(),
                        _ => State::WipeWarn,
                    },
                    _ => State::Home { sel },
                },
            },
            State::Files { files, mut sel } => match menu_event(&mut sel, files.len(), e) {
                Some(Key::Y) => {
                    let f = files[sel].clone();
                    self.busy("Reading PSBT", "", Job::Read(f))
                }
                Some(_) => State::Home { sel: 0 },
                None => State::Files { files, sel },
            },
            State::Review { r, file, pages, mut page } => {
                let last = pages.len() - 1;
                match e {
                    Event::Click(Key::A) => page = page.saturating_sub(1),
                    Event::Click(Key::X) => page = (page + 1).min(last),
                    Event::Click(Key::Y) if page < last => page += 1,
                    // Only from the last page, so every page was shown.
                    Event::Click(Key::Y) => return State::Confirm { r, file, pages },
                    Event::Click(Key::B) => {
                        return Self::message(
                            "Not signed",
                            Tone::Normal,
                            text_rows("The PSBT was rejected. Nothing was signed.", Tone::Normal),
                            State::Home { sel: 0 },
                        );
                    }
                    _ => {}
                }
                State::Review { r, file, pages, page }
            }
            State::Confirm { r, file, pages } => match e {
                Event::Click(Key::B) => {
                    let page = pages.len() - 1;
                    State::Review { r, file, pages, page }
                }
                _ => State::Confirm { r, file, pages },
            },
            State::Signed { anim, psbt, out, next } => match e {
                Event::Click(Key::Y) => self.busy("Saving", "", Job::Save { anim, psbt, out }),
                Event::Click(Key::B) => State::Home { sel: 0 },
                _ => State::Signed { anim, psbt, out, next },
            },
            State::Account { pages, mut page } => match e {
                Event::Click(Key::A) => {
                    page = page.saturating_sub(1);
                    State::Account { pages, page }
                }
                Event::Click(Key::X) => {
                    page = (page + 1).min(pages.len() - 1);
                    State::Account { pages, page }
                }
                Event::Click(Key::Y) => self.account_qr(),
                Event::Click(Key::B) => State::Home { sel: 1 },
                _ => State::Account { pages, page },
            },
            State::AccountQr { anim, next } => match e {
                Event::Click(Key::B) => self.account_pages(),
                _ => State::AccountQr { anim, next },
            },
            State::Vault { items, mut sel } => match menu_event(&mut sel, items.len(), e) {
                Some(Key::Y) => self.vault_entry(items[sel].id),
                Some(_) => State::Home { sel: 2 },
                None => State::Vault { items, sel },
            },
            State::Entry { entry, mut page, reveal } => match e {
                Event::Click(Key::B) => self.vault_list(),
                Event::Click(Key::A) => {
                    page = page.saturating_sub(1);
                    State::Entry { entry, page, reveal }
                }
                Event::Click(Key::X) => {
                    page += 1;
                    State::Entry { entry, page, reveal }
                }
                _ => State::Entry { entry, page, reveal },
            },
            State::WipeWarn => match e {
                Event::Click(Key::Y) => State::WipeHold { damaged: false },
                Event::Click(Key::B) => State::Home { sel: 4 },
                _ => State::WipeWarn,
            },
            State::WipeHold { damaged } => match e {
                Event::Click(Key::B) if damaged => State::Damaged,
                Event::Click(Key::B) => State::Home { sel: 4 },
                _ => State::WipeHold { damaged },
            },
            s @ State::Busy { .. } => s,
        }
    }

    fn new_words(&mut self, net: Network) -> State {
        let mut entropy = Zeroizing::new([0u8; 32]);
        self.rng.fill(&mut *entropy);
        match Mnemonic::from_entropy(&*entropy) {
            Ok(m) => State::Words { m, net, page: 0 },
            Err(_) => State::Welcome,
        }
    }

    fn tick(&mut self) {
        let now = self.now;
        if self.pending.is_some() {
            if self.drawn {
                let job = self.pending.take().expect("checked");
                let next = self.run(job);
                self.set(next);
            }
            return;
        }
        if let (Some(since), Some(need)) = (self.hold, self.hold_needed()) {
            let held = now.wrapping_sub(since);
            if held >= need {
                self.hold = None;
                let st = core::mem::replace(&mut self.state, State::Welcome);
                let next = self.hold_done(st);
                self.set(next);
                return;
            }
            let p = held * 1000 / need;
            if p >= self.hold_shown + 50 {
                self.hold_shown = p;
                self.redraw = true;
            }
        }
        if let State::Signed { anim, next, .. } | State::AccountQr { anim, next } = &mut self.state
            && (now.wrapping_sub(*next) as i32) >= 0
        {
            // An error cannot happen with the fragment length used; if it
            // did, the previous frame stays.
            let _ = anim.advance();
            *next = now.wrapping_add(FRAME_MS);
            self.redraw = true;
        }
        if self.open.is_some() && now.wrapping_sub(self.last_input) >= IDLE_LOCK_MS {
            let s = self.lock();
            self.set(s);
        }
    }

    fn hold_done(&mut self, st: State) -> State {
        match st {
            State::WordsCheck { m, net } => State::NewPin { m, net, pin: Pin::new(), first: None },
            State::Confirm { r, file, .. } => self.busy("Signing", "", Job::Sign { r, file }),
            State::WipeHold { .. } => self.busy("Erasing", "do not unplug", Job::Wipe),
            s => s,
        }
    }

    fn run(&mut self, job: Job) -> State {
        match job {
            Job::Unlock(pin) => self.unlock(&pin),
            Job::Create { m, net, pin } => self.create(&m, net, &pin),
            Job::ListFiles => match self.card.list() {
                Ok(files) if files.is_empty() => Self::message(
                    "No PSBT files",
                    Tone::Normal,
                    rows(&[
                        ("There is no .psbt file in the top folder of the card.", Tone::Normal),
                        ("Save the unsigned PSBT from the wallet there, in binary or base64.", Tone::Dim),
                    ]),
                    State::Home { sel: 0 },
                ),
                Ok(files) => State::Files { files, sel: 0 },
                Err(e) => self.card_error(e, State::Home { sel: 0 }),
            },
            Job::Read(f) => self.read(&f),
            Job::Sign { r, file } => self.sign(r, &file),
            Job::Save { anim, psbt, out } => {
                let r = self.card.write(&out, &psbt);
                let back = State::Signed { anim, psbt, out: out.clone(), next: self.now };
                match r {
                    Ok(()) => Self::message(
                        "Saved",
                        Tone::Good,
                        rows(&[(&format!("The signed PSBT is on the card as {out}."), Tone::Normal)]),
                        back,
                    ),
                    Err(e) => Self::message(
                        "Not saved",
                        Tone::Bad,
                        rows(&[
                            (&sentence(&e), Tone::Normal),
                            ("The signed PSBT is still shown as a QR code. Insert the card and try again.", Tone::Dim),
                        ]),
                        back,
                    ),
                }
            }
            Job::Wipe => {
                self.open = None;
                match self.dev.wipe() {
                    Ok(()) => Self::message(
                        "Wiped",
                        Tone::Normal,
                        text_rows("The keys and the vault are erased.", Tone::Normal),
                        State::Welcome,
                    ),
                    Err(_) => State::Damaged,
                }
            }
        }
    }

    fn unlock(&mut self, pin: &[u8]) -> State {
        match self.dev.unlock(pin, &self.secret) {
            Ok(u) => {
                let acct = match u.seed() {
                    Ok(Some(e)) => account_from(&e),
                    _ => None,
                };
                let Some(account) = acct else { return State::Damaged };
                if account.watch_only().network() == Network::Bitcoin {
                    drop(u);
                    return Self::message(
                        "Mainnet wallet",
                        Tone::Bad,
                        text_rows("This build of qoima signs on test networks only.", Tone::Normal),
                        self.locked_state(),
                    );
                }
                self.open = Some(Open { session: u.into_session(), account });
                State::Home { sel: 0 }
            }
            Err(DeviceError::WrongPin { remaining }) => {
                let mut r = text_rows(
                    &format!("{remaining} attempt{} left.", if remaining == 1 { "" } else { "s" }),
                    Tone::Normal,
                );
                let tone = if remaining <= 3 { Tone::Bad } else { Tone::Accent };
                if remaining <= 3 {
                    r.push(Row::Gap);
                    r.extend(text_rows(
                        &format!(
                            "After {remaining} more wrong PIN{} the device erases the keys and the vault.",
                            if remaining == 1 { "" } else { "s" }
                        ),
                        Tone::Bad,
                    ));
                }
                let then = self.locked_state();
                Self::message("Wrong PIN", tone, r, then)
            }
            Err(DeviceError::Wiped) => Self::message(
                "Erased",
                Tone::Bad,
                rows(&[
                    ("Too many wrong PINs. The keys and the vault have been erased.", Tone::Normal),
                    ("Set up a new wallet. Coins are recovered from the 24 words.", Tone::Dim),
                ]),
                State::Welcome,
            ),
            Err(DeviceError::NotInitialized) => State::Welcome,
            Err(_) => State::Damaged,
        }
    }

    fn locked_state(&mut self) -> State {
        self.locked()
    }

    fn create(&mut self, m: &Mnemonic, net: Network, pin: &[u8]) -> State {
        let Ok(entry) = Entry::seed(to_seed_network(net), 0, m.entropy(), "") else { return State::Damaged };
        let Ok(seed) = m.to_seed("") else { return State::Damaged };
        let Ok(account) = Account::from_seed(&seed.0, net, 0) else { return State::Damaged };
        let session = match self.dev.initialize(pin, &self.secret, &self.cfg.settings, &mut self.rng) {
            Ok(mut u) => match u.set_seed(&entry, &mut self.rng) {
                Ok(()) => u.into_session(),
                Err(_) => return State::Damaged,
            },
            Err(_) => return State::Damaged,
        };
        self.open = Some(Open { session, account });
        State::Home { sel: 0 }
    }

    fn card_error(&self, e: CardError, then: State) -> State {
        let title = match e {
            CardError::NoCard => "No card",
            CardError::TooLarge { .. } => "File too large",
            _ => "Card error",
        };
        Self::message(
            title,
            Tone::Bad,
            rows(&[(&sentence(&e), Tone::Normal), ("Nothing was signed.", Tone::Dim)]),
            then,
        )
    }

    fn read(&mut self, f: &FileInfo) -> State {
        let home = State::Home { sel: 0 };
        let Some(open) = &self.open else { return self.lock() };
        let bytes = match self.card.read(&f.name, MAX_PSBT_FILE) {
            Ok(b) => b,
            Err(e) => return self.card_error(e, home),
        };
        let psbt = match decode_psbt_file(&bytes) {
            Ok(p) => p,
            Err(e) => {
                return Self::message(
                    "Not a PSBT",
                    Tone::Bad,
                    rows(&[
                        (&format!("{} cannot be read as a PSBT: {e}.", f.name), Tone::Normal),
                        ("Nothing was signed.", Tone::Dim),
                    ]),
                    home,
                );
            }
        };
        match review::review(psbt, open.account.watch_only()) {
            Ok(r) => {
                let pages = review_pages(&r, &f.name);
                State::Review { r: Box::new(r), file: f.name.clone(), pages, page: 0 }
            }
            Err(refusal) => Self::message(
                "Refused",
                Tone::Bad,
                rows(&[
                    ("qoima will not sign this PSBT:", Tone::Normal),
                    (&sentence(&refusal), Tone::Bad),
                    ("Nothing was signed.", Tone::Dim),
                ]),
                home,
            ),
        }
    }

    fn sign(&mut self, r: Box<Review>, file: &str) -> State {
        let Some(open) = &self.open else { return self.lock() };
        match (*r).approve().sign(&open.account) {
            Ok(signed) => {
                let bytes = signed.serialize();
                match Anim::new(registry::CRYPTO_PSBT, &registry::psbt_to_cbor(&bytes)) {
                    Ok(anim) => {
                        self.signed += 1;
                        let next = self.now.wrapping_add(FRAME_MS);
                        State::Signed { anim: Box::new(anim), psbt: bytes, out: signed_name(file), next }
                    }
                    Err(e) => Self::message(
                        "QR failed",
                        Tone::Bad,
                        text_rows(&format!("{e}"), Tone::Normal),
                        State::Home { sel: 0 },
                    ),
                }
            }
            Err(e) => Self::message(
                "Not signed",
                Tone::Bad,
                text_rows(&format!("Signing failed: {e}."), Tone::Normal),
                State::Home { sel: 0 },
            ),
        }
    }

    fn account_pages(&self) -> State {
        let Some(open) = &self.open else { return State::Home { sel: 0 } };
        let w = open.account.watch_only();
        let mut blocks = vec![vec![
            Row::pair("Network", network_name(w.network()), Tone::Normal),
            Row::pair("Fingerprint", format!("{}", w.master_fingerprint()), Tone::Normal),
            Row::pair("Path", format!("{}", w.path()), Tone::Normal),
        ]];
        let mut key = vec![Row::label("Account key (watch-only)", Tone::Dim)];
        key.extend(grouped_lines(&w.slip132(), TEXT_COLS).into_iter().map(|t| Row::text(t, Tone::Accent)));
        blocks.push(key);
        State::Account { pages: layout::paginate(with_gaps(blocks), CONTENT_HEIGHT), page: 0 }
    }

    fn account_qr(&self) -> State {
        let Some(open) = &self.open else { return State::Home { sel: 0 } };
        let cbor = registry::Account::for_account(open.account.watch_only()).to_cbor();
        match Anim::new(registry::CRYPTO_ACCOUNT, &cbor) {
            Ok(anim) => State::AccountQr { anim: Box::new(anim), next: self.now.wrapping_add(FRAME_MS) },
            Err(_) => State::Home { sel: 1 },
        }
    }

    fn vault_list(&mut self) -> State {
        let Some(open) = &self.open else { return State::Home { sel: 0 } };
        match self.dev.resume(&open.session).list() {
            Ok(items) => {
                let items: Vec<Listed> = items.into_iter().filter(|l| l.kind != Kind::Seed).collect();
                if items.is_empty() {
                    Self::message(
                        "Vault",
                        Tone::Normal,
                        rows(&[
                            ("The vault is empty.", Tone::Normal),
                            ("Adding entries on the device is not available yet.", Tone::Dim),
                        ]),
                        State::Home { sel: 2 },
                    )
                } else {
                    State::Vault { items, sel: 0 }
                }
            }
            Err(_) => State::Damaged,
        }
    }

    fn vault_entry(&mut self, id: u32) -> State {
        let Some(open) = &self.open else { return State::Home { sel: 0 } };
        match self.dev.resume(&open.session).get(id) {
            Ok(entry) => State::Entry { entry, page: 0, reveal: false },
            Err(_) => State::Damaged,
        }
    }

    /// What the screen shows now.
    pub fn view(&self) -> View {
        match &self.state {
            State::Damaged => View::new(
                "Storage damaged",
                Tone::Bad,
                Body::Rows(rows(&[
                    (
                        "The keys or the vault cannot be read. The flash may be damaged, or it was \
                         written by another device.",
                        Tone::Normal,
                    ),
                    ("B tries again. Y erases the device; the 24 words restore the coins.", Tone::Dim),
                ])),
            )
            .hint(Key::B, "Retry")
            .hint(Key::Y, "Erase"),
            State::Welcome => {
                let mut parts: Vec<(&str, Tone)> = vec![
                    ("No wallet on this device.", Tone::Normal),
                    ("Y creates a new wallet of 24 words. Write them down: they are the only backup.", Tone::Dim),
                ];
                if self.cfg.secret_in_flash {
                    parts.push((
                        "Development build: the device secret is kept in flash, not in OTP (docs/otp.md).",
                        Tone::Accent,
                    ));
                }
                View::new("qoima", Tone::Normal, Body::Rows(rows(&parts))).hint(Key::Y, "New wallet")
            }
            State::Network { sel } => menu(
                "Network",
                self.cfg.networks.iter().map(|n| String::from(network_name(*n))).collect(),
                *sel,
                &[(Key::A, "Up"), (Key::X, "Down"), (Key::B, "Back"), (Key::Y, "Choose")],
            ),
            State::Words { m, net, page } => {
                let first = page * WORDS_PER_PAGE;
                let half = WORDS_PER_PAGE / 2;
                let mut r = Vec::new();
                for i in 0..half {
                    let (a, b) = (first + i, first + half + i);
                    r.push(Row::big(format!(" {:>2} {:<9}{:>2} {}", a + 1, m.word(a), b + 1, m.word(b)), Tone::Normal));
                }
                r.push(Row::Gap);
                r.extend(text_rows(
                    &format!("Write the words down in order. Wallet for {}.", network_name(*net)),
                    Tone::Dim,
                ));
                let last = (page + 1) * WORDS_PER_PAGE >= WORDS;
                let mut v =
                    View::new(format!("Words {}-{}", first + 1, first + WORDS_PER_PAGE), Tone::Normal, Body::Rows(r))
                        .hint(Key::B, "Hold: cancel")
                        .hint(Key::Y, if last { "Done" } else { "Next" });
                if *page > 0 {
                    v = v.hint(Key::A, "Prev");
                }
                if !last {
                    v = v.hint(Key::X, "Next");
                }
                v.page = Some((*page, WORDS / WORDS_PER_PAGE));
                v
            }
            State::WordsCheck { .. } => self.hold_view(
                "Backup written?",
                Tone::Normal,
                rows(&[
                    ("Are all 24 words written down, in order? The device will not show them again.", Tone::Normal),
                    ("Anyone who has the words can take the coins.", Tone::Dim),
                ]),
                "Hold Y to continue",
                "Back",
            ),
            State::NewPin { pin, first, .. } => {
                let title = if first.is_some() { "Repeat PIN" } else { "New PIN" };
                let mut notes = text_rows(&format!("{MIN_PIN} to {MAX_PIN} digits. Hold Y when done."), Tone::Dim);
                if pin.short {
                    notes = text_rows(&format!("At least {MIN_PIN} digits."), Tone::Bad);
                }
                self.pin_view(title, pin, notes)
            }
            State::Locked { pin, failures, max } => {
                let left = max.saturating_sub(*failures);
                let notes = if pin.short {
                    text_rows(&format!("At least {MIN_UNLOCK_PIN} digits."), Tone::Bad)
                } else if *failures > 0 {
                    text_rows(
                        &format!(
                            "{left} attempt{} left before the device erases itself.",
                            if left == 1 { "" } else { "s" }
                        ),
                        if left <= 3 { Tone::Bad } else { Tone::Accent },
                    )
                } else {
                    text_rows("Hold Y when done.", Tone::Dim)
                };
                self.pin_view("Enter PIN", pin, notes)
            }
            State::Message { title, tone, rows, .. } => {
                View::new(title.as_str(), *tone, Body::Rows(rows.clone())).hint(Key::Y, "OK")
            }
            State::Home { sel } => {
                let title = match &self.open {
                    Some(o) => {
                        let w = o.account.watch_only();
                        format!("{} {}", w.master_fingerprint(), network_name(w.network()))
                    }
                    None => String::from("qoima"),
                };
                let mut v = menu(title, HOME_ITEMS.iter().map(|s| String::from(*s)).collect(), *sel, &MENU_HINTS);
                v.hints[Key::B.index()] = Some("Lock");
                v
            }
            State::Files { files, sel } => menu(
                "PSBT files",
                files.iter().map(|f| format!("{:<13}{:>8}", f.name, size_text(f.size))).collect(),
                *sel,
                &MENU_HINTS,
            ),
            State::Review { pages, page, .. } => {
                let last = *page + 1 == pages.len();
                let mut v = View::new("Sign transaction?", Tone::Normal, Body::Rows(pages[*page].clone()))
                    .hint(Key::B, "Reject")
                    .hint(Key::Y, if last { "Sign..." } else { "Next" });
                if *page > 0 {
                    v = v.hint(Key::A, "Prev");
                }
                if !last {
                    v = v.hint(Key::X, "Next");
                }
                v.page = Some((*page, pages.len()));
                v
            }
            State::Confirm { r, .. } => {
                let mut rs = vec![Row::pair("Sending", btc(r.total_external), Tone::Normal)];
                rs.push(Row::pair("Fee", btc(r.fee), Tone::Normal));
                if r.total_change > 0 {
                    rs.push(Row::pair("Change", btc(r.total_change), Tone::Good));
                }
                if r.total_self > 0 {
                    rs.push(Row::pair("To self", btc(r.total_self), Tone::Good));
                }
                if !r.warnings.is_empty() {
                    let n = r.warnings.len();
                    rs.push(Row::text(
                        format!("! {n} warning{} in the review", if n == 1 { "" } else { "s" }),
                        Tone::Bad,
                    ));
                }
                rs.push(Row::Gap);
                rs.extend(text_rows("Signing approves exactly what the review showed.", Tone::Dim));
                self.hold_view("Sign?", Tone::Accent, rs, "Hold Y to sign", "Back")
            }
            State::Signed { anim, .. } => View::new(
                "Signed",
                Tone::Good,
                Body::Qr { code: anim.code().clone(), px: anim.px(), caption: anim.caption() },
            )
            .hint(Key::B, "Done")
            .hint(Key::Y, "Save"),
            State::Account { pages, page } => {
                let mut v = View::new("Account", Tone::Normal, Body::Rows(pages[*page].clone()))
                    .hint(Key::B, "Back")
                    .hint(Key::Y, "QR");
                if pages.len() > 1 {
                    v.page = Some((*page, pages.len()));
                    v = v.hint(Key::A, "Prev").hint(Key::X, "Next");
                }
                v
            }
            State::AccountQr { anim, .. } => View::new(
                "Account",
                Tone::Normal,
                Body::Qr { code: anim.code().clone(), px: anim.px(), caption: anim.caption() },
            )
            .hint(Key::B, "Back"),
            State::Vault { items, sel } => menu(
                "Vault",
                items.iter().map(|l| truncate(&format!("{}: {}", kind_name(l.kind), l.title), 30)).collect(),
                *sel,
                &MENU_HINTS,
            ),
            State::Entry { entry, page, reveal } => {
                let pages = layout::paginate(entry_blocks(entry, *reveal), CONTENT_HEIGHT);
                let page = (*page).min(pages.len() - 1);
                let mut v = View::new(truncate(entry.title(), 20), Tone::Normal, Body::Rows(pages[page].clone()))
                    .hint(Key::B, "Back")
                    .hint(Key::Y, "Hold: show");
                if pages.len() > 1 {
                    v.page = Some((page, pages.len()));
                    v = v.hint(Key::A, "Prev").hint(Key::X, "Next");
                }
                v
            }
            State::WipeWarn => View::new(
                "Wipe device?",
                Tone::Bad,
                Body::Rows(rows(&[
                    ("This erases the keys and the vault from this device.", Tone::Normal),
                    ("Coins can be recovered only with the 24 words. Without them they are lost.", Tone::Bad),
                    ("Vault entries are not in the 24 words; they are gone for good.", Tone::Dim),
                ])),
            )
            .hint(Key::B, "Keep")
            .hint(Key::Y, "Wipe..."),
            State::WipeHold { damaged } => self.hold_view(
                "Wipe device?",
                Tone::Bad,
                rows(&[(
                    if *damaged {
                        "Hold Y for 3 seconds to erase the damaged data and start again."
                    } else {
                        "Hold Y for 3 seconds to erase everything. Let go to stop."
                    },
                    Tone::Normal,
                )]),
                "Hold Y to wipe",
                "Cancel",
            ),
            State::Busy { what, detail } => {
                View::new("qoima", Tone::Dim, Body::Busy { text: String::from(*what), detail: String::from(*detail) })
            }
        }
    }

    fn hold_view(&self, title: &str, tone: Tone, rows: Vec<Row>, label: &str, back: &'static str) -> View {
        let progress = match (self.hold, self.hold_needed()) {
            (Some(since), Some(need)) => (self.now.wrapping_sub(since) * 1000 / need).min(1000),
            _ => 0,
        };
        View::new(title, tone, Body::Hold { rows, label: String::from(label), progress })
            .hint(Key::B, back)
            .hint(Key::Y, "Hold")
    }

    fn pin_view(&self, title: &str, pin: &Pin, notes: Vec<Row>) -> View {
        View::new(title, Tone::Normal, Body::Pin { entered: pin.digits.len(), digit: pin.cur, notes })
            .hint(Key::A, "-1")
            .hint(Key::X, "+1")
            .hint(Key::B, "Delete")
            .hint(Key::Y, "Add, hold=OK")
    }
}

/// A message as a sentence: capital first letter, full stop.
fn sentence(e: &impl core::fmt::Display) -> String {
    let s = format!("{e}.");
    let mut c = s.chars();
    match c.next() {
        Some(f) => format!("{}{}", f.to_ascii_uppercase(), c.as_str()),
        None => s,
    }
}

/// Blocks with a gap after each (pages drop gaps at their edges).
fn with_gaps(mut blocks: Vec<Vec<Row>>) -> Vec<Vec<Row>> {
    for b in &mut blocks {
        b.push(Row::Gap);
    }
    blocks
}

fn size_text(size: u32) -> String {
    if size < 10 * 1024 { format!("{size} B") } else { format!("{} KiB", size / 1024) }
}

fn truncate(s: &str, n: usize) -> String {
    match s.char_indices().nth(n) {
        Some((i, _)) => format!("{}~", &s[..i.saturating_sub(1)]),
        None => String::from(s),
    }
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::BankAccount => "Bank",
        Kind::Password => "Password",
        Kind::Note => "Note",
        Kind::Seed => "Seed",
    }
}

/// The review pages: where the PSBT came from, then the core review
/// screen's lines (outputs with full addresses, totals, fee, warnings).
pub fn review_pages(r: &Review, file: &str) -> Vec<Vec<Row>> {
    let mut screen = Screen::review(r);
    for l in &mut screen.lines {
        if let Line::Field { label, value } = l
            && label == "Network"
        {
            *value = String::from(network_name(r.network));
        }
    }
    let head = vec![Row::pair("File", file, Tone::Dim)];
    layout::screen_pages(&screen, head)
}

fn secret_rows(label: &str, value: &Text, shown: String, reveal: bool) -> Vec<Row> {
    let mut out = vec![Row::label(label, Tone::Dim)];
    if value.is_empty() {
        out.push(Row::text("(none)", Tone::Dim));
    } else if reveal {
        out.extend(wrap(value.as_str(), BIG_COLS).into_iter().map(|t| Row::big(t, Tone::Accent)));
    } else {
        out.push(Row::big(shown, Tone::Dim));
    }
    out
}

fn plain_rows(label: &str, value: &Text) -> Vec<Row> {
    if value.is_empty() {
        return Vec::new();
    }
    let v = value.as_str();
    if label.len() < layout::PAIR_LABEL_COLS && v.chars().count() <= layout::PAIR_VALUE_COLS {
        return vec![Row::pair(label, v, Tone::Normal)];
    }
    let mut out = vec![Row::label(label, Tone::Dim)];
    out.extend(text_rows(v, Tone::Normal));
    out
}

/// The rows of a vault entry; secret fields are hidden unless `reveal`.
fn entry_blocks(e: &Entry, reveal: bool) -> Vec<Vec<Row>> {
    let hidden = || String::from("********");
    let mut blocks = match e {
        Entry::BankAccount { name: _, bank, number, card, notes } => vec![
            plain_rows("Bank", bank),
            secret_rows("Account number", number, hidden(), reveal),
            secret_rows("Card", card, mask_card(card.as_str()), reveal),
            plain_rows("Notes", notes),
        ],
        Entry::Password { title: _, username, password, url, notes } => vec![
            plain_rows("User", username),
            secret_rows("Password", password, hidden(), reveal),
            plain_rows("URL", url),
            plain_rows("Notes", notes),
        ],
        Entry::Note { title: _, text } => {
            let mut b = vec![Row::label("Text", Tone::Dim)];
            if reveal {
                b.extend(text_rows(text.as_str(), Tone::Accent));
            } else {
                b.push(Row::big(hidden(), Tone::Dim));
            }
            vec![b]
        }
        Entry::Seed { .. } => vec![text_rows("The wallet seed is not shown.", Tone::Dim)],
    };
    if !reveal {
        blocks.push(text_rows("Hold Y to show the hidden fields.", Tone::Dim));
    }
    blocks.retain(|b| !b.is_empty());
    with_gaps(blocks)
}
