//! The microSD card of the qoima device: PSBT files on FAT.
//!
//! [`FatCard`] implements [`qoima_ui::card::Card`] over any
//! [`BlockDevice`]: the firmware passes embedded-sdmmc's SPI `SdCard`,
//! the tests a disk image in memory with injected faults. The FAT code
//! is embedded-sdmmc; this crate adds the rules the device needs.
//!
//! - The partition table and boot sector are checked here before
//!   embedded-sdmmc sees them, so a damaged or hostile card cannot make
//!   its volume arithmetic overflow or divide by zero.
//! - Listing and reading never write to the card.
//! - Every operation opens the volume afresh and keeps nothing cached
//!   between operations, so a card swapped or pulled between two calls
//!   is seen as it is.
//! - If the card fails a single block read or write during an operation,
//!   the whole operation fails, even where embedded-sdmmc would carry on
//!   (it treats some read errors as the end of a folder).
//! - Block numbers outside the card, and more than [`MAX_BLOCK_OPS`]
//!   blocks in one operation, are refused, so a damaged file system ends
//!   in an error instead of a hang.
//! - A file larger than the limit is refused from its directory entry,
//!   before any of its data is read. A file's first cluster must be on
//!   the volume, and a read must return exactly the length in the entry.
//! - A write is read back through a new volume handle and compared; only
//!   a match is reported as success.
//!
//! The workspace builds embedded-sdmmc without overflow checks, as it
//! expects; results that wrap land outside the card and are refused.
//!
//! The card is untrusted input. What the device signs is the copy in RAM
//! that the review screens were built from, never a second read.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use core::fmt;
use core::ops::ControlFlow;

pub use embedded_sdmmc::{Block, BlockCount, BlockDevice, BlockIdx};
use embedded_sdmmc::{
    ClusterId, DirEntry, Error, Mode, RawDirectory, RawVolume, TimeSource, Timestamp, VolumeIdx, VolumeManager,
};
use qoima_ui::card::{Card, CardError, FileInfo, is_input_name};

/// Most block reads and writes one operation may make (16 MiB).
pub const MAX_BLOCK_OPS: u32 = 32 * 1024;

/// Most files [`Card::list`] returns.
pub const MAX_LISTED: usize = 64;

/// A FAT card on a block device. Only the first partition of an MBR
/// disk is used; FAT16 and FAT32 with 512-byte sectors.
pub struct FatCard<D: BlockDevice> {
    device: D,
}

type Vm<'a, D> = VolumeManager<Limited<'a, D>, NoClock>;

impl<D: BlockDevice> FatCard<D> {
    /// The card on `device`. Nothing is read until the first operation.
    pub fn new(device: D) -> Self {
        FatCard { device }
    }

    /// The block device.
    pub fn device(&self) -> &D {
        &self.device
    }

    /// The block device, mutably, for example to set the card up again
    /// after it was pulled.
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    /// Gives the block device back.
    pub fn into_inner(self) -> D {
        self.device
    }

    /// Runs `f` on a freshly opened root folder. The result is an error
    /// if the card failed or misbehaved anywhere in between. Unless
    /// `write` is set, any block write is refused.
    fn with_root<T>(
        &self,
        write: bool,
        f: impl FnOnce(&Vm<'_, D>, RawDirectory, &Layout) -> Result<T, CardError>,
    ) -> Result<T, CardError> {
        let limited = Limited::new(&self.device, write);
        let layout = check_layout(&limited)?;
        let vm = VolumeManager::new(limited, NoClock);
        let r = open_root(&vm).and_then(|(volume, root)| {
            let t = f(&vm, root, &layout)?;
            vm.close_dir(root).map_err(map)?;
            if write {
                // Closing a FAT32 volume rewrites its free-cluster hints;
                // a read-only operation leaves the card as it was.
                vm.close_volume(volume).map_err(map)?;
            }
            Ok(t)
        });
        vm.device(|d| d.verdict()).and(r)
    }

    fn read_file(&self, name: &str, max: u32) -> Result<Vec<u8>, CardError> {
        self.with_root(false, |vm, root, layout| {
            let entry = vm.find_directory_entry(root, name).map_err(map)?;
            layout.check_entry(&entry)?;
            if entry.size > max {
                return Err(CardError::TooLarge { size: entry.size });
            }
            let file = vm.open_file_in_dir(root, name, Mode::ReadOnly).map_err(map)?;
            let size = vm.file_length(file).map_err(map)?;
            if size != entry.size {
                return Err(CardError::Filesystem);
            }
            let mut data = vec![0; size as usize];
            let mut done = 0;
            while done < data.len() {
                match vm.read(file, &mut data[done..]).map_err(map)? {
                    0 => return Err(CardError::Io),
                    n => done += n,
                }
            }
            vm.close_file(file).map_err(map)?;
            Ok(data)
        })
    }
}

fn open_root<D: BlockDevice>(vm: &Vm<'_, D>) -> Result<(RawVolume, RawDirectory), CardError> {
    let volume = vm.open_raw_volume(VolumeIdx(0)).map_err(map)?;
    let root = vm.open_root_dir(volume).map_err(map)?;
    Ok((volume, root))
}

impl<D: BlockDevice> Card for FatCard<D> {
    fn list(&mut self) -> Result<Vec<FileInfo>, CardError> {
        let mut files = self.with_root(false, |vm, root, _| {
            let mut files = Vec::new();
            vm.iterate_dir(root, |e| {
                if e.attributes.is_directory() || e.attributes.is_volume() {
                    return ControlFlow::Continue(());
                }
                let mut name = String::new();
                let _ = fmt::write(&mut name, format_args!("{}", e.name));
                if name.bytes().all(|b| b.is_ascii_graphic()) && is_input_name(&name) {
                    files.push(FileInfo { name, size: e.size });
                }
                if files.len() < MAX_LISTED { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            })
            .map_err(map)?;
            Ok(files)
        })?;
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }

    fn read(&mut self, name: &str, max: u32) -> Result<Vec<u8>, CardError> {
        self.read_file(name, max)
    }

    fn write(&mut self, name: &str, data: &[u8]) -> Result<(), CardError> {
        let size = u32::try_from(data.len()).map_err(|_| CardError::Full)?;
        self.with_root(true, |vm, root, layout| {
            match vm.find_directory_entry(root, name) {
                Ok(old) => layout.check_entry(&old)?,
                Err(Error::NotFound) => {}
                Err(e) => return Err(map(e)),
            }
            let file = vm.open_file_in_dir(root, name, Mode::ReadWriteCreateOrTruncate).map_err(map)?;
            vm.write(file, data).map_err(map)?;
            vm.close_file(file).map_err(map)
        })?;
        // A new volume handle: nothing of the write is still cached.
        match self.read_file(name, size) {
            Ok(back) if back == data => Ok(()),
            Ok(_) | Err(CardError::TooLarge { .. } | CardError::NotFound) => Err(CardError::Mismatch),
            Err(e) => Err(e),
        }
    }
}

/// Maps an embedded-sdmmc error. Device errors are refined afterwards
/// by [`Limited::verdict`].
fn map<E: core::error::Error>(e: Error<E>) -> CardError {
    match e {
        Error::DeviceError(_) => CardError::Io,
        Error::NotFound | Error::FilenameError(_) => CardError::NotFound,
        Error::NotEnoughSpace => CardError::Full,
        Error::FormatError(_)
        | Error::NoSuchVolume
        | Error::BadBlockSize(_)
        | Error::BadCluster
        | Error::ConversionError
        | Error::AllocationError
        | Error::Unsupported
        | Error::OpenedDirAsFile => CardError::Filesystem,
        _ => CardError::Io,
    }
}

/// Partition types embedded-sdmmc opens: FAT16 (CHS and LBA) and FAT32.
const FAT_PARTITIONS: [u8; 5] = [0x04, 0x06, 0x0e, 0x0b, 0x0c];

fn le16(b: &[u8], at: usize) -> u32 {
    u32::from(u16::from_le_bytes([b[at], b[at + 1]]))
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// What the boot sector says about the volume.
struct Layout {
    /// Data clusters, numbered from 2.
    clusters: u32,
}

impl Layout {
    /// A directory entry must be a file whose first cluster is on the
    /// volume (or 0 for an empty file). embedded-sdmmc follows the
    /// cluster without checking and panics on some values.
    fn check_entry(&self, e: &DirEntry) -> Result<(), CardError> {
        let c = e.cluster;
        if e.attributes.is_directory() || e.attributes.is_volume() {
            return Err(CardError::NotFound);
        }
        let first = ClusterId::EMPTY + 2;
        let ok = if c == ClusterId::EMPTY { e.size == 0 } else { c >= first && c < first + self.clusters };
        if ok { Ok(()) } else { Err(CardError::Filesystem) }
    }
}

/// Checks the MBR and the boot sector of the first partition with the
/// rules of the FAT specification, in checked arithmetic. Everything
/// embedded-sdmmc later computes from them is then in range.
fn check_layout<D: BlockDevice>(dev: &Limited<'_, D>) -> Result<Layout, CardError> {
    let bad = CardError::Filesystem;
    let mut block = [Block::new()];
    dev.read(&mut block, BlockIdx(0)).map_err(|_| dev.failure())?;
    let mbr = &block[0].contents;
    let entry = &mbr[446..462];
    if le16(mbr, 510) != 0xaa55 || entry[0] & 0x7f != 0 || !FAT_PARTITIONS.contains(&entry[4]) {
        return Err(bad);
    }
    let (start, blocks) = (le32(entry, 8), le32(entry, 12));
    let end = start.checked_add(blocks).ok_or(bad)?;
    if start == 0 || blocks == 0 || end > dev.blocks().map_err(|_| dev.failure())? {
        return Err(bad);
    }

    dev.read(&mut block, BlockIdx(start)).map_err(|_| dev.failure())?;
    let b = &block[0].contents;
    let per_cluster = u32::from(b[13]);
    let reserved = le16(b, 14);
    let fats = u32::from(b[16]);
    let root_entries = le16(b, 17);
    let total = if le16(b, 19) != 0 { le16(b, 19) } else { le32(b, 32) };
    let fat_size = if le16(b, 22) != 0 { le16(b, 22) } else { le32(b, 36) };
    if le16(b, 510) != 0xaa55
        || le16(b, 11) != 512
        || !per_cluster.is_power_of_two()
        || per_cluster > 128
        || reserved == 0
        || !(1..=2).contains(&fats)
        || fat_size == 0
        || total > blocks
    {
        return Err(bad);
    }
    let root_blocks = (root_entries * 32).div_ceil(512);
    let meta = fats.checked_mul(fat_size).and_then(|f| f.checked_add(reserved + root_blocks)).ok_or(bad)?;
    let clusters = total.checked_sub(meta).ok_or(bad)? / per_cluster;
    if clusters < 4085 {
        // FAT12, which embedded-sdmmc does not read, or no room at all.
        return Err(bad);
    }
    let fat32 = clusters >= 65525;
    let entry_bytes = if fat32 { 4 } else { 2 };
    if u64::from(fat_size) * 512 < (u64::from(clusters) + 2) * entry_bytes {
        return Err(bad);
    }
    if fat32 {
        let root = le32(b, 44);
        let info = le16(b, 48);
        if root_entries != 0 || le16(b, 22) != 0 || le16(b, 42) != 0 {
            return Err(bad);
        }
        if root < 2 || root - 2 >= clusters || info == 0 || info >= reserved {
            return Err(bad);
        }
    } else if root_entries == 0 {
        return Err(bad);
    }
    Ok(Layout { clusters })
}

/// The device has no clock: files get the FAT epoch, 1980-01-01.
struct NoClock;

impl TimeSource for NoClock {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp { year_since_1970: 10, zero_indexed_month: 0, zero_indexed_day: 0, hours: 0, minutes: 0, seconds: 0 }
    }
}

/// What went wrong below embedded-sdmmc during one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// The card has not answered once: there is no card.
    Absent,
    /// A later access failed.
    Failed,
    /// A block outside the card was asked for.
    OutOfRange,
    /// The block budget ran out.
    Exhausted,
    /// A read-only operation tried to write.
    Write,
}

/// A borrowed block device that remembers the first fault, refuses
/// blocks outside the card, stops past a budget and can refuse writes.
struct Limited<'a, D> {
    inner: &'a D,
    writable: bool,
    left: Cell<u32>,
    answered: Cell<bool>,
    size: Cell<Option<u32>>,
    fault: Cell<Option<Fault>>,
}

impl<'a, D: BlockDevice> Limited<'a, D> {
    fn new(inner: &'a D, writable: bool) -> Self {
        Limited {
            inner,
            writable,
            left: Cell::new(MAX_BLOCK_OPS),
            answered: Cell::new(false),
            size: Cell::new(None),
            fault: Cell::new(None),
        }
    }

    fn device_error(&self, e: D::Error) -> LimitedError<D::Error> {
        let mut err = self.note(if self.answered.get() { Fault::Failed } else { Fault::Absent });
        err.1 = Some(e);
        err
    }

    fn note(&self, f: Fault) -> LimitedError<D::Error> {
        if self.fault.get().is_none() {
            self.fault.set(Some(f));
        }
        LimitedError(f, None)
    }

    fn failure(&self) -> CardError {
        self.verdict().err().unwrap_or(CardError::Io)
    }

    /// The error the operation has to end in, if any fault happened.
    fn verdict(&self) -> Result<(), CardError> {
        match self.fault.get() {
            None => Ok(()),
            Some(Fault::Absent) => Err(CardError::NoCard),
            Some(Fault::Failed) => Err(CardError::Io),
            Some(Fault::OutOfRange | Fault::Exhausted) => Err(CardError::Filesystem),
            Some(Fault::Write) => Err(CardError::Io),
        }
    }

    fn blocks(&self) -> Result<u32, LimitedError<D::Error>> {
        if let Some(n) = self.size.get() {
            return Ok(n);
        }
        let n = self.inner.num_blocks().map_err(|e| self.device_error(e))?;
        self.answered.set(true);
        self.size.set(Some(n.0));
        Ok(n.0)
    }

    /// Checks budget and range before an access of `n` blocks at `start`.
    fn admit(&self, start: BlockIdx, n: usize) -> Result<(), LimitedError<D::Error>> {
        let n = u32::try_from(n).map_err(|_| self.note(Fault::OutOfRange))?;
        let rest = self.left.get().checked_sub(n).ok_or_else(|| self.note(Fault::Exhausted))?;
        self.left.set(rest);
        let size = self.blocks()?;
        match start.0.checked_add(n) {
            Some(end) if end <= size => Ok(()),
            _ => Err(self.note(Fault::OutOfRange)),
        }
    }

    fn done(&self, r: Result<(), D::Error>) -> Result<(), LimitedError<D::Error>> {
        r.map_err(|e| self.device_error(e))?;
        self.answered.set(true);
        Ok(())
    }
}

/// A fault, with the device's own error when there is one.
#[derive(Debug)]
struct LimitedError<E>(Fault, Option<E>);

impl<E: fmt::Display> fmt::Display for LimitedError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.1 {
            Some(e) => e.fmt(f),
            None => write!(f, "{:?}", self.0),
        }
    }
}

impl<E: core::error::Error> core::error::Error for LimitedError<E> {}

impl<D: BlockDevice> BlockDevice for Limited<'_, D> {
    type Error = LimitedError<D::Error>;

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Self::Error> {
        self.admit(start, blocks.len())?;
        self.done(self.inner.read(blocks, start))
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Self::Error> {
        if !self.writable {
            return Err(self.note(Fault::Write));
        }
        self.admit(start, blocks.len())?;
        self.done(self.inner.write(blocks, start))
    }

    fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
        self.blocks().map(BlockCount)
    }
}
