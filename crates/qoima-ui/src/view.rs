//! What one screen shows, as data.
//!
//! The flow ([`crate::app`]) builds a [`View`] for its current state and
//! [`crate::draw`] turns it into pixels. Tests and the simulator read the
//! same value as text with [`View::to_text`].

use crate::input::Key;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use qoima_crypto::zeroize::Zeroize;
use qoima_transport::qr::QrCode;

/// The colour role of a piece of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Ordinary text.
    Normal,
    /// Labels and hints.
    Dim,
    /// Verified facts: change that is ours, a saved file.
    Good,
    /// Warnings and refusals.
    Bad,
    /// Addresses and the current selection.
    Accent,
}

/// One row of content. Each kind has a fixed height, see [`Row::height`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// One line of body text.
    Text {
        /// The text; it fits the width.
        text: String,
        /// Colour.
        tone: Tone,
    },
    /// A label and a value on one line.
    Pair {
        /// The label, dim, in the left column.
        label: String,
        /// The value.
        value: String,
        /// Colour of the value.
        tone: Tone,
    },
    /// A small heading.
    Label {
        /// The text.
        text: String,
        /// Colour.
        tone: Tone,
    },
    /// One line in the large font: amounts, addresses, seed words.
    Big {
        /// The text; it fits the width.
        text: String,
        /// Colour.
        tone: Tone,
    },
    /// Some space.
    Gap,
}

impl Row {
    /// Height in pixels.
    pub fn height(&self) -> u32 {
        match self {
            Row::Text { .. } | Row::Pair { .. } => 17,
            Row::Label { .. } => 15,
            Row::Big { .. } => 22,
            Row::Gap => 6,
        }
    }

    /// A [`Row::Text`].
    pub fn text(text: impl Into<String>, tone: Tone) -> Row {
        Row::Text { text: text.into(), tone }
    }

    /// A [`Row::Label`].
    pub fn label(text: impl Into<String>, tone: Tone) -> Row {
        Row::Label { text: text.into(), tone }
    }

    /// A [`Row::Big`].
    pub fn big(text: impl Into<String>, tone: Tone) -> Row {
        Row::Big { text: text.into(), tone }
    }

    /// A [`Row::Pair`].
    pub fn pair(label: impl Into<String>, value: impl Into<String>, tone: Tone) -> Row {
        Row::Pair { label: label.into(), value: value.into(), tone }
    }

    fn texts_mut(&mut self, f: &mut dyn FnMut(&mut String)) {
        match self {
            Row::Text { text, .. } | Row::Label { text, .. } | Row::Big { text, .. } => f(text),
            Row::Pair { label, value, .. } => {
                f(label);
                f(value);
            }
            Row::Gap => {}
        }
    }

    fn to_text(&self) -> String {
        match self {
            Row::Text { text, .. } if text.starts_with('!') => text.clone(),
            Row::Text { text, tone } => format!("{}{text}", mark(*tone)),
            Row::Pair { label, value, tone } => format!("{label}: {}{value}", mark(*tone)),
            Row::Label { text, tone } => format!("{}[{text}]", mark(*tone)),
            Row::Big { text, tone } => format!("{}{text}", mark(*tone)),
            Row::Gap => String::new(),
        }
    }
}

fn mark(tone: Tone) -> &'static str {
    match tone {
        Tone::Bad => "! ",
        Tone::Good => "+ ",
        _ => "",
    }
}

/// The part of the screen between the title and the bottom bar.
#[derive(Clone, Debug)]
pub enum Body {
    /// Rows from the top.
    Rows(Vec<Row>),
    /// PIN entry: how many digits are in, the digit being chosen, and
    /// notes below.
    Pin {
        /// Digits entered so far (shown as dots).
        entered: usize,
        /// The digit being chosen, 0 to 9.
        digit: u8,
        /// Notes under the digit.
        notes: Vec<Row>,
    },
    /// A list to choose from.
    Menu {
        /// The items.
        items: Vec<String>,
        /// The highlighted one.
        selected: usize,
    },
    /// A QR code, dark on light, with a caption under it.
    Qr {
        /// The code.
        code: QrCode,
        /// Pixels per module.
        px: u32,
        /// Caption, for example the part number.
        caption: String,
    },
    /// Rows, and a bar that fills while a button is held.
    Hold {
        /// What holding confirms.
        rows: Vec<Row>,
        /// What to hold, e.g. "Hold Y to sign".
        label: String,
        /// How far, in thousandths.
        progress: u32,
    },
    /// Something slow is running.
    Busy {
        /// What.
        text: String,
        /// How long it takes.
        detail: String,
    },
}

/// A whole screen.
#[derive(Clone, Debug)]
pub struct View {
    /// Title, centred in the top bar.
    pub title: String,
    /// Colour of the title.
    pub tone: Tone,
    /// What each button does here, by [`Key::index`]; `None` for nothing.
    pub hints: [Option<&'static str>; 4],
    /// Page number and count, shown in the bottom bar.
    pub page: Option<(usize, usize)>,
    /// The content.
    pub body: Body,
}

impl View {
    /// A view with no hints and no page number.
    pub fn new(title: impl Into<String>, tone: Tone, body: Body) -> View {
        View { title: title.into(), tone, hints: [None; 4], page: None, body }
    }

    /// Sets the hint for `key`.
    pub fn hint(mut self, key: Key, label: &'static str) -> View {
        self.hints[key.index()] = Some(label);
        self
    }

    /// The rows of the body, if it has rows.
    pub fn rows(&self) -> &[Row] {
        match &self.body {
            Body::Rows(r) | Body::Hold { rows: r, .. } | Body::Pin { notes: r, .. } => r,
            _ => &[],
        }
    }

    /// The view as text: title, content, then the hints.
    pub fn to_text(&self) -> String {
        let mut s = format!("== {}", self.title);
        if let Some((p, n)) = self.page {
            s.push_str(&format!(" ({}/{n})", p + 1));
        }
        s.push_str(" ==\n");
        match &self.body {
            Body::Rows(rows) => push_rows(&mut s, rows),
            Body::Pin { entered, digit, notes } => {
                s.push_str(&format!("  PIN: {}[{digit}]\n", "*".repeat(*entered)));
                push_rows(&mut s, notes);
            }
            Body::Menu { items, selected } => {
                for (i, it) in items.iter().enumerate() {
                    s.push_str(&format!("  {} {it}\n", if i == *selected { ">" } else { " " }));
                }
            }
            Body::Qr { code, px, caption } => {
                s.push_str(&format!("  [QR version {}, {px} px per module] {caption}\n", code.version()));
            }
            Body::Hold { rows, label, progress } => {
                push_rows(&mut s, rows);
                s.push_str(&format!("  {label} [{}%]\n", progress / 10));
            }
            Body::Busy { text, detail } => s.push_str(&format!("  {text} ({detail})\n")),
        }
        let hints: Vec<String> =
            Key::ALL.iter().filter_map(|k| self.hints[k.index()].map(|h| format!("[{} {h}]", k.letter()))).collect();
        s.push_str(&format!("  {}\n", hints.join(" ")));
        s
    }
}

fn push_rows(s: &mut String, rows: &[Row]) {
    for r in rows {
        let t = r.to_text();
        if !t.is_empty() {
            s.push_str("  ");
            s.push_str(&t);
            s.push('\n');
        }
    }
}

impl Drop for View {
    /// Revealed vault fields pass through views, so every text is
    /// overwritten when the view goes away.
    fn drop(&mut self) {
        let mut wipe = |t: &mut String| core::mem::take(t).into_bytes().zeroize();
        match &mut self.body {
            Body::Rows(rows) | Body::Hold { rows, .. } | Body::Pin { notes: rows, .. } => {
                rows.iter_mut().for_each(|r| r.texts_mut(&mut wipe));
            }
            Body::Menu { items, .. } => items.iter_mut().for_each(&mut wipe),
            Body::Qr { .. } | Body::Busy { .. } => {}
        }
    }
}
