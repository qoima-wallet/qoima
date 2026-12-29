//! The flash store under power cuts: a cut at every erase and program
//! step, with the interrupted operation left undone, done, or torn, must
//! leave the old state or the new one, and the PIN failure counter must
//! never go back.

use proptest::prelude::*;
use qoima_crypto::drbg::HmacDrbg;
use qoima_storage::device::{Device, Error, Settings, Slot, Store, StoreError};
use qoima_storage::entry::{Entry, SeedNetwork};
use qoima_storage::flash::{
    AbStore, Cut, DEV_SECRET_MAGIC, Flash, FlashStore, Health, Layout, Region, SECTOR_SIZE, SecretError, SimFlash,
    Tear, development_secret,
};
use qoima_storage::format::{self, KdfParams};
use qoima_storage::otp::{MonotonicCounter, SimOtp, Thermometer};
use qoima_storage::{Text, Unlocked};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

const DS: [u8; 32] = [0x77; 32];
const PIN: &[u8] = b"2468";
const LAYOUT: Layout = Layout::standard(0);

/// Undone, done, and eight torn variants of the interrupted operation.
fn tears() -> [Tear; 10] {
    let p = |i: u64| Tear::Partial(i.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    [Tear::Before, Tear::After, p(1), p(2), p(3), p(4), p(5), p(6), p(7), p(8)]
}

fn fast(max_failures: u32) -> Settings {
    Settings { kdf: KdfParams { m_cost: 64, t_cost: 1, lanes: 1 }, max_failures }
}

fn rng(tag: u8) -> HmacDrbg {
    HmacDrbg::new(&[tag; 32], b"flash tests", b"").unwrap()
}

fn blank() -> SimFlash {
    SimFlash::new(Layout::STANDARD_SIZE)
}

fn open(f: SimFlash) -> FlashStore<SimFlash> {
    FlashStore::open(f, &LAYOUT).expect("store opens")
}

fn tally(what: &str, n: usize) {
    eprintln!("QOIMA-POWERCUT|{what}|{n}");
}

fn payload(len: usize, tag: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31) ^ tag).collect()
}

#[test]
fn ab_store_cut_at_every_step_keeps_old_or_new() {
    let a = Region { offset: 0, sectors: 2 };
    let b = Region { offset: 2 * SECTOR_SIZE, sectors: 2 };
    let cap = a.capacity();
    let sizes = [0, 1, 199, 200, 201, 456, 4040, 4096, cap, 3, 5000];
    let mut cases = 0;
    for scrub in [false, true] {
        let mut flash = SimFlash::new(4 * SECTOR_SIZE);
        let mut old: Option<Vec<u8>> = None;
        for (i, &len) in sizes.iter().enumerate() {
            let new = payload(len, i as u8);
            // Count the steps of this write.
            let mut probe = flash.clone();
            let mut s = AbStore::open(&mut probe, 9, a, b, scrub).unwrap();
            let before = probe.steps();
            s.write(&mut probe, &new).unwrap();
            let steps = probe.steps() - before;
            for k in 0..steps {
                for tear in tears() {
                    let mut f = flash.clone();
                    let mut s = AbStore::open(&mut f, 9, a, b, scrub).unwrap();
                    f.cut(Cut { at: f.steps() + k, tear });
                    assert!(s.write(&mut f, &new).is_err() || f.is_off());
                    f.power_on();
                    let s = AbStore::open(&mut f, 9, a, b, scrub).unwrap();
                    let got = s.read_all(&mut f).unwrap();
                    assert!(
                        got == old || got.as_deref() == Some(&new[..]),
                        "scrub {scrub}, write {i}, step {k}, {tear:?}"
                    );
                    cases += 1;
                }
            }
            flash = probe;
            flash.power_on();
            old = Some(new);
        }
        let s = AbStore::open(&mut flash, 9, a, b, scrub).unwrap();
        assert_eq!(s.read_all(&mut flash).unwrap(), old);
    }
    tally("A/B store: cut at every step of 11 writes, 10 outcomes each", cases);
}

/// The logical contents of a store: counter, key blob, entries, config.
#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    counter: Option<Vec<u8>>,
    keys: Option<Vec<u8>>,
    entries: BTreeMap<u32, Vec<u8>>,
}

fn state(s: &impl Store) -> State {
    let mut entries = BTreeMap::new();
    for id in s.entry_ids().unwrap() {
        entries.insert(id, s.read(Slot::Entry(id)).unwrap().unwrap());
    }
    State { counter: s.read(Slot::Counter).unwrap(), keys: s.read(Slot::Keys).unwrap(), entries }
}

/// Counts the store writes and removes that returned `Ok`, and records
/// the state after each when asked.
struct Recording<S: Store> {
    inner: S,
    done: usize,
    states: Option<Vec<State>>,
}

impl<S: Store> Recording<S> {
    fn new(inner: S, record: bool) -> Self {
        let states = record.then(|| vec![state(&inner)]);
        Recording { inner, done: 0, states }
    }

    fn after(&mut self, r: Result<(), StoreError>) -> Result<(), StoreError> {
        if r.is_ok() {
            self.done += 1;
            if let Some(v) = &mut self.states {
                v.push(state(&self.inner));
            }
        }
        r
    }
}

impl<S: Store> Store for Recording<S> {
    fn read(&self, slot: Slot) -> Result<Option<Vec<u8>>, StoreError> {
        self.inner.read(slot)
    }
    fn write(&mut self, slot: Slot, data: &[u8]) -> Result<(), StoreError> {
        let r = self.inner.write(slot, data);
        self.after(r)
    }
    fn remove(&mut self, slot: Slot) -> Result<(), StoreError> {
        let r = self.inner.remove(slot);
        self.after(r)
    }
    fn entry_ids(&self) -> Result<Vec<u32>, StoreError> {
        self.inner.entry_ids()
    }
    fn remove_entries(&mut self) -> Result<(), StoreError> {
        let r = self.inner.remove_entries();
        self.after(r)
    }
}

fn bank(i: u8) -> Entry {
    Entry::BankAccount {
        name: Text::new(&format!("Account {i}")),
        bank: Text::new("Halyk"),
        number: Text::new("KZ86125KZT5004100100"),
        card: Text::new("4400430012345678"),
        notes: Text::new(&"n".repeat(40 * i as usize)),
    }
}

/// Everything the device does to its store, in order. Errors are
/// ignored: after a cut every flash operation fails, and the test only
/// looks at what is left in flash.
fn scenario(dev: &mut Device<Recording<FlashStore<SimFlash>>>) {
    let mut r = rng(7);
    let seed = Entry::seed(SeedNetwork::Regtest, 0, &[0x42; 16], "").unwrap();
    if let Ok(mut u) = dev.initialize(PIN, &DS, &fast(3), &mut r) {
        let _ = u.set_seed(&seed, &mut r);
        let _ = u.add(&bank(1), &mut r);
        let _ = u.add(&Entry::Note { title: Text::new("note"), text: Text::new(&"x".repeat(5000)) }, &mut r);
        let _ = u.add(&bank(2), &mut r);
    }
    let _ = dev.unlock(b"1111", &DS);
    let _ = dev.unlock(b"2222", &DS);
    if let Ok(mut u) = dev.unlock(PIN, &DS) {
        let _ = u.remove(2);
        let _ = u.change_pin(b"13579", &DS, &mut r);
    }
    let _ = dev.unlock(PIN, &DS);
    let _ = dev.unlock(b"13579", &DS).map(Unlocked::wipe);
}

fn run(flash: SimFlash, record: bool) -> (SimFlash, usize, Option<Vec<State>>) {
    let mut dev = Device::new(Recording::new(open(flash), record));
    scenario(&mut dev);
    let rec = dev.into_store();
    (rec.inner.into_flash(), rec.done, rec.states)
}

#[test]
fn device_state_after_a_cut_is_one_it_passed_through() {
    let (reference, done, states) = run(blank(), true);
    let states = states.unwrap();
    let total = reference.steps();
    assert_eq!(states.len(), done + 1);
    assert!(states.last().unwrap().keys.is_none(), "the scenario ends with a wipe");
    let mut cases = 0;
    for k in 0..total {
        for tear in tears() {
            let mut f = blank();
            f.cut(Cut { at: k, tear });
            let (mut f, done, _) = run(f, false);
            f.power_on();
            let after = state(&open(f));
            assert!(
                after == states[done] || states.get(done + 1) == Some(&after),
                "step {k} of {total}, {tear:?}: {done} writes done, state matches neither"
            );
            cases += 1;
        }
    }
    tally(
        &format!("Device scenario ({} store writes, {total} flash steps): cut at every step, 10 outcomes each", done),
        cases,
    );
}

fn counter_of(s: &impl Store) -> Option<u32> {
    s.read(Slot::Counter).unwrap().map(|b| format::parse_counter(&b).unwrap())
}

#[test]
fn failure_counter_never_goes_back() {
    let mut dev = Device::new(open(blank()));
    dev.initialize(PIN, &DS, &fast(10), &mut rng(1)).unwrap();
    let mut flash = dev.into_store().into_flash();
    flash.power_on();
    let mut cases = 0;
    let pins = [&b"0000"[..], b"1111", b"2222", PIN, b"3333", b"4444", PIN, b"5555"];
    for (attempt, pin) in pins.iter().enumerate() {
        let before = counter_of(&open(flash.clone())).unwrap();
        let mut probe = Device::new(open(flash.clone()));
        let _ = probe.unlock(pin, &DS);
        let mut probe = probe.into_store().into_flash();
        for k in 0..probe.steps() {
            for tear in tears() {
                let mut f = flash.clone();
                f.cut(Cut { at: k, tear });
                let mut d = Device::new(open(f));
                let result = d.unlock(pin, &DS).map(|_| ());
                let mut f = d.into_store().into_flash();
                f.power_on();
                let after = counter_of(&open(f)).unwrap();
                // Anything that reports a checked PIN had the attempt
                // recorded first.
                match result {
                    Err(Error::WrongPin { .. }) => assert_eq!(after, before + 1, "attempt {attempt}, step {k}"),
                    Ok(()) => assert_eq!(after, 0),
                    Err(Error::Store) => {}
                    Err(e) => panic!("unexpected {e:?}"),
                }
                let correct = *pin == PIN;
                assert!(after >= before || (correct && after == 0), "attempt {attempt}, step {k}, {tear:?}");
                assert!(after <= before + 1);
                cases += 1;
            }
        }
        probe.power_on();
        flash = probe;
    }
    tally("PIN counter: cut at every step of 8 unlock attempts, 10 outcomes each", cases);
}

#[test]
fn cut_during_the_pin_check_keeps_the_attempt() {
    // No flash operation happens while Argon2id runs, so the flash then
    // holds what it held right after the counter write. A store that
    // panics on the next write freezes exactly that moment.
    struct DieOnSecondCounterWrite(FlashStore<SimFlash>, u32);
    impl Store for DieOnSecondCounterWrite {
        fn read(&self, s: Slot) -> Result<Option<Vec<u8>>, StoreError> {
            self.0.read(s)
        }
        fn write(&mut self, s: Slot, d: &[u8]) -> Result<(), StoreError> {
            if s == Slot::Counter {
                self.1 += 1;
                assert!(self.1 < 2, "simulated power cut after the PIN check began");
            }
            self.0.write(s, d)
        }
        fn remove(&mut self, s: Slot) -> Result<(), StoreError> {
            self.0.remove(s)
        }
        fn entry_ids(&self) -> Result<Vec<u32>, StoreError> {
            self.0.entry_ids()
        }
    }
    let mut dev = Device::new(open(blank()));
    dev.initialize(PIN, &DS, &fast(10), &mut rng(1)).unwrap();
    for (n, pin) in [&b"9999"[..], PIN].iter().enumerate() {
        let mut d = Device::new(DieOnSecondCounterWrite(dev.into_store(), 0));
        let died = catch_unwind(AssertUnwindSafe(|| {
            let _ = d.unlock(pin, &DS);
        }));
        let store = d.into_store().0;
        if *pin == PIN {
            assert!(died.is_err(), "the reset after a correct PIN is the second counter write");
        }
        let flash = store.into_flash();
        let reopened = open(flash.clone());
        assert_eq!(counter_of(&reopened), Some(n as u32 + 1), "attempt {n} stays counted");
        dev = Device::new(open(flash));
    }
}

#[test]
fn old_key_blobs_do_not_stay_in_flash() {
    let mut dev = Device::new(open(blank()));
    let mut r = rng(2);
    dev.initialize(PIN, &DS, &fast(10), &mut r).unwrap().add(&bank(1), &mut r).unwrap();
    let first = dev.store().read(Slot::Keys).unwrap().unwrap();
    dev.unlock(PIN, &DS).unwrap().change_pin(b"97531", &DS, &mut r).unwrap();
    let second = dev.store().read(Slot::Keys).unwrap().unwrap();
    let flash = dev.into_store().into_flash();
    let has = |f: &SimFlash, needle: &[u8]| f.bytes().windows(needle.len()).any(|w| w == needle);
    assert!(!has(&flash, &first), "the key blob of the old PIN was erased");
    assert!(has(&flash, &second));
    let mut dev = Device::new(open(flash));
    dev.wipe().unwrap();
    let flash = dev.into_store().into_flash();
    assert!(!has(&flash, &second), "no key blob after a wipe");
    assert!(!has(&flash, b"QOIM"), "no record of any kind after a wipe");
}

#[test]
fn wipe_rewrites_the_vault_once_and_keeps_config() {
    let mut dev = Device::new(open(blank()));
    let mut r = rng(3);
    {
        let mut u = dev.initialize(PIN, &DS, &fast(10), &mut r).unwrap();
        for i in 0..20 {
            u.add(&bank(i), &mut r).unwrap();
        }
    }
    let mut store = dev.into_store();
    store.set_config(b"device config").unwrap();
    let mut flash = store.into_flash();
    flash.power_on();
    let mut dev = Device::new(open(flash));
    dev.wipe().unwrap();
    let store = dev.into_store();
    assert_eq!(store.entry_ids().unwrap(), Vec::<u32>::new());
    assert_eq!(store.config().unwrap().as_deref(), Some(&b"device config"[..]));
    let flash = store.into_flash();
    // Two vault rewrites (without the key blob, then without the
    // entries) and two counter erases: about 50 steps. Removing the 20
    // entries one by one would rewrite the vault 20 more times.
    assert!(flash.steps() < 100, "{} steps", flash.steps());
}

#[test]
fn full_vault_is_refused_and_keeps_what_it_had() {
    let mut dev = Device::new(open(blank()));
    let mut r = rng(4);
    let mut u = dev.initialize(PIN, &DS, &fast(10), &mut r).unwrap();
    let big = Entry::Note { title: Text::new("big"), text: Text::new(&"y".repeat(20_000)) };
    let mut added = 0;
    let err = loop {
        match u.add(&big, &mut r) {
            Ok(_) => added += 1,
            Err(e) => break e,
        }
    };
    assert_eq!(err, Error::Store);
    assert_eq!(added, 3, "three 20 kB notes fit in 64 KiB, a fourth does not");
    assert_eq!(u.list().unwrap().len(), 3);
    drop(u);
    let store = dev.into_store();
    assert!(store.vault_used() <= store.vault_capacity());
    let reopened = open(store.into_flash());
    assert_eq!(reopened.entry_ids().unwrap(), vec![1, 2, 3]);
}

#[test]
fn blank_flash_and_layout_checks() {
    let s = open(blank());
    assert_eq!(s.health(), [Health::Blank; 3]);
    assert!(state(&s).keys.is_none());
    // Overlapping regions, or a layout larger than the flash, are refused.
    let mut bad = LAYOUT;
    bad.config[1] = bad.counter[0];
    assert!(FlashStore::open(blank(), &bad).is_err());
    assert!(FlashStore::open(SimFlash::new(64 * 1024), &LAYOUT).is_err());
    assert_eq!(LAYOUT.span(), (0, Layout::STANDARD_SIZE));
}

#[test]
fn damaged_vault_reads_empty_and_can_be_rewritten() {
    let mut dev = Device::new(open(blank()));
    let mut r = rng(5);
    dev.initialize(PIN, &DS, &fast(10), &mut r).unwrap().add(&bank(1), &mut r).unwrap();
    let mut flash = dev.into_store().into_flash();
    // Flip a byte in the vault's copy (the other copy was scrubbed).
    let v = LAYOUT.vault;
    for r in v {
        let at = (r.offset + 100) as usize;
        flash.bytes_mut()[at] ^= 0x01;
    }
    let mut s = open(flash);
    assert_eq!(s.health()[2], Health::Unreadable);
    assert!(s.read(Slot::Keys).unwrap().is_none());
    s.write(Slot::Keys, &[1; 114]).unwrap();
    let s = open(s.into_flash());
    assert_eq!(s.health()[2], Health::Ok);
    assert_eq!(s.read(Slot::Keys).unwrap(), Some(vec![1; 114]));
}

fn cfg(cases: u32) -> ProptestConfig {
    ProptestConfig { cases, failure_persistence: None, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(cfg(256))]

    /// Random bytes anywhere in the store area: opening never panics,
    /// and after a write the store reads back what was written.
    #[test]
    fn garbage_in_flash_is_survivable(
        sectors in proptest::collection::vec((0u32..36, any::<u64>(), any::<bool>()), 1..8),
        blob in proptest::collection::vec(any::<u8>(), 1..300),
    ) {
        let mut f = blank();
        for (sector, seed, keep_header) in sectors {
            let start = (sector * SECTOR_SIZE) as usize;
            let mut s = seed | 1;
            for (k, b) in f.bytes_mut()[start..start + SECTOR_SIZE as usize].iter_mut().enumerate() {
                if keep_header && k < 8 {
                    *b = b"QOFS\x01\x03\x00\x00"[k];
                    continue;
                }
                s ^= s << 13; s ^= s >> 7; s ^= s << 17;
                *b = s as u8;
            }
        }
        let mut st = open(f);
        let _ = state(&st);
        st.write(Slot::Entry(5), &blob).unwrap();
        st.write(Slot::Counter, &format::encode_counter(3)).unwrap();
        let st = open(st.into_flash());
        prop_assert_eq!(st.read(Slot::Entry(5)).unwrap(), Some(blob));
        prop_assert_eq!(counter_of(&st), Some(3));
    }
}

#[test]
fn otp_thermometer_only_goes_up() {
    let mut t = Thermometer::new(SimOtp::new(4));
    assert_eq!(t.value().unwrap(), 0);
    assert_eq!(t.remaining().unwrap(), 96);
    for i in 1..=30 {
        assert_eq!(t.increment().unwrap(), i);
    }
    // A program operation that fails before or after setting its bit:
    // the value is the old one or one more, never less.
    let mut rows = t.into_rows();
    rows.fail_after(0, false);
    let mut t = Thermometer::new(rows);
    assert!(t.increment().is_err());
    assert_eq!(t.value().unwrap(), 30);
    let mut rows = t.into_rows();
    rows.fail_after(0, true);
    let mut t = Thermometer::new(rows);
    assert!(t.increment().is_err());
    assert_eq!(t.value().unwrap(), 31);
    for _ in 31..96 {
        t.increment().unwrap();
    }
    assert_eq!(t.remaining().unwrap(), 0);
    assert!(t.increment().is_err(), "used up");
    assert_eq!(t.value().unwrap(), 96);
}

#[test]
fn flash_trait_rejects_misaligned_operations() {
    let mut f = SimFlash::new(2 * SECTOR_SIZE);
    assert!(f.erase_sector(100).is_err());
    assert!(f.program_page(10, &[0; 256]).is_err());
    assert!(f.erase_sector(2 * SECTOR_SIZE).is_err());
    let mut b = [0u8; 4];
    assert!(f.read(2 * SECTOR_SIZE - 2, &mut b).is_err());
    f.program_page(0, &[0x0f; 256]).unwrap();
    f.program_page(0, &[0xf0; 256]).unwrap();
    f.read(0, &mut b).unwrap();
    assert_eq!(b, [0; 4], "programming only clears bits");
}

#[test]
fn development_secret_is_created_once_and_kept() {
    let mut store = open(blank());
    let (a, created) = development_secret(&mut store, &mut rng(1)).unwrap();
    assert!(created);
    assert_ne!(*a, [0; 32]);
    let flash = store.into_flash();
    let mut store = open(flash);
    let (b, created) = development_secret(&mut store, &mut rng(2)).unwrap();
    assert!(!created);
    assert_eq!(*a, *b);

    // A wipe keeps it: the configuration store is not touched.
    let mut dev = Device::new(store);
    dev.initialize(b"2468", &a, &fast(3), &mut rng(3)).unwrap();
    dev.wipe().unwrap();
    let mut store = dev.into_store();
    assert_eq!(*development_secret(&mut store, &mut rng(4)).unwrap().0, *a);
}

#[test]
fn development_secret_is_never_replaced_under_a_vault() {
    let mut store = open(blank());
    store.set_config(b"something else").unwrap();
    assert_eq!(development_secret(&mut store, &mut rng(1)).err(), Some(SecretError::Malformed));
    let mut bad = DEV_SECRET_MAGIC.to_vec();
    bad.extend_from_slice(&[1; 31]);
    store.set_config(&bad).unwrap();
    assert_eq!(development_secret(&mut store, &mut rng(1)).err(), Some(SecretError::Malformed));

    // A key blob without a secret: refuse rather than make a new one.
    let mut dev = Device::new(open(blank()));
    dev.initialize(b"2468", &[9; 32], &fast(3), &mut rng(3)).unwrap();
    let mut store = dev.into_store();
    assert_eq!(development_secret(&mut store, &mut rng(1)).err(), Some(SecretError::Missing));
}

/// The secret `development_secret` draws from `rng(tag)`.
fn expected(tag: u8) -> [u8; 32] {
    let mut out = [0; 32];
    qoima_storage::device::Rng::fill(&mut rng(tag), &mut out);
    out
}

#[test]
fn development_secret_survives_a_cut_while_it_is_created() {
    let mut steps = 0;
    for tear in tears() {
        for at in 0.. {
            let mut flash = blank();
            flash.cut(Cut { at, tear });
            let mut store = open(flash);
            let first = development_secret(&mut store, &mut rng(1));
            let mut flash = store.into_flash();
            let finished = !flash.is_off();
            flash.power_on();
            let mut store = open(flash);
            let (again, created) = development_secret(&mut store, &mut rng(2)).unwrap();
            match first {
                // Done before the cut: the same secret comes back.
                Ok((s, _)) => {
                    assert!(finished && !created);
                    assert_eq!(*s, expected(1));
                    assert_eq!(*again, expected(1));
                }
                // Cut part way: the first secret landed whole, or there
                // was none and the second boot made its own.
                Err(_) => assert!(
                    (!created && *again == expected(1)) || (created && *again == expected(2)),
                    "cut at {at} {tear:?}"
                ),
            }
            steps += 1;
            if finished {
                break;
            }
        }
    }
    tally("power cuts while the development secret is created", steps);
}
