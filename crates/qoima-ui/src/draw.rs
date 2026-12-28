//! Painting a [`View`] on a 320x240 `embedded-graphics` target.
//!
//! Layout, top to bottom: a 24-pixel bar with the title and the hints for
//! A (left) and X (right), the content, and a 24-pixel bar with the hints
//! for B and Y and the page number. Each hint sits in the corner next to
//! its button. A QR screen uses the whole height for the code and puts
//! the hints and captions in the side columns.
//!
//! Only ASCII is drawn: the fonts are the X11 fixed fonts that come with
//! `embedded-graphics`.

use crate::input::Key;
use crate::layout::{BAR, CONTENT_TOP, HEIGHT, MARGIN, PAIR_LABEL_COLS, WIDTH};
use crate::view::{Body, Row, Tone, View};
use embedded_graphics::mono_font::ascii::{
    FONT_6X10, FONT_7X13, FONT_7X13_BOLD, FONT_9X15, FONT_9X15_BOLD, FONT_9X18_BOLD, FONT_10X20,
};
use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, PrimitiveStyle, Rectangle, RoundedRectangle};
use embedded_graphics::text::{Baseline, Text};

const fn rgb(hex: u32) -> Rgb565 {
    Rgb565::new(((hex >> 19) & 0x1f) as u8, ((hex >> 10) & 0x3f) as u8, ((hex >> 3) & 0x1f) as u8)
}

/// Background.
pub const BG: Rgb565 = rgb(0x0f1419);
/// Panels: menu items, the progress bar, separators.
pub const PANEL: Rgb565 = rgb(0x1f2833);
/// Ordinary text.
pub const FG: Rgb565 = rgb(0xe8e4d8);
/// Labels.
pub const DIM: Rgb565 = rgb(0x8d96a3);
/// Addresses, selection, button letters.
pub const ACCENT: Rgb565 = rgb(0xe3a63c);
/// Verified facts.
pub const GOOD: Rgb565 = rgb(0x62c97c);
/// Warnings.
pub const BAD: Rgb565 = rgb(0xf26b5b);

/// The colour of a tone.
pub fn color(tone: Tone) -> Rgb565 {
    match tone {
        Tone::Normal => FG,
        Tone::Dim => DIM,
        Tone::Good => GOOD,
        Tone::Bad => BAD,
        Tone::Accent => ACCENT,
    }
}

fn text<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    s: &str,
    x: i32,
    y: i32,
    font: &MonoFont<'_>,
    c: Rgb565,
) -> Result<(), D::Error> {
    Text::with_baseline(s, Point::new(x, y), MonoTextStyle::new(font, c), Baseline::Top).draw(d)?;
    Ok(())
}

fn width(s: &str, font: &MonoFont<'_>) -> i32 {
    (s.chars().count() as u32 * (font.character_size.width + font.character_spacing)) as i32
}

fn fill<D: DrawTarget<Color = Rgb565>>(d: &mut D, x: i32, y: i32, w: u32, h: u32, c: Rgb565) -> Result<(), D::Error> {
    d.fill_solid(&Rectangle::new(Point::new(x, y), Size::new(w, h)), c)
}

fn rounded<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    r: u32,
    style: PrimitiveStyle<Rgb565>,
) -> Result<(), D::Error> {
    RoundedRectangle::with_equal_corners(Rectangle::new(Point::new(x, y), Size::new(w, h)), Size::new(r, r))
        .into_styled(style)
        .draw(d)
}

/// Draws on `inner` with every pixel scaled by `k`, offset by `origin`:
/// large digits from the 10x20 font.
struct Scaled<'a, D> {
    inner: &'a mut D,
    origin: Point,
    k: u32,
}

impl<D: DrawTarget<Color = Rgb565>> DrawTarget for Scaled<'_, D> {
    type Color = Rgb565;
    type Error = D::Error;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), D::Error> {
        for Pixel(p, c) in pixels {
            let at = self.origin + p * self.k as i32;
            self.inner.fill_solid(&Rectangle::new(at, Size::new(self.k, self.k)), c)?;
        }
        Ok(())
    }
}

impl<D> OriginDimensions for Scaled<'_, D> {
    fn size(&self) -> Size {
        Size::new(WIDTH / self.k, HEIGHT / self.k)
    }
}

/// Where a hint goes: its key's corner.
fn corner(key: Key) -> (bool, bool) {
    // (right side, bottom)
    match key {
        Key::A => (false, false),
        Key::B => (false, true),
        Key::X => (true, false),
        Key::Y => (true, true),
    }
}

/// The button letter in a small box, with its top left at `(x, y)`.
fn key_box<D: DrawTarget<Color = Rgb565>>(d: &mut D, key: Key, x: i32, y: i32) -> Result<(), D::Error> {
    rounded(d, x, y, 16, 16, 4, PrimitiveStyle::with_fill(ACCENT))?;
    text(d, key.letter(), x + 5, y + 2, &FONT_7X13_BOLD, BG)
}

/// Draws the hint for `key` in its corner of the bars; returns the
/// horizontal space it took from the edge.
fn bar_hint<D: DrawTarget<Color = Rgb565>>(d: &mut D, key: Key, label: &str) -> Result<i32, D::Error> {
    let (right, bottom) = corner(key);
    let y = if bottom { (HEIGHT - BAR) as i32 + 4 } else { 4 };
    let w = width(label, &FONT_7X13);
    if right {
        key_box(d, key, WIDTH as i32 - 20, y)?;
        text(d, label, WIDTH as i32 - 24 - w, y + 2, &FONT_7X13, FG)?;
    } else {
        key_box(d, key, 4, y)?;
        text(d, label, 24, y + 2, &FONT_7X13, FG)?;
    }
    Ok(24 + w)
}

fn draw_bars<D: DrawTarget<Color = Rgb565>>(view: &View, d: &mut D) -> Result<(), D::Error> {
    let mut used = [0i32; 4];
    for key in Key::ALL {
        if let Some(label) = view.hints[key.index()] {
            used[key.index()] = bar_hint(d, key, label)?;
        }
    }
    fill(d, 0, BAR as i32 - 1, WIDTH, 1, PANEL)?;
    fill(d, 0, (HEIGHT - BAR) as i32, WIDTH, 1, PANEL)?;

    // The title, centred between the top hints.
    let left = if used[Key::A.index()] > 0 { used[Key::A.index()] + 8 } else { MARGIN as i32 };
    let right = WIDTH as i32 - if used[Key::X.index()] > 0 { used[Key::X.index()] + 8 } else { MARGIN as i32 };
    let room = ((right - left).max(0) / 9) as usize;
    let title: &str = match view.title.char_indices().nth(room) {
        Some((i, _)) => &view.title[..i],
        None => &view.title,
    };
    let w = width(title, &FONT_9X18_BOLD);
    let x = (WIDTH as i32 / 2 - w / 2).clamp(left, (right - w).max(left));
    text(d, title, x, 3, &FONT_9X18_BOLD, color(view.tone))?;

    if let Some((p, n)) = view.page
        && n > 1
    {
        let s = alloc::format!("{}/{n}", p + 1);
        let w = width(&s, &FONT_7X13);
        text(d, &s, WIDTH as i32 / 2 - w / 2, (HEIGHT - BAR) as i32 + 6, &FONT_7X13, DIM)?;
    }
    Ok(())
}

/// Draws rows from `y` down; returns the first free pixel row.
pub fn draw_rows<D: DrawTarget<Color = Rgb565>>(d: &mut D, rows: &[Row], mut y: i32) -> Result<i32, D::Error> {
    let x = MARGIN as i32;
    for row in rows {
        match row {
            Row::Text { text: t, tone } => text(d, t, x, y + 1, &FONT_9X15, color(*tone))?,
            Row::Pair { label, value, tone } => {
                text(d, label, x, y + 1, &FONT_9X15, DIM)?;
                text(d, value, x + 9 * PAIR_LABEL_COLS as i32, y + 1, &FONT_9X15, color(*tone))?;
            }
            Row::Label { text: t, tone } => text(d, t, x, y + 1, &FONT_7X13_BOLD, color(*tone))?,
            Row::Big { text: t, tone } => text(d, t, x, y + 1, &FONT_10X20, color(*tone))?,
            Row::Gap => {}
        }
        y += row.height() as i32;
    }
    Ok(y)
}

const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

fn draw_pin<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    entered: usize,
    digit: u8,
    notes: &[Row],
) -> Result<(), D::Error> {
    // One dot per digit entered, and a ring where the next one goes.
    let slots = entered + 1;
    let step = 20;
    let x0 = WIDTH as i32 / 2 - (slots as i32 * step) / 2 + 4;
    let y = CONTENT_TOP as i32 + 10;
    for i in 0..slots {
        let c = Circle::new(Point::new(x0 + i as i32 * step, y), 12);
        if i < entered {
            c.into_styled(PrimitiveStyle::with_fill(FG)).draw(d)?;
        } else {
            c.into_styled(PrimitiveStyle::with_stroke(ACCENT, 2)).draw(d)?;
        }
    }

    // The digit wheel: the current digit large in a box, its neighbours
    // to each side. A turns it down, X up.
    let cy = CONTENT_TOP as i32 + 38;
    let cx = WIDTH as i32 / 2;
    rounded(d, cx - 26, cy, 52, 60, 8, PrimitiveStyle::with_stroke(ACCENT, 2))?;
    let digit_str = |v: u8| DIGITS[(v % 10) as usize];
    {
        let mut big = Scaled { inner: d, origin: Point::new(cx - 10, cy + 10), k: 2 };
        text(&mut big, digit_str(digit), 0, 0, &FONT_10X20, FG)?;
    }
    for (off, tone) in [(1i32, DIM), (2, PANEL)] {
        let lo = (digit + 10 - off as u8) % 10;
        let hi = (digit + off as u8) % 10;
        text(d, digit_str(lo), cx - 5 - off * 52, cy + 20, &FONT_10X20, tone)?;
        text(d, digit_str(hi), cx - 5 + off * 52, cy + 20, &FONT_10X20, tone)?;
    }
    draw_rows(d, notes, cy + 72)?;
    Ok(())
}

fn draw_menu<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    items: &[alloc::string::String],
    selected: usize,
) -> Result<(), D::Error> {
    const ITEM: i32 = 27;
    let visible = (crate::layout::CONTENT_HEIGHT as i32 / ITEM) as usize;
    let first = if selected >= visible { selected + 1 - visible } else { 0 };
    let mut y = CONTENT_TOP as i32 + 2;
    for (i, item) in items.iter().enumerate().skip(first).take(visible) {
        let (bg, fg) = if i == selected { (ACCENT, BG) } else { (PANEL, FG) };
        rounded(d, MARGIN as i32, y, WIDTH - 2 * MARGIN, ITEM as u32 - 3, 5, PrimitiveStyle::with_fill(bg))?;
        text(d, item, MARGIN as i32 + 10, y + 5, &FONT_9X15_BOLD, fg)?;
        y += ITEM;
    }
    Ok(())
}

fn draw_hold<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    rows: &[Row],
    label: &str,
    progress: u32,
    tone: Tone,
) -> Result<(), D::Error> {
    draw_rows(d, rows, CONTENT_TOP as i32 + 2)?;
    let y = (HEIGHT - BAR) as i32 - 44;
    let w = width(label, &FONT_9X15_BOLD);
    text(d, label, WIDTH as i32 / 2 - w / 2, y, &FONT_9X15_BOLD, FG)?;
    let (bx, by, bw, bh) = (MARGIN as i32 + 12, y + 20, WIDTH - 2 * MARGIN - 24, 14);
    rounded(d, bx, by, bw, bh, 7, PrimitiveStyle::with_fill(PANEL))?;
    let filled = (bw as u64 * progress.min(1000) as u64 / 1000) as u32;
    if filled >= bh {
        let c = if tone == Tone::Bad { BAD } else { ACCENT };
        rounded(d, bx, by, filled, bh, 7, PrimitiveStyle::with_fill(c))?;
    }
    Ok(())
}

fn draw_busy<D: DrawTarget<Color = Rgb565>>(d: &mut D, what: &str, detail: &str) -> Result<(), D::Error> {
    let y = HEIGHT as i32 / 2 - 24;
    let w = width(what, &FONT_9X18_BOLD);
    text(d, what, WIDTH as i32 / 2 - w / 2, y, &FONT_9X18_BOLD, FG)?;
    let w = width(detail, &FONT_9X15);
    text(d, detail, WIDTH as i32 / 2 - w / 2, y + 26, &FONT_9X15, DIM)?;
    for i in 0..3 {
        Circle::new(Point::new(WIDTH as i32 / 2 - 22 + i * 18, y + 54), 8)
            .into_styled(PrimitiveStyle::with_fill(ACCENT))
            .draw(d)?;
    }
    Ok(())
}

/// Lines of at most `cols` characters for a side column.
fn column_lines(s: &str, cols: usize) -> alloc::vec::Vec<alloc::string::String> {
    crate::layout::wrap(s, cols)
}

fn draw_qr<D: DrawTarget<Color = Rgb565>>(
    view: &View,
    d: &mut D,
    code: &qoima_transport::qr::QrCode,
    px: u32,
    caption: &str,
) -> Result<(), D::Error> {
    let quiet = 2;
    let side = (code.size() as u32 + 2 * quiet) * px;
    let x0 = (WIDTH - side) as i32 / 2;
    let y0 = (HEIGHT - side) as i32 / 2;
    fill(d, x0, y0, side, side, Rgb565::WHITE)?;
    let q = (quiet * px) as i32;
    for y in 0..code.size() {
        // Runs of dark modules as one rectangle each.
        let mut x = 0;
        while x < code.size() {
            if !code.get(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < code.size() && code.get(x, y) {
                x += 1;
            }
            fill(
                d,
                x0 + q + (start as u32 * px) as i32,
                y0 + q + (y as u32 * px) as i32,
                (x - start) as u32 * px,
                px,
                Rgb565::BLACK,
            )?;
        }
    }

    // Side columns: hints in the corners, title left, caption right.
    let col = x0;
    let cols = ((col - 4) / 6).max(1) as usize;
    for key in Key::ALL {
        let Some(label) = view.hints[key.index()] else { continue };
        let (right, bottom) = corner(key);
        let cx = if right { WIDTH as i32 - col / 2 } else { col / 2 };
        let by = if bottom { HEIGHT as i32 - 20 } else { 4 };
        key_box(d, key, cx - 8, by)?;
        let ly = if bottom { by - 13 } else { by + 19 };
        let l: &str = match label.char_indices().nth(cols) {
            Some((i, _)) => &label[..i],
            None => label,
        };
        text(d, l, cx - width(l, &FONT_6X10) / 2, ly, &FONT_6X10, FG)?;
    }
    for (s, cx, tone) in [(view.title.as_str(), col / 2, color(view.tone)), (caption, WIDTH as i32 - col / 2, DIM)] {
        let lines = column_lines(s, cols);
        let mut y = HEIGHT as i32 / 2 - (lines.len() as i32 * 12) / 2;
        for l in &lines {
            text(d, l, cx - width(l, &FONT_6X10) / 2, y, &FONT_6X10, tone)?;
            y += 12;
        }
    }
    Ok(())
}

/// Paints `view`, background included.
pub fn draw<D: DrawTarget<Color = Rgb565>>(view: &View, d: &mut D) -> Result<(), D::Error> {
    d.clear(BG)?;
    if let Body::Qr { code, px, caption } = &view.body {
        return draw_qr(view, d, code, *px, caption);
    }
    draw_bars(view, d)?;
    match &view.body {
        Body::Rows(rows) => {
            draw_rows(d, rows, CONTENT_TOP as i32 + 2)?;
        }
        Body::Pin { entered, digit, notes } => draw_pin(d, *entered, *digit, notes)?,
        Body::Menu { items, selected } => draw_menu(d, items, *selected)?,
        Body::Hold { rows, label, progress } => draw_hold(d, rows, label, *progress, view.tone)?,
        Body::Busy { text: t, detail } => draw_busy(d, t, detail)?,
        Body::Qr { .. } => {}
    }
    Ok(())
}
