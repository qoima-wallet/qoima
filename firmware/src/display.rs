//! The ST7789 of the Pico Display Pack 2.0 (320x240), drawn band by band.
//!
//! Only what the firmware needs: reset, 16-bit colour, landscape, and
//! writing a full-width band of rows. The pixels come from
//! `qoima_ui::strip::render`, so no frame buffer is kept.

use embassy_rp::gpio::Output;
use embassy_rp::peripherals::SPI0;
use embassy_rp::spi::{Blocking, Error, Spi};
use qoima_ui::{HEIGHT, WIDTH};

/// SPI clock asked for. The ST7789 accepts writes up to 62.5 MHz; from a
/// 150 MHz peripheral clock the RP2350 gives the next rate down, 37.5 MHz.
pub const SPI_HZ: u32 = 62_500_000;

const SWRESET: u8 = 0x01;
const SLPOUT: u8 = 0x11;
const NORON: u8 = 0x13;
const INVON: u8 = 0x21;
const DISPON: u8 = 0x29;
const CASET: u8 = 0x2a;
const RASET: u8 = 0x2b;
const RAMWR: u8 = 0x2c;
const MADCTL: u8 = 0x36;
const COLMOD: u8 = 0x3a;

/// Memory access control: rows and columns exchanged, column order
/// reversed (MV, MX, ML), the value Pimoroni's driver uses for this panel
/// in landscape. If the picture is mirrored or upside down, this is the
/// byte to change (`docs/bring-up.md`).
pub const MADCTL_LANDSCAPE: u8 = 0x70;

/// 16 bits per pixel (RGB565) on the interface and in the panel.
const COLMOD_RGB565: u8 = 0x55;

/// The display and its control lines.
pub struct Display {
    spi: Spi<'static, SPI0, Blocking>,
    cs: Output<'static>,
    dc: Output<'static>,
    backlight: Output<'static>,
}

fn delay_ms(ms: u32) {
    cortex_m::asm::delay(ms * crate::CYCLES_PER_MS);
}

impl Display {
    /// Takes the bus and pins; nothing is sent yet.
    pub fn new(
        spi: Spi<'static, SPI0, Blocking>,
        cs: Output<'static>,
        dc: Output<'static>,
        backlight: Output<'static>,
    ) -> Self {
        Display { spi, cs, dc, backlight }
    }

    /// Resets the panel, sets it up and turns the backlight on.
    pub fn init(&mut self) -> Result<(), Error> {
        self.command(SWRESET, &[])?;
        delay_ms(150);
        self.command(SLPOUT, &[])?;
        delay_ms(120);
        self.command(COLMOD, &[COLMOD_RGB565])?;
        self.command(MADCTL, &[MADCTL_LANDSCAPE])?;
        // The IPS panel shows correct colours with inversion on.
        self.command(INVON, &[])?;
        self.command(NORON, &[])?;
        delay_ms(10);
        self.command(DISPON, &[])?;
        delay_ms(20);
        self.backlight.set_high();
        Ok(())
    }

    fn command(&mut self, cmd: u8, data: &[u8]) -> Result<(), Error> {
        self.cs.set_low();
        let r = self.send(cmd, data);
        self.cs.set_high();
        r
    }

    /// Command byte with DC low, then data with DC high, in one frame.
    /// `blocking_write` returns once the last bit is out, so DC can
    /// change right after it.
    fn send(&mut self, cmd: u8, data: &[u8]) -> Result<(), Error> {
        self.dc.set_low();
        self.spi.blocking_write(&[cmd])?;
        self.dc.set_high();
        if data.is_empty() { Ok(()) } else { self.spi.blocking_write(data) }
    }

    /// Writes `pixels` (RGB565, whole rows) from row `top` down.
    pub fn band(&mut self, top: u32, pixels: &[u16]) -> Result<(), Error> {
        let rows = pixels.len() as u32 / WIDTH;
        if rows == 0 || top + rows > HEIGHT {
            return Ok(());
        }
        let [x0, x1] = [0u16, (WIDTH - 1) as u16].map(u16::to_be_bytes);
        let [y0, y1] = [top as u16, (top + rows - 1) as u16].map(u16::to_be_bytes);
        self.command(CASET, &[x0[0], x0[1], x1[0], x1[1]])?;
        self.command(RASET, &[y0[0], y0[1], y1[0], y1[1]])?;
        self.cs.set_low();
        let r = self.pixels(pixels);
        self.cs.set_high();
        r
    }

    fn pixels(&mut self, pixels: &[u16]) -> Result<(), Error> {
        self.send(RAMWR, &[])?;
        let mut bytes = [0u8; 512];
        for chunk in pixels.chunks(bytes.len() / 2) {
            for (out, p) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(chunk) {
                *out = p.to_be_bytes();
            }
            self.spi.blocking_write(&bytes[..chunk.len() * 2])?;
        }
        Ok(())
    }
}
