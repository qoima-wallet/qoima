//! `FatCard` against FAT images in memory: FAT16 and FAT32 behind an MBR,
//! formatted and checked with an independent FAT implementation (fatfs),
//! with a block device that can be missing, pulled after any block
//! write, tear a block, lose acknowledged writes or stop answering reads.

#[path = "../../qoima-ui/tests/common/mod.rs"]
mod common;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fmt;
use std::io::{Cursor, Read, Write};

use qoima_sd::{Block, BlockCount, BlockDevice, BlockIdx, FatCard, MAX_LISTED};
use qoima_ui::card::{Card, CardError, FileInfo, MAX_PSBT_FILE};

const SECTOR: usize = 512;
/// Where the partition starts, as on a card formatted by a PC.
const START: usize = 2048;

/// The card no longer answers.
#[derive(Debug)]
struct Gone;

impl fmt::Display for Gone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("card gone")
    }
}

impl std::error::Error for Gone {}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    None,
    /// No card: nothing answers.
    Absent,
    /// Pulled after this many block writes.
    PullAfter(usize),
    /// Block write number n+1 lands half, then the card is gone.
    TearAfter(usize),
    /// Writes after the first n are acknowledged but never land.
    LoseAfter(usize),
    /// Reads after the first n fail.
    ReadsFailAfter(usize),
}

/// A disk image with faults. Counts blocks and remembers which blocks
/// were written, so a test can undo them.
struct Disk {
    data: RefCell<Vec<u8>>,
    fault: Cell<Fault>,
    gone: Cell<bool>,
    reads: Cell<usize>,
    writes: Cell<usize>,
    dirty: RefCell<BTreeSet<usize>>,
    /// Blocks read that are entirely this byte (see `huge_file`).
    marker: Cell<Option<u8>>,
    marker_reads: Cell<usize>,
}

impl Disk {
    fn new(data: Vec<u8>) -> Disk {
        Disk {
            data: RefCell::new(data),
            fault: Cell::new(Fault::None),
            gone: Cell::new(false),
            reads: Cell::new(0),
            writes: Cell::new(0),
            dirty: RefCell::new(BTreeSet::new()),
            marker: Cell::new(None),
            marker_reads: Cell::new(0),
        }
    }

    fn with_fault(data: Vec<u8>, fault: Fault) -> Disk {
        let d = Disk::new(data);
        d.fault.set(fault);
        d
    }

    /// The card is back, as it was left.
    fn reinsert(&self) {
        self.fault.set(Fault::None);
        self.gone.set(false);
    }

    fn image(&self) -> Vec<u8> {
        self.data.borrow().clone()
    }

    /// Copies the written blocks back from `base`.
    fn undo(&self, base: &[u8]) {
        let mut data = self.data.borrow_mut();
        for &b in self.dirty.borrow().iter() {
            data[b * SECTOR..(b + 1) * SECTOR].copy_from_slice(&base[b * SECTOR..(b + 1) * SECTOR]);
        }
        self.dirty.borrow_mut().clear();
    }

    fn absent(&self) -> bool {
        self.gone.get() || self.fault.get() == Fault::Absent
    }
}

impl BlockDevice for Disk {
    type Error = Gone;

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Gone> {
        for (i, b) in blocks.iter_mut().enumerate() {
            if self.absent() {
                return Err(Gone);
            }
            if let Fault::ReadsFailAfter(n) = self.fault.get()
                && self.reads.get() >= n
            {
                return Err(Gone);
            }
            let at = (start.0 as usize + i) * SECTOR;
            let data = self.data.borrow();
            let src = data.get(at..at + SECTOR).ok_or(Gone)?;
            b.contents.copy_from_slice(src);
            self.reads.set(self.reads.get() + 1);
            if let Some(m) = self.marker.get()
                && src.iter().all(|&x| x == m)
            {
                self.marker_reads.set(self.marker_reads.get() + 1);
            }
        }
        Ok(())
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Gone> {
        for (i, b) in blocks.iter().enumerate() {
            if self.absent() {
                return Err(Gone);
            }
            let idx = start.0 as usize + i;
            let at = idx * SECTOR;
            let n = self.writes.get();
            let mut data = self.data.borrow_mut();
            let dst = data.get_mut(at..at + SECTOR).ok_or(Gone)?;
            match self.fault.get() {
                Fault::PullAfter(k) if n >= k => {
                    self.gone.set(true);
                    return Err(Gone);
                }
                Fault::TearAfter(k) if n == k => {
                    dst[..SECTOR / 2].copy_from_slice(&b.contents[..SECTOR / 2]);
                    self.dirty.borrow_mut().insert(idx);
                    self.gone.set(true);
                    return Err(Gone);
                }
                Fault::LoseAfter(k) if n >= k => {}
                _ => {
                    dst.copy_from_slice(&b.contents);
                    self.dirty.borrow_mut().insert(idx);
                }
            }
            self.writes.set(n + 1);
        }
        Ok(())
    }

    fn num_blocks(&self) -> Result<BlockCount, Gone> {
        if self.absent() {
            return Err(Gone);
        }
        Ok(BlockCount((self.data.borrow().len() / SECTOR) as u32))
    }
}

type Fat = fatfs::FatType;

/// A disk with an MBR and one FAT partition of `mib` MiB holding `files`.
/// Names that are not 8.3 get a long name and a generated short name.
fn image(fat: Fat, mib: usize, files: &[(&str, &[u8])]) -> Vec<u8> {
    let part = mib << 20;
    let mut disk = vec![0u8; START * SECTOR + part];
    let opts = fatfs::FormatVolumeOptions::new().fat_type(fat).bytes_per_cluster(512).volume_label(*b"QOIMA TEST ");
    fatfs::format_volume(Cursor::new(&mut disk[START * SECTOR..]), opts).unwrap();
    let kind = match fat {
        Fat::Fat12 => 0x01,
        Fat::Fat16 => 0x06,
        Fat::Fat32 => 0x0c,
    };
    mbr(&mut disk, kind, START as u32, (part / SECTOR) as u32);
    {
        let fs = fatfs::FileSystem::new(Cursor::new(&mut disk[START * SECTOR..]), fatfs::FsOptions::new()).unwrap();
        for (name, data) in files {
            if let Some(dir) = name.strip_suffix('/') {
                fs.root_dir().create_dir(dir).unwrap();
            } else {
                fs.root_dir().create_file(name).unwrap().write_all(data).unwrap();
            }
        }
        fs.unmount().unwrap();
    }
    disk
}

fn mbr(disk: &mut [u8], kind: u8, start: u32, blocks: u32) {
    let e = &mut disk[446..462];
    e.fill(0);
    e[4] = kind;
    e[8..12].copy_from_slice(&start.to_le_bytes());
    e[12..16].copy_from_slice(&blocks.to_le_bytes());
    disk[510] = 0x55;
    disk[511] = 0xaa;
}

/// A file as fatfs reads it, by its short name.
fn fatfs_read(disk: &[u8], short: &str) -> Option<Vec<u8>> {
    let mut disk = disk.to_vec();
    let fs = fatfs::FileSystem::new(Cursor::new(&mut disk[START * SECTOR..]), fatfs::FsOptions::new()).ok()?;
    let entry = fs.root_dir().iter().filter_map(Result::ok).find(|e| e.short_file_name() == short)?;
    let mut out = Vec::new();
    entry.to_file().read_to_end(&mut out).ok()?;
    Some(out)
}

/// The boot sector fields the tests need.
struct Bpb {
    sector: usize,
    per_cluster: usize,
    reserved: usize,
    fats: usize,
    fat_sectors: usize,
    root_cluster: u32,
}

fn bpb(disk: &[u8]) -> Bpb {
    let b = &disk[START * SECTOR..];
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let fat16 = u16_at(22);
    Bpb {
        sector: u16_at(11),
        per_cluster: b[13] as usize,
        reserved: u16_at(14),
        fats: b[16] as usize,
        fat_sectors: if fat16 != 0 { fat16 } else { u32_at(36) as usize },
        root_cluster: u32_at(44),
    }
}

/// Sets a FAT32 entry in every FAT copy.
fn set_fat32(disk: &mut [u8], cluster: u32, value: u32) {
    let p = bpb(disk);
    for f in 0..p.fats {
        let at = (START + p.reserved + f * p.fat_sectors) * p.sector + cluster as usize * 4;
        disk[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
}

fn fat32_entry(disk: &[u8], cluster: u32) -> u32 {
    let p = bpb(disk);
    let at = (START + p.reserved) * p.sector + cluster as usize * 4;
    u32::from_le_bytes(disk[at..at + 4].try_into().unwrap()) & 0x0fff_ffff
}

fn names(files: &[FileInfo]) -> Vec<&str> {
    files.iter().map(|f| f.name.as_str()).collect()
}

/// Deterministic bytes.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn tally(source: &str, n: usize) {
    println!("QOIMA-TALLY|SD card|{source}|{n}");
}

fn input() -> Vec<u8> {
    XorShift(1).bytes(1_000)
}

fn signed() -> Vec<u8> {
    XorShift(2).bytes(3_000)
}

#[test]
fn lists_reads_and_writes_on_fat16_and_fat32() {
    for (fat, mib) in [(Fat::Fat16, 4), (Fat::Fat32, 34)] {
        let a = input();
        let b = XorShift(3).bytes(700);
        let disk = image(
            fat,
            mib,
            &[
                ("PAY.PSB", &a),
                ("payment.psbt", &b),
                ("NOTES.TXT", b"not a psbt"),
                ("OLD-S.PSB", b"an earlier output"),
                ("SUB.PSB/", b""),
            ],
        );
        let mut card = FatCard::new(Disk::new(disk));
        let files = card.list().unwrap();
        assert_eq!(names(&files), ["PAY.PSB", "PAYMEN~1.PSB"], "{fat:?}");
        assert_eq!(files[0].size, 1_000);
        assert_eq!(files[1].size, 700);
        assert_eq!(card.read("PAY.PSB", MAX_PSBT_FILE).unwrap(), a);
        assert_eq!(card.read("PAYMEN~1.PSB", MAX_PSBT_FILE).unwrap(), b);
        assert_eq!(card.read("pay.psb", MAX_PSBT_FILE).unwrap(), a, "names are not case sensitive");

        // The output, then a shorter one over it.
        let s = signed();
        card.write("PAY-S.PSB", &s).unwrap();
        assert_eq!(fatfs_read(&card.device().image(), "PAY-S.PSB").unwrap(), s);
        card.write("PAY-S.PSB", &s[..200]).unwrap();
        assert_eq!(fatfs_read(&card.device().image(), "PAY-S.PSB").unwrap(), &s[..200]);
        assert_eq!(names(&card.list().unwrap()), ["PAY.PSB", "PAYMEN~1.PSB"]);
        assert_eq!(fatfs_read(&card.device().image(), "PAY.PSB").unwrap(), a);
    }
}

#[test]
fn listing_and_reading_never_write() {
    for (fat, mib) in [(Fat::Fat16, 4), (Fat::Fat32, 34)] {
        let mut card = FatCard::new(Disk::new(image(fat, mib, &[("PAY.PSB", &input())])));
        card.list().unwrap();
        card.read("PAY.PSB", MAX_PSBT_FILE).unwrap();
        assert_eq!(card.read("NOPE.PSB", MAX_PSBT_FILE), Err(CardError::NotFound));
        assert_eq!(card.device().writes.get(), 0, "{fat:?}");
    }
}

/// The directory entry of `short` in the FAT32 root folder.
fn root_entry(disk: &[u8], short: &[u8; 11]) -> usize {
    let p = bpb(disk);
    let first_data = START + p.reserved + p.fats * p.fat_sectors;
    let at = (first_data + (p.root_cluster as usize - 2) * p.per_cluster) * SECTOR;
    (0..p.per_cluster * SECTOR / 32).map(|i| at + i * 32).find(|&e| &disk[e..e + 11] == short).unwrap()
}

#[test]
fn a_file_starting_outside_the_volume_is_refused() {
    let data = input();
    let base = image(Fat::Fat32, 34, &[("PAY.PSB", &data), ("PAY-S.PSB", b"older output")]);
    for (entry, cluster) in [
        (b"PAY     PSB", 0xffff_fff0u32),
        (b"PAY     PSB", 1),
        (b"PAY     PSB", 0x0100_0000),
        (b"PAY-S   PSB", 0xffff_fff0),
    ] {
        let mut disk = base.clone();
        let e = root_entry(&disk, entry);
        disk[e + 20..e + 22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        disk[e + 26..e + 28].copy_from_slice(&(cluster as u16).to_le_bytes());
        let mut card = FatCard::new(Disk::new(disk));
        if entry == b"PAY     PSB" {
            assert_eq!(card.read("PAY.PSB", MAX_PSBT_FILE), Err(CardError::Filesystem), "{cluster:#x}");
        } else {
            assert_eq!(card.write("PAY-S.PSB", &signed()), Err(CardError::Filesystem), "{cluster:#x}");
            assert_eq!(card.read("PAY.PSB", MAX_PSBT_FILE).unwrap(), data);
        }
    }
}

#[test]
fn listing_is_bounded() {
    let files: Vec<(String, Vec<u8>)> = (0..MAX_LISTED + 10).map(|i| (format!("F{i:03}.PSB"), vec![1])).collect();
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
    let mut card = FatCard::new(Disk::new(image(Fat::Fat32, 34, &refs)));
    assert_eq!(card.list().unwrap().len(), MAX_LISTED);
}

#[test]
fn missing_files_and_bad_names_are_not_found() {
    let mut card = FatCard::new(Disk::new(image(Fat::Fat16, 4, &[("PAY.PSB", &input())])));
    assert_eq!(card.read("NOPE.PSB", MAX_PSBT_FILE), Err(CardError::NotFound));
    for bad in ["two words.psb", "a*b.psb", "WAYTOOLONGNAME.PSB", "X.PSBT"] {
        assert_eq!(card.read(bad, MAX_PSBT_FILE), Err(CardError::NotFound), "{bad}");
    }
    let empty = image(Fat::Fat16, 4, &[]);
    assert_eq!(FatCard::new(Disk::new(empty)).list(), Ok(vec![]));
}

#[test]
fn huge_file_is_refused_before_its_data_is_read() {
    let marker = 0xa5;
    let big = vec![marker; 200 * 1024];
    let limit = vec![marker; MAX_PSBT_FILE as usize];
    let over = vec![marker; MAX_PSBT_FILE as usize + 1];
    for fat in [(Fat::Fat16, 4), (Fat::Fat32, 34)] {
        let disk = image(fat.0, fat.1, &[("BIG.PSB", &big), ("LIMIT.PSB", &limit), ("OVER.PSB", &over)]);
        let mut card = FatCard::new(Disk::new(disk));
        card.device().marker.set(Some(marker));
        assert_eq!(card.read("BIG.PSB", MAX_PSBT_FILE), Err(CardError::TooLarge { size: 200 * 1024 }));
        assert_eq!(card.read("OVER.PSB", MAX_PSBT_FILE), Err(CardError::TooLarge { size: MAX_PSBT_FILE + 1 }));
        assert_eq!(card.device().marker_reads.get(), 0, "no data block was read");
        assert_eq!(card.read("LIMIT.PSB", MAX_PSBT_FILE).unwrap(), limit);
        assert_eq!(card.device().marker_reads.get(), MAX_PSBT_FILE as usize / SECTOR);
    }
}

#[test]
fn no_card() {
    let mut card = FatCard::new(Disk::with_fault(image(Fat::Fat16, 4, &[]), Fault::Absent));
    assert_eq!(card.list(), Err(CardError::NoCard));
    assert_eq!(card.read("PAY.PSB", MAX_PSBT_FILE), Err(CardError::NoCard));
    assert_eq!(card.write("PAY-S.PSB", b"x"), Err(CardError::NoCard));
}

#[test]
fn damaged_and_unsupported_cards_are_refused() {
    let good = image(Fat::Fat16, 4, &[("PAY.PSB", &input())]);
    let boot = START * SECTOR;
    let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
    cases.push(("all zero", vec![0; good.len()]));
    cases.push(("all 0xff", vec![0xff; good.len()]));
    let mut d = good.clone();
    d[510] = 0;
    cases.push(("no MBR signature", d));
    let mut d = good.clone();
    d[446 + 4] = 0x07;
    cases.push(("NTFS partition type", d));
    let mut d = good.clone();
    d[446] = 0x12;
    cases.push(("bad partition status", d));
    let mut d = good.clone();
    d[boot..boot + SECTOR].fill(0);
    cases.push(("boot sector zeroed", d));
    let mut d = good.clone();
    d[boot..boot + 510].copy_from_slice(&XorShift(9).bytes(510));
    cases.push(("boot sector random", d));
    let mut d = good.clone();
    d[boot + 11..boot + 13].copy_from_slice(&4096u16.to_le_bytes());
    cases.push(("4096-byte sectors", d));
    let mut d = good.clone();
    d[boot + 13] = 0;
    cases.push(("zero sectors per cluster", d));
    let mut d = good.clone();
    d[boot + 16] = 0;
    cases.push(("no FAT copies", d));
    // A FAT volume with no partition table, as some tools format cards.
    cases.push(("no partition table", good[boot..].to_vec()));
    cases.push(("FAT12", image(Fat::Fat12, 1, &[("PAY.PSB", &input())])));
    let mut d = image(Fat::Fat12, 1, &[("PAY.PSB", &input())]);
    d[446 + 4] = 0x06;
    cases.push(("FAT12 marked as FAT16", d));
    let mut d = good.clone();
    let blocks = (good.len() / SECTOR) as u32;
    d[446 + 8..446 + 12].copy_from_slice(&(blocks + 10).to_le_bytes());
    cases.push(("partition past the end", d));

    let mut refused = 0;
    for (what, disk) in cases {
        let mut card = FatCard::new(Disk::new(disk));
        let listed = card.list();
        assert!(matches!(listed, Err(CardError::Filesystem | CardError::NoCard | CardError::Io)), "{what}: {listed:?}");
        assert!(card.read("PAY.PSB", MAX_PSBT_FILE).is_err(), "{what}");
        assert!(card.write("PAY-S.PSB", &signed()).is_err(), "{what}");
        refused += 1;
    }
    tally("damaged or unsupported card layouts refused", refused);
}

#[test]
fn a_loop_in_the_fat_ends_in_an_error() {
    // Enough files that the FAT32 root folder fills several clusters;
    // the last full cluster then points back to the first, so no end
    // marker is ever reached.
    let files: Vec<(String, Vec<u8>)> = (0..48).map(|i| (format!("F{i:03}.TXT"), vec![1])).collect();
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
    let mut disk = image(Fat::Fat32, 34, &refs);
    let p = bpb(&disk);
    let first_data = START + p.reserved + p.fats * p.fat_sectors;
    let root = p.root_cluster;
    let full = |disk: &[u8], c: u32| {
        let at = (first_data + (c as usize - 2) * p.per_cluster) * SECTOR;
        (0..p.per_cluster * SECTOR / 32).all(|i| disk[at + i * 32] != 0)
    };
    let mut last = root;
    while full(&disk, last) && fat32_entry(&disk, last) < 0x0fff_fff8 && full(&disk, fat32_entry(&disk, last)) {
        last = fat32_entry(&disk, last);
    }
    assert!(full(&disk, last) && last != root, "the root folder fills several clusters");
    set_fat32(&mut disk, last, root);
    let mut card = FatCard::new(Disk::new(disk.clone()));
    assert_eq!(card.list(), Err(CardError::Filesystem));
    assert!(card.write("PAY-S.PSB", &signed()).is_err());

    // A file whose chain loops: reading stops at the length in its entry.
    let data = XorShift(4).bytes(4 * SECTOR);
    let mut disk = image(Fat::Fat32, 34, &[("LOOP.PSB", &data)]);
    let p = bpb(&disk);
    assert_eq!(p.per_cluster, 1);
    let mut c = p.root_cluster + 1;
    while fat32_entry(&disk, c) == 0 {
        c += 1;
    }
    let first = c;
    let mut last = first;
    while fat32_entry(&disk, last) < 0x0fff_fff8 {
        last = fat32_entry(&disk, last);
    }
    set_fat32(&mut disk, last, first);
    let mut card = FatCard::new(Disk::new(disk));
    let back = card.read("LOOP.PSB", MAX_PSBT_FILE).unwrap();
    assert_eq!(back.len(), data.len());
}

/// Runs per file system type; `QOIMA_SD_DAMAGE_RUNS` raises it for
/// longer runs.
fn damage_runs() -> usize {
    std::env::var("QOIMA_SD_DAMAGE_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(1_500)
}

#[test]
fn random_damage_never_panics_or_hangs() {
    let s = signed();
    let mut runs = 0;
    for (fat, mib) in [(Fat::Fat16, 4), (Fat::Fat32, 34)] {
        let base = image(fat, mib, &[("PAY.PSB", &input()), ("payment.psbt", &input()), ("B.PSB", &[0; 5000])]);
        let p = bpb(&base);
        let boot = START * SECTOR;
        let fat1 = (START + p.reserved) * SECTOR;
        let fat2 = fat1 + p.fat_sectors * SECTOR;
        let first_data = START + p.reserved + p.fats * p.fat_sectors;
        let root = match fat {
            Fat::Fat32 => (first_data + (p.root_cluster as usize - 2) * p.per_cluster) * SECTOR,
            _ => first_data * SECTOR,
        };
        let disk = Disk::new(base.clone());
        let mut card = FatCard::new(disk);
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15 ^ mib as u64);
        for _ in 0..damage_runs() {
            let mut touched = Vec::new();
            for _ in 0..1 + rng.below(4) {
                // The bytes that matter: partition entry, boot sector
                // fields, FSInfo, the start of both FATs, the first
                // folder entries.
                let at = match rng.below(8) {
                    0 => 446 + rng.below(16),
                    1 => boot + 11 + rng.below(38),
                    2 => boot + SECTOR + 484 + rng.below(28),
                    3 | 4 => fat1 + rng.below(256),
                    5 => fat2 + rng.below(256),
                    _ => root + rng.below(8 * 32),
                };
                let value = match rng.below(4) {
                    0 => [0x00, 0x01, 0xff, 0xf7, 0x0f, 0x80][rng.below(6)],
                    _ => rng.next() as u8,
                };
                touched.push(at);
                card.device().data.borrow_mut()[at] = value;
            }
            if let Ok(files) = card.list() {
                for f in files {
                    let _ = card.read(&f.name, MAX_PSBT_FILE);
                }
            }
            let _ = card.read("PAY.PSB", MAX_PSBT_FILE);
            if card.write("PAY-S.PSB", &s).is_ok() {
                assert_eq!(card.read("PAY-S.PSB", MAX_PSBT_FILE).as_deref(), Ok(s.as_slice()));
            }
            card.device().undo(&base);
            let mut data = card.device().data.borrow_mut();
            for at in touched {
                data[at] = base[at];
            }
            runs += 1;
        }
        assert_eq!(*card.device().data.borrow(), base);
    }
    tally("randomly damaged images, no panic or hang", runs);
}

/// Writes `PAY-S.PSB` with the card failing at every step, then checks the
/// card after putting it back. Returns the cases run.
fn cut_every_write(fat: Fat, mib: usize, fault: fn(usize) -> Fault, old_output: bool) -> usize {
    let a = input();
    let s = signed();
    let mut files: Vec<(&str, &[u8])> = vec![("PAY.PSB", &a), ("OTHER.PSB", &a[..300])];
    if old_output {
        files.push(("PAY-S.PSB", b"an older, shorter output"));
    }
    let base = image(fat, mib, &files);

    let mut clean = FatCard::new(Disk::new(base.clone()));
    let listed = clean.list().unwrap();
    assert_eq!(clean.device().writes.get(), 0);
    clean.write("PAY-S.PSB", &s).unwrap();
    let total = clean.device().writes.get();
    assert!(total > 6, "{total} block writes");

    let mut cases = 0;
    for n in 0..=total {
        let what = format!("{fat:?} {:?} old output {old_output}", fault(n));
        let mut card = FatCard::new(Disk::with_fault(base.clone(), fault(n)));
        let result = card.write("PAY-S.PSB", &s);
        if n < total && !matches!(fault(n), Fault::LoseAfter(_)) {
            assert!(result.is_err(), "{what}: a cut write reported success");
        }
        card.device().reinsert();
        let image = card.device().image();
        if result.is_ok() {
            assert_eq!(fatfs_read(&image, "PAY-S.PSB").as_deref(), Some(s.as_slice()), "{what}");
        }
        // The input and the other file are untouched, and outputs are
        // never offered as input.
        assert_eq!(fatfs_read(&image, "PAY.PSB").as_deref(), Some(a.as_slice()), "{what}");
        assert_eq!(card.read("PAY.PSB", MAX_PSBT_FILE).as_deref(), Ok(a.as_slice()), "{what}");
        assert_eq!(card.read("OTHER.PSB", MAX_PSBT_FILE).as_deref(), Ok(&a[..300]), "{what}");
        assert_eq!(card.list().as_deref(), Ok(listed.as_slice()), "{what}");
        // Saving again with the card back works.
        card.write("PAY-S.PSB", &s).unwrap_or_else(|e| panic!("{what}: retry failed: {e:?}"));
        assert_eq!(fatfs_read(&card.device().image(), "PAY-S.PSB").as_deref(), Some(s.as_slice()), "{what}");
        cases += 1;
    }
    cases
}

#[test]
fn a_card_pulled_at_any_block_write_never_reports_success() {
    let mut cases = 0;
    for (fat, mib) in [(Fat::Fat16, 4), (Fat::Fat32, 34)] {
        for old in [false, true] {
            cases += cut_every_write(fat, mib, Fault::PullAfter, old);
            cases += cut_every_write(fat, mib, Fault::TearAfter, old);
        }
    }
    tally("card pulled or block torn at each block write of a save", cases);
}

#[test]
fn lost_writes_are_caught_by_the_read_back() {
    let mut cases = 0;
    for (fat, mib) in [(Fat::Fat16, 4), (Fat::Fat32, 34)] {
        for old in [false, true] {
            cases += cut_every_write(fat, mib, Fault::LoseAfter, old);
        }
    }
    tally("acknowledged writes lost from each block on", cases);
}

#[test]
fn a_read_that_fails_part_way_returns_nothing() {
    let data = XorShift(5).bytes(20_000);
    let mut cases = 0;
    for (fat, mib) in [(Fat::Fat16, 4), (Fat::Fat32, 34)] {
        let base = image(fat, mib, &[("PAY.PSB", &data)]);
        let mut clean = FatCard::new(Disk::new(base.clone()));
        assert_eq!(clean.read("PAY.PSB", MAX_PSBT_FILE).unwrap(), data);
        let total = clean.device().reads.get();
        for n in 0..total {
            let mut card = FatCard::new(Disk::with_fault(base.clone(), Fault::ReadsFailAfter(n)));
            let r = card.read("PAY.PSB", MAX_PSBT_FILE);
            assert!(matches!(r, Err(CardError::NoCard | CardError::Io)), "{fat:?} after {n} reads: {r:?}");
            cases += 1;
        }
    }
    tally("card failing at each block read of a file", cases);
}

mod flow {
    use super::common::*;
    use super::*;
    use qoima_core::review;
    use qoima_ui::input::Key;

    const HOLD: u32 = qoima_ui::app::HOLD_SIGN_MS;

    fn direct_sign(p: &qoima_core::psbt::Psbt) -> Vec<u8> {
        let a = account();
        let r = review::review(p.clone(), a.watch_only()).unwrap();
        r.approve().sign(&a).unwrap().serialize()
    }

    fn to_review<C: Card>(d: &mut qoima_ui::drive::Driver<qoima_storage::device::MemStore, C, Zeros>) {
        unlock(d);
        home_open(d, 0);
        assert_eq!(d.title(), "PSBT files", "{}", d.text());
        d.click(Key::Y);
        d.wait(20);
        assert_eq!(d.title(), "Sign transaction?", "{}", d.text());
    }

    fn to_signed<C: Card>(d: &mut qoima_ui::drive::Driver<qoima_storage::device::MemStore, C, Zeros>) {
        let mut pages = 0;
        while d.title() == "Sign transaction?" {
            d.click(Key::Y);
            pages += 1;
            assert!(pages < 20);
        }
        assert_eq!(d.title(), "Sign?", "{}", d.text());
        d.press(Key::Y, HOLD + 100);
        d.wait(20);
        assert_eq!(d.title(), "Signed", "{}", d.text());
    }

    #[test]
    fn sign_and_save_on_a_fat_card() {
        let p = payment(account().watch_only());
        let disk = image(Fat::Fat32, 34, &[("payment.psbt", &p.serialize())]);
        let mut d = prepared_with(FatCard::new(Disk::new(disk)), &[]);
        to_review(&mut d);
        assert!(d.text().contains("PAYMEN~1.PSB"), "{}", d.text());
        to_signed(&mut d);
        let signed = direct_sign(&p);
        assert_eq!(d.app.signed_psbt(), Some(signed.as_slice()));
        d.click(Key::Y);
        d.wait(20);
        assert_eq!(d.title(), "Saved", "{}", d.text());
        let image = d.app.card().device().image();
        assert_eq!(fatfs_read(&image, "PAYMEN-S.PSB"), Some(signed));
        assert_eq!(fatfs_read(&image, "PAYMEN~1.PSB"), Some(p.serialize()));
    }

    #[test]
    fn what_is_signed_is_what_was_shown_even_if_the_card_changes() {
        let w = account();
        let shown = payment(w.watch_only());
        let other = busy_payment(w.watch_only());
        let disk = image(Fat::Fat16, 4, &[("PAY.PSB", &shown.serialize())]);
        let mut d = prepared_with(FatCard::new(Disk::new(disk)), &[]);
        to_review(&mut d);
        // The file is replaced on the card while the review is on screen.
        {
            let dev = d.app.card().device();
            let mut data = dev.data.borrow_mut();
            let fs = fatfs::FileSystem::new(Cursor::new(&mut data[START * SECTOR..]), fatfs::FsOptions::new()).unwrap();
            let mut f = fs.root_dir().create_file("PAY.PSB").unwrap();
            f.truncate().unwrap();
            f.write_all(&other.serialize()).unwrap();
            drop(f);
            fs.unmount().unwrap();
        }
        to_signed(&mut d);
        assert_eq!(d.app.signed_psbt(), Some(direct_sign(&shown).as_slice()));
    }

    #[test]
    fn a_card_pulled_during_save_keeps_the_qr_and_saves_again() {
        let p = payment(account().watch_only());
        let disk = image(Fat::Fat16, 4, &[("PAY.PSB", &p.serialize())]);
        let mut d = prepared_with(FatCard::new(Disk::new(disk)), &[]);
        to_review(&mut d);
        to_signed(&mut d);
        let writes = d.app.card().device().writes.get();
        d.app.card().device().fault.set(Fault::PullAfter(writes + 3));
        d.click(Key::Y);
        d.wait(20);
        assert_eq!(d.title(), "Not saved", "{}", d.text());
        d.click(Key::Y);
        assert_eq!(d.title(), "Signed");
        d.app.card().device().reinsert();
        d.click(Key::Y);
        d.wait(20);
        assert_eq!(d.title(), "Saved", "{}", d.text());
        assert_eq!(fatfs_read(&d.app.card().device().image(), "PAY-S.PSB"), Some(direct_sign(&p)));
    }

    #[test]
    fn an_unreadable_card_signs_nothing() {
        let p = payment(account().watch_only());
        let disk = image(Fat::Fat16, 4, &[("PAY.PSB", &p.serialize())]);
        let mut d = prepared_with(FatCard::new(Disk::new(disk)), &[]);
        unlock(&mut d);
        home_open(&mut d, 0);
        assert_eq!(d.title(), "PSBT files");
        let reads = d.app.card().device().reads.get();
        d.app.card().device().fault.set(Fault::ReadsFailAfter(reads + 4));
        d.click(Key::Y);
        d.wait(20);
        assert_eq!(d.title(), "Card error", "{}", d.text());
        assert!(d.text().contains("Nothing was signed."), "{}", d.text());
        assert_eq!(d.app.signed_count(), 0);
    }
}
