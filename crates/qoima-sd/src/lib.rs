//! The microSD card of the qoima device: PSBT files on FAT.
//!
//! [`FatCard`] implements [`qoima_ui::card::Card`] over any
//! [`BlockDevice`]: the firmware passes embedded-sdmmc's SPI `SdCard`,
//! the tests a disk image in memory with injected faults. The FAT code
//! is embedded-sdmmc; this crate adds the rules the device needs.
//!
//! - Every operation opens the volume afresh and keeps nothing cached
//!   between operations, so a card swapped or pulled between two calls
//!   is seen as it is.
//! - A file larger than the limit is refused from its directory entry,
//!   before any of its data is read.
//! - A read must return exactly the length in the directory entry.
//! - A write is flushed, then read back through a new volume handle and
//!   compared; only a match is reported as success.
//! - One operation may touch at most [`MAX_BLOCK_OPS`] blocks, so a
//!   damaged file system with a loop in it ends in an error, not a hang.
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
use embedded_sdmmc::{Error, Mode, RawDirectory, RawVolume, TimeSource, Timestamp, VolumeIdx, VolumeManager};
use qoima_ui::card::{Card, CardError, FileInfo, is_input_name};

/// Most block reads and writes one operation may make (16 MiB).
pub const MAX_BLOCK_OPS: u32 = 32 * 1024;

/// Most files [`Card::list`] returns.
pub const MAX_LISTED: usize = 64;

/// A FAT card on a block device. Only the first partition of an MBR
/// disk is used; FAT16 and FAT32.
pub struct FatCard<D: BlockDevice> {
    device: D,
}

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

    fn open(&self) -> Result<Fs<'_, D>, CardError> {
        let vm = VolumeManager::new(Limited { inner: &self.device, left: Cell::new(MAX_BLOCK_OPS) }, NoClock);
        let volume = vm.open_raw_volume(VolumeIdx(0)).map_err(|e| match e {
            Error::DeviceError(LimitedError::Device(_)) => CardError::NoCard,
            e => map(e),
        })?;
        let root = vm.open_root_dir(volume).map_err(map)?;
        Ok(Fs { vm, volume, root })
    }

    fn read_file(&self, name: &str, max: u32) -> Result<Vec<u8>, CardError> {
        let fs = self.open()?;
        let file = fs.vm.open_file_in_dir(fs.root, name, Mode::ReadOnly).map_err(map)?;
        let size = fs.vm.file_length(file).map_err(map)?;
        if size > max {
            return Err(CardError::TooLarge { size });
        }
        let mut data = vec![0; size as usize];
        let mut done = 0;
        while done < data.len() {
            match fs.vm.read(file, &mut data[done..]).map_err(map)? {
                0 => return Err(CardError::Io),
                n => done += n,
            }
        }
        fs.vm.close_file(file).map_err(map)?;
        fs.close()?;
        Ok(data)
    }
}

/// An open volume and its root folder. Dropped without closing on an
/// error: the handles live only in RAM.
struct Fs<'a, D: BlockDevice> {
    vm: VolumeManager<Limited<'a, D>, NoClock>,
    volume: RawVolume,
    root: RawDirectory,
}

impl<D: BlockDevice> Fs<'_, D> {
    fn close(self) -> Result<(), CardError> {
        self.vm.close_dir(self.root).map_err(map)?;
        self.vm.close_volume(self.volume).map_err(map)
    }
}

impl<D: BlockDevice> Card for FatCard<D> {
    fn list(&mut self) -> Result<Vec<FileInfo>, CardError> {
        let fs = self.open()?;
        let mut files = Vec::new();
        fs.vm
            .iterate_dir(fs.root, |e| {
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
        fs.close()?;
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }

    fn read(&mut self, name: &str, max: u32) -> Result<Vec<u8>, CardError> {
        self.read_file(name, max)
    }

    fn write(&mut self, name: &str, data: &[u8]) -> Result<(), CardError> {
        let size = u32::try_from(data.len()).map_err(|_| CardError::Full)?;
        let fs = self.open()?;
        let file = fs.vm.open_file_in_dir(fs.root, name, Mode::ReadWriteCreateOrTruncate).map_err(map)?;
        fs.vm.write(file, data).map_err(map)?;
        fs.vm.close_file(file).map_err(map)?;
        fs.close()?;
        // A new volume handle: nothing of the write is still cached.
        match self.read_file(name, size) {
            Ok(back) if back == data => Ok(()),
            Ok(_) | Err(CardError::TooLarge { .. } | CardError::NotFound) => Err(CardError::Mismatch),
            Err(e) => Err(e),
        }
    }
}

fn map<E: core::error::Error>(e: Error<LimitedError<E>>) -> CardError {
    match e {
        Error::DeviceError(LimitedError::Device(_)) => CardError::Io,
        Error::DeviceError(LimitedError::Exhausted) => CardError::Filesystem,
        Error::NotFound | Error::FilenameError(_) => CardError::NotFound,
        Error::NotEnoughSpace => CardError::Full,
        Error::FormatError(_)
        | Error::NoSuchVolume
        | Error::BadCluster
        | Error::ConversionError
        | Error::AllocationError
        | Error::Unsupported
        | Error::OpenedDirAsFile => CardError::Filesystem,
        _ => CardError::Io,
    }
}

/// The device has no clock: files get the FAT epoch, 1980-01-01.
struct NoClock;

impl TimeSource for NoClock {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp { year_since_1970: 10, zero_indexed_month: 0, zero_indexed_day: 0, hours: 0, minutes: 0, seconds: 0 }
    }
}

/// A borrowed block device that stops working past a budget.
struct Limited<'a, D> {
    inner: &'a D,
    left: Cell<u32>,
}

impl<D> Limited<'_, D> {
    fn spend(&self, blocks: usize) -> bool {
        let n = u32::try_from(blocks).unwrap_or(u32::MAX);
        match self.left.get().checked_sub(n) {
            Some(rest) => {
                self.left.set(rest);
                true
            }
            None => false,
        }
    }
}

/// An error of the device, or the budget ran out.
#[derive(Debug)]
enum LimitedError<E> {
    Device(E),
    Exhausted,
}

impl<E: fmt::Display> fmt::Display for LimitedError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LimitedError::Device(e) => e.fmt(f),
            LimitedError::Exhausted => f.write_str("too many blocks for one operation"),
        }
    }
}

impl<E: core::error::Error> core::error::Error for LimitedError<E> {}

impl<D: BlockDevice> BlockDevice for Limited<'_, D> {
    type Error = LimitedError<D::Error>;

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Self::Error> {
        if !self.spend(blocks.len()) {
            return Err(LimitedError::Exhausted);
        }
        self.inner.read(blocks, start).map_err(LimitedError::Device)
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Self::Error> {
        if !self.spend(blocks.len()) {
            return Err(LimitedError::Exhausted);
        }
        self.inner.write(blocks, start).map_err(LimitedError::Device)
    }

    fn num_blocks(&self) -> Result<BlockCount, Self::Error> {
        self.inner.num_blocks().map_err(LimitedError::Device)
    }
}
