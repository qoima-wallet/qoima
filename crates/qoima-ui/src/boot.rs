//! The firmware's own screens before the flow starts: self-tests
//! running, the boot summary, and the screens it halts on. They live here
//! so they get snapshot tests like the rest.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::view::{Body, Row, Tone, View};

/// What the flash store looked like when it was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreState {
    /// Nothing written yet.
    Empty,
    /// Valid copies found.
    Ok,
    /// A store held no valid copy although it was not blank.
    Damaged,
}

/// Facts for the boot summary.
#[derive(Clone, Debug)]
pub struct BootInfo {
    /// Firmware version.
    pub version: &'static str,
    /// Deepest stack use during the self-tests, bytes.
    pub stack_bytes: usize,
    /// Stack size, bytes.
    pub stack_size: usize,
    /// The flash store.
    pub store: StoreState,
    /// The device secret was created on this boot.
    pub secret_created: bool,
}

fn pair(label: &str, value: String, tone: Tone) -> Row {
    Row::Pair { label: String::from(label), value, tone }
}

fn text(t: &str, tone: Tone) -> Row {
    Row::Text { text: String::from(t), tone }
}

/// Shown while the self-tests run.
pub fn starting(version: &str) -> View {
    View::new(
        format!("qoima {version}"),
        Tone::Normal,
        Body::Busy { text: String::from("Self-tests"), detail: String::from("about 1 second") },
    )
}

/// What the device found at boot; shown briefly before the flow.
pub fn summary(info: &BootInfo) -> View {
    let store = match info.store {
        StoreState::Empty => ("empty", Tone::Normal),
        StoreState::Ok => ("ok", Tone::Good),
        StoreState::Damaged => ("damaged", Tone::Bad),
    };
    let secret = if info.secret_created { "new, in flash" } else { "in flash" };
    let rows: Vec<Row> = alloc::vec![
        pair("Self-tests", String::from("passed"), Tone::Good),
        pair("Stack", format!("{} of {} KiB", info.stack_bytes.div_ceil(1024), info.stack_size / 1024), Tone::Normal),
        pair("Flash store", String::from(store.0), store.1),
        pair("Secret", String::from(secret), Tone::Normal),
        Row::Gap,
        text("Development build: the device", Tone::Dim),
        text("secret is in flash, not OTP.", Tone::Dim),
    ];
    View::new(format!("qoima {}", info.version), Tone::Normal, Body::Rows(rows))
}

/// The device stops here: a self-test failed, or flash or the device
/// secret cannot be used. `lines` are short sentences of at most 33
/// characters.
pub fn halted(title: &str, lines: &[&str]) -> View {
    let mut rows: Vec<Row> = lines.iter().map(|l| text(l, Tone::Normal)).collect();
    rows.push(Row::Gap);
    rows.push(text("Nothing was signed or changed.", Tone::Dim));
    rows.push(text("Unplug the device.", Tone::Dim));
    View::new(title, Tone::Bad, Body::Rows(rows))
}
