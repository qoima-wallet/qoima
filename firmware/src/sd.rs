//! The microSD card on SPI1, as a block device for `qoima_sd::FatCard`.
//!
//! embedded-sdmmc speaks the SD protocol; this file gives it a bus with
//! its own chip select, starts each card at 400 kHz as the SD spec asks
//! and then switches to 12.5 MHz, and sets the card up again after an
//! error or a pause, so a card that was pulled and put back works.

use core::cell::Cell;
use embassy_rp::gpio::Output;
use embassy_rp::peripherals::SPI1;
use embassy_rp::spi::{Blocking, Error, Spi};
use embassy_time::{Delay, Duration, Instant};
use embedded_hal::spi::{ErrorType, Operation, SpiDevice};
use embedded_sdmmc::{Block, BlockCount, BlockDevice, BlockIdx, SdCard, SdCardError};

/// Clock while the card starts up (the SD spec allows at most 400 kHz).
pub const INIT_HZ: u32 = 400_000;
/// Clock afterwards: half the 25 MHz that SPI-mode cards accept, for
/// jumper wires and the level shifters on breakout boards. 150 MHz / 12.
pub const FAST_HZ: u32 = 12_500_000;
/// After this long without access the card is set up again before the
/// next block, in case it was swapped.
const IDLE: Duration = Duration::from_millis(1000);

/// SPI1 with the card's chip select.
pub struct SdSpi {
    bus: Spi<'static, SPI1, Blocking>,
    cs: Output<'static>,
}

impl SdSpi {
    /// Takes the bus (set to [`INIT_HZ`]) and the chip select (high).
    pub fn new(bus: Spi<'static, SPI1, Blocking>, cs: Output<'static>) -> Self {
        SdSpi { bus, cs }
    }

    /// Slow clock and at least 74 clock cycles with the card deselected,
    /// before the first command.
    fn wake(&mut self) {
        self.bus.set_frequency(INIT_HZ);
        self.cs.set_high();
        let _ = self.bus.blocking_write(&[0xff; 10]);
    }

    fn fast(&mut self) {
        self.bus.set_frequency(FAST_HZ);
    }

    fn run(&mut self, op: &mut Operation<'_, u8>) -> Result<(), Error> {
        match op {
            // The card wants 0xff on MOSI while it answers.
            Operation::Read(buf) => {
                buf.fill(0xff);
                self.bus.blocking_transfer_in_place(buf)
            }
            Operation::Write(buf) => self.bus.blocking_write(buf),
            Operation::Transfer(read, write) => self.bus.blocking_transfer(read, write),
            Operation::TransferInPlace(buf) => self.bus.blocking_transfer_in_place(buf),
            Operation::DelayNs(ns) => {
                cortex_m::asm::delay(ns.div_ceil(1000).saturating_mul(crate::CYCLES_PER_MS / 1000));
                Ok(())
            }
        }
    }
}

impl ErrorType for SdSpi {
    type Error = Error;
}

impl SpiDevice for SdSpi {
    fn transaction(&mut self, operations: &mut [Operation<'_, u8>]) -> Result<(), Error> {
        self.cs.set_low();
        let r = operations.iter_mut().try_for_each(|op| self.run(op));
        self.cs.set_high();
        // One more byte with the card deselected lets it release MISO.
        let _ = self.bus.blocking_write(&[0xff]);
        r
    }
}

/// The card as blocks.
pub struct SdBlocks {
    card: SdCard<SdSpi, Delay>,
    last: Cell<Instant>,
}

impl SdBlocks {
    /// The card on `spi`. Nothing is sent until the first block.
    pub fn new(spi: SdSpi) -> Self {
        SdBlocks { card: SdCard::new(spi, Delay), last: Cell::new(Instant::MIN) }
    }

    /// Sets the card up if it is new, was idle, or failed last time.
    fn ready(&self) -> Result<(), SdCardError> {
        let now = Instant::now();
        if now.saturating_duration_since(self.last.get()) > IDLE {
            self.card.mark_card_uninit();
        }
        self.last.set(now);
        if self.card.get_card_type().is_none() {
            self.card.spi(|s| s.wake());
            self.card.num_bytes().inspect_err(|_| self.card.mark_card_uninit())?;
            self.card.spi(|s| s.fast());
        }
        Ok(())
    }

    fn after<T>(&self, r: Result<T, SdCardError>) -> Result<T, SdCardError> {
        self.last.set(Instant::now());
        r.inspect_err(|_| self.card.mark_card_uninit())
    }
}

impl BlockDevice for SdBlocks {
    type Error = SdCardError;

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), SdCardError> {
        self.ready()?;
        self.after(self.card.read(blocks, start))
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), SdCardError> {
        self.ready()?;
        self.after(self.card.write(blocks, start))
    }

    fn num_blocks(&self) -> Result<BlockCount, SdCardError> {
        self.ready()?;
        self.after(self.card.num_blocks())
    }
}
