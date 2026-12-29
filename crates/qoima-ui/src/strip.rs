//! Drawing a view a band of rows at a time.
//!
//! A full 320x240 framebuffer in RGB565 is 150 KiB, a third of the
//! RP2350's RAM, and the Argon2id area needs 256 KiB of the rest. So the
//! firmware never holds a whole frame: [`render`] draws the view once per
//! band of [`STRIP_ROWS`] rows into a 15 KiB buffer, and hands each band
//! to the display driver, which sends it to that window of the panel.
//! The cost is CPU time (the view is laid out once and drawn ten times),
//! not RAM.
//!
//! [`Frame`] is a whole frame for the host: snapshot tests and the
//! simulator. A test checks that both give the same pixels.

use crate::draw;
use crate::layout::{HEIGHT, WIDTH};
use crate::view::View;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::pixelcolor::raw::RawU16;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;

/// Rows per band.
pub const STRIP_ROWS: u32 = 24;
/// Pixels in one band buffer.
pub const STRIP_PIXELS: usize = (WIDTH * STRIP_ROWS) as usize;
/// Bytes of the band buffer: 15,360.
pub const STRIP_BYTES: usize = STRIP_PIXELS * 2;

/// A target that keeps only the pixels of rows `top .. top + rows` of the
/// screen, in RGB565 (`u16`, red in the high bits).
pub struct Strip<'a> {
    buf: &'a mut [u16],
    top: i32,
    rows: i32,
}

impl<'a> Strip<'a> {
    /// A band starting at screen row `top`; `buf` holds `WIDTH` pixels per
    /// row.
    pub fn new(buf: &'a mut [u16], top: u32) -> Strip<'a> {
        let rows = (buf.len() / WIDTH as usize) as i32;
        Strip { buf, top: top as i32, rows }
    }
}

impl DrawTarget for Strip<'_> {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            let y = p.y - self.top;
            if p.x >= 0 && p.x < WIDTH as i32 && y >= 0 && y < self.rows {
                self.buf[y as usize * WIDTH as usize + p.x as usize] = RawU16::from(c).into_inner();
            }
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Rgb565) -> Result<(), Infallible> {
        let band = Rectangle::new(Point::new(0, self.top), Size::new(WIDTH, self.rows as u32));
        let a = area.intersection(&band);
        if a.size.width == 0 || a.size.height == 0 {
            return Ok(());
        }
        let raw = RawU16::from(color).into_inner();
        for y in a.top_left.y..a.top_left.y + a.size.height as i32 {
            let row = (y - self.top) as usize * WIDTH as usize;
            let x = a.top_left.x as usize;
            self.buf[row + x..row + x + a.size.width as usize].fill(raw);
        }
        Ok(())
    }
}

impl OriginDimensions for Strip<'_> {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

/// Draws `view` band by band into `buf` (a multiple of `WIDTH` pixels)
/// and calls `flush(top_row, pixels)` for each band, top to bottom. The
/// last band may be shorter.
pub fn render<E>(view: &View, buf: &mut [u16], mut flush: impl FnMut(u32, &[u16]) -> Result<(), E>) -> Result<(), E> {
    let rows = (buf.len() / WIDTH as usize) as u32;
    assert!(rows > 0, "strip buffer smaller than one row");
    let mut top = 0;
    while top < HEIGHT {
        let n = rows.min(HEIGHT - top);
        let band = &mut buf[..(n * WIDTH) as usize];
        let Ok(()) = draw::draw(view, &mut Strip::new(band, top));
        flush(top, band)?;
        top += n;
    }
    Ok(())
}

/// A whole frame in memory, for the host.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    /// RGB565 pixels, row by row.
    pub pixels: Vec<u16>,
}

impl Default for Frame {
    fn default() -> Self {
        Frame::new()
    }
}

impl Frame {
    /// A black frame.
    pub fn new() -> Frame {
        Frame { pixels: vec![0; (WIDTH * HEIGHT) as usize] }
    }

    /// `view` drawn in one pass.
    pub fn of(view: &View) -> Frame {
        let mut f = Frame::new();
        let Ok(()) = draw::draw(view, &mut f);
        f
    }

    /// `view` drawn band by band, as the firmware does it.
    pub fn by_strips(view: &View, rows: u32) -> Frame {
        let mut f = Frame::new();
        let mut buf = vec![0u16; (WIDTH * rows) as usize];
        let Ok(()) = render::<Infallible>(view, &mut buf, |top, band| {
            let start = (top * WIDTH) as usize;
            f.pixels[start..start + band.len()].copy_from_slice(band);
            Ok(())
        });
        f
    }

    /// The pixels as 8-bit RGB triples, row by row.
    pub fn to_rgb8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 3);
        for &p in &self.pixels {
            let c = embedded_graphics::pixelcolor::Rgb888::from(Rgb565::from(RawU16::new(p)));
            out.extend_from_slice(&[c.r(), c.g(), c.b()]);
        }
        out
    }
}

impl DrawTarget for Frame {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.x < WIDTH as i32 && p.y >= 0 && p.y < HEIGHT as i32 {
                self.pixels[p.y as usize * WIDTH as usize + p.x as usize] = RawU16::from(c).into_inner();
            }
        }
        Ok(())
    }
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}
