//! Geometry of the 320x240 screen, and turning the core's screens into
//! pages of rows that fit it.

use crate::view::{Row, Tone};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use qoima_core::review::Owner;
use qoima_core::screen::{Line, Screen};

/// Display width in pixels (landscape).
pub const WIDTH: u32 = 320;
/// Display height in pixels.
pub const HEIGHT: u32 = 240;
/// Height of the top and of the bottom bar.
pub const BAR: u32 = 24;
/// Left and right margin of the content.
pub const MARGIN: u32 = 8;
/// First pixel row of the content.
pub const CONTENT_TOP: u32 = BAR + 2;
/// Height of the content area.
pub const CONTENT_HEIGHT: u32 = HEIGHT - 2 * BAR - 4;
/// Characters per line in the body font (9 px wide).
pub const TEXT_COLS: usize = ((WIDTH - 2 * MARGIN) / 9) as usize;
/// Characters per line in the large font (10 px wide).
pub const BIG_COLS: usize = ((WIDTH - 2 * MARGIN) / 10) as usize;
/// Characters per line in the label font (6 px wide).
pub const LABEL_COLS: usize = ((WIDTH - 2 * MARGIN) / 6) as usize;
/// Width of the label column of a [`Row::Pair`], in body characters.
pub const PAIR_LABEL_COLS: usize = 12;
/// Characters left for the value of a [`Row::Pair`].
pub const PAIR_VALUE_COLS: usize = TEXT_COLS - PAIR_LABEL_COLS;

/// Splits `text` into lines of at most `cols` characters, breaking at
/// spaces where it can and inside words longer than a line.
pub fn wrap(text: &str, cols: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        let mut word = word;
        loop {
            let len = cur.chars().count();
            let wlen = word.chars().count();
            if len > 0 && len + 1 + wlen <= cols {
                cur.push(' ');
                cur.push_str(word);
                break;
            }
            if len == 0 && wlen <= cols {
                cur.push_str(word);
                break;
            }
            if len > 0 {
                lines.push(core::mem::take(&mut cur));
                continue;
            }
            let cut = word.char_indices().nth(cols).map_or(word.len(), |(i, _)| i);
            lines.push(String::from(&word[..cut]));
            word = &word[cut..];
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `s` in groups of four characters, which are easier to compare with
/// another screen than one long string.
pub fn group4(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 4);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && i % 4 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Rows for a long code (address, txid) in groups of four, `cols`
/// characters per line at most, never breaking a group.
pub fn grouped_lines(s: &str, cols: usize) -> Vec<String> {
    wrap(&group4(s), cols)
}

fn text_rows(text: &str, tone: Tone) -> Vec<Row> {
    wrap(text, TEXT_COLS).into_iter().map(|t| Row::text(t, tone)).collect()
}

/// The rows of one line of a core [`Screen`], kept together on a page.
pub fn line_rows(line: &Line) -> Vec<Row> {
    match line {
        Line::Text(t) => text_rows(t, Tone::Normal),
        Line::Warning(w) => text_rows(&format!("! {w}"), Tone::Bad),
        Line::Field { label, value } => {
            let lc = label.chars().count();
            let vc = value.chars().count();
            if lc < PAIR_LABEL_COLS && vc <= PAIR_VALUE_COLS {
                return alloc::vec![Row::pair(label.as_str(), value.as_str(), Tone::Normal)];
            }
            let mut rows = alloc::vec![Row::label(label.as_str(), Tone::Dim)];
            let lines = if value.contains(' ') { wrap(value, TEXT_COLS) } else { grouped_lines(value, TEXT_COLS) };
            rows.extend(lines.into_iter().map(|t| Row::text(t, Tone::Normal)));
            rows
        }
        Line::Output { index, amount, owner, to } => {
            let (what, tone) = match owner {
                Owner::External => (String::from("send"), Tone::Dim),
                Owner::Change(_) => (String::from("change"), Tone::Good),
                Owner::Receive(_) => (String::from("to self"), Tone::Good),
            };
            let mut rows = alloc::vec![
                Row::label(format!("Output {index}: {what}"), tone),
                Row::big(amount.as_str(), if tone == Tone::Good { Tone::Good } else { Tone::Normal }),
            ];
            let addr_tone = if tone == Tone::Good { Tone::Good } else { Tone::Accent };
            if to.starts_with("OP_RETURN") {
                rows.push(Row::text(to.as_str(), Tone::Bad));
            } else {
                rows.extend(grouped_lines(to, BIG_COLS).into_iter().map(|t| Row::big(t, addr_tone)));
            }
            match owner {
                Owner::Change(i) => rows.push(Row::text(format!("Verified change, index {i}"), Tone::Good)),
                Owner::Receive(i) => rows.push(Row::text(format!("Verified ours, receive index {i}"), Tone::Good)),
                Owner::External => {}
            }
            rows.push(Row::Gap);
            rows
        }
    }
}

/// Puts blocks of rows on pages of `height` pixels. A block stays on one
/// page unless it is taller than a page on its own.
pub fn paginate(blocks: Vec<Vec<Row>>, height: u32) -> Vec<Vec<Row>> {
    let mut pages: Vec<Vec<Row>> = Vec::new();
    let mut cur: Vec<Row> = Vec::new();
    let mut used = 0;
    let fits = |used: u32, rows: &[Row]| used + rows.iter().map(Row::height).sum::<u32>() <= height;
    for block in blocks {
        if !fits(used, &block) && !cur.is_empty() {
            pages.push(core::mem::take(&mut cur));
            used = 0;
        }
        for row in block {
            if used + row.height() > height && !cur.is_empty() {
                pages.push(core::mem::take(&mut cur));
                used = 0;
            }
            if used == 0 && row == Row::Gap {
                continue;
            }
            used += row.height();
            cur.push(row);
        }
    }
    if !cur.is_empty() || pages.is_empty() {
        pages.push(cur);
    }
    for p in &mut pages {
        while p.last() == Some(&Row::Gap) {
            p.pop();
        }
    }
    pages
}

/// The pages of a core [`Screen`] (its lines; the title and buttons are
/// drawn by the caller).
pub fn screen_pages(screen: &Screen, extra_first: Vec<Row>) -> Vec<Vec<Row>> {
    let mut blocks = Vec::new();
    if !extra_first.is_empty() {
        blocks.push(extra_first);
    }
    blocks.extend(screen.lines.iter().map(line_rows));
    paginate(blocks, CONTENT_HEIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_breaks_at_spaces_and_inside_long_words() {
        assert_eq!(wrap("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap("", 3), [""]);
        assert_eq!(wrap("a  b", 10), ["a b"]);
    }

    #[test]
    fn addresses_are_grouped_and_never_split_inside_a_group() {
        let a = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
        let lines = grouped_lines(a, BIG_COLS);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.len() <= BIG_COLS));
        assert_eq!(lines.concat().replace(' ', ""), a);
        assert_eq!(lines[0], "tb1q w508 d6qe jxtd g4y5 r3za");
    }

    #[test]
    fn every_row_of_a_page_fits() {
        let blocks: Vec<Vec<Row>> =
            (0..30).map(|i| alloc::vec![Row::text(format!("line {i}"), Tone::Normal), Row::Gap]).collect();
        let pages = paginate(blocks, CONTENT_HEIGHT);
        assert!(pages.len() > 1);
        for p in &pages {
            assert!(p.iter().map(Row::height).sum::<u32>() <= CONTENT_HEIGHT);
            assert_ne!(p.first(), Some(&Row::Gap));
            assert_ne!(p.last(), Some(&Row::Gap));
        }
        let n: usize = pages.iter().map(|p| p.iter().filter(|r| **r != Row::Gap).count()).sum();
        assert_eq!(n, 30);
    }
}
