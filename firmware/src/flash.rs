//! The flash store's area on the RP2350: the last 144 KiB of the 4 MiB
//! QSPI flash, written through the boot ROM functions that embassy-rp
//! calls from RAM with interrupts off.

use embassy_rp::flash::{Blocking, Flash as Rom};
use embassy_rp::peripherals::FLASH;
use qoima_storage::flash::{Flash, FlashError, Layout, PAGE_SIZE, SECTOR_SIZE};

/// Size of the Pico 2's flash.
pub const FLASH_SIZE: usize = 4 * 1024 * 1024;

/// Where the store starts, from the start of flash. `memory.x` ends the
/// FLASH region here, so the image can never grow into it.
pub const STORE_OFFSET: u32 = FLASH_SIZE as u32 - Layout::STANDARD_SIZE;

const _: () = assert!(STORE_OFFSET == 3952 * 1024, "keep memory.x FLASH LENGTH equal to STORE_OFFSET");

/// The store's area of the flash.
pub struct RpFlash {
    rom: Rom<'static, FLASH, Blocking, FLASH_SIZE>,
}

impl RpFlash {
    /// Wraps the flash driver.
    pub fn new(rom: Rom<'static, FLASH, Blocking, FLASH_SIZE>) -> Self {
        RpFlash { rom }
    }

    fn at(&self, offset: u32, len: usize) -> Result<u32, FlashError> {
        let end = offset.checked_add(u32::try_from(len).map_err(|_| FlashError)?).ok_or(FlashError)?;
        if end > Layout::STANDARD_SIZE {
            return Err(FlashError);
        }
        Ok(STORE_OFFSET + offset)
    }
}

impl Flash for RpFlash {
    fn size(&self) -> u32 {
        Layout::STANDARD_SIZE
    }

    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), FlashError> {
        let at = self.at(offset, buf.len())?;
        self.rom.blocking_read(at, buf).map_err(|_| FlashError)
    }

    fn erase_sector(&mut self, offset: u32) -> Result<(), FlashError> {
        if !offset.is_multiple_of(SECTOR_SIZE) {
            return Err(FlashError);
        }
        let at = self.at(offset, SECTOR_SIZE as usize)?;
        self.rom.blocking_erase(at, at + SECTOR_SIZE).map_err(|_| FlashError)
    }

    fn program_page(&mut self, offset: u32, data: &[u8; PAGE_SIZE]) -> Result<(), FlashError> {
        if !offset.is_multiple_of(PAGE_SIZE as u32) {
            return Err(FlashError);
        }
        let at = self.at(offset, PAGE_SIZE)?;
        self.rom.blocking_write(at, data).map_err(|_| FlashError)
    }
}
