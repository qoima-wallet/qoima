//! The microSD card, as the flow sees it.
//!
//! The firmware implements [`Card`] with FAT over SPI (`qoima-sd`), the
//! simulator with a directory, the tests with [`MemCard`]. Only files in
//! the top folder are used. On FAT without long names a file such as
//! `payment.psbt` appears as `PAYMEN~1.PSB`; the device lists files whose
//! extension is `PSB` and writes the signed PSBT next to the input as
//! [`signed_name`].

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// Largest PSBT file the device reads. Larger files are refused before
/// any byte is read.
pub const MAX_PSBT_FILE: u32 = 64 * 1024;

/// A file on the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    /// Its short (8.3) name, upper case.
    pub name: String,
    /// Size in bytes.
    pub size: u32,
}

/// Why a card operation failed. None of them leaves the device in a
/// different state: a failed read signs nothing, a failed write only
/// means the signed PSBT is not on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardError {
    /// No card, or it does not answer.
    NoCard,
    /// The card has no FAT file system the device can read.
    Filesystem,
    /// No such file.
    NotFound,
    /// The file is larger than allowed.
    TooLarge {
        /// Its size.
        size: u32,
    },
    /// The card is full.
    Full,
    /// Reading or writing failed part way, for example because the card
    /// was pulled.
    Io,
    /// The file read back differs from what was written.
    Mismatch,
}

impl fmt::Display for CardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CardError::NoCard => f.write_str("no card, or the card does not answer"),
            CardError::Filesystem => f.write_str("the card has no readable FAT file system"),
            CardError::NotFound => f.write_str("the file is not on the card"),
            CardError::TooLarge { size } => {
                write!(f, "the file has {size} bytes; the limit is {} KiB", MAX_PSBT_FILE / 1024)
            }
            CardError::Full => f.write_str("the card is full"),
            CardError::Io => f.write_str("reading or writing the card failed"),
            CardError::Mismatch => f.write_str("the file on the card differs from what was written"),
        }
    }
}

/// Files on a card.
pub trait Card {
    /// The files in the top folder whose extension is `PSB`, sorted by
    /// name, without the signed files this device wrote.
    fn list(&mut self) -> Result<Vec<FileInfo>, CardError>;

    /// The whole of a file. Refuses a file larger than `max` bytes
    /// without reading it.
    fn read(&mut self, name: &str, max: u32) -> Result<Vec<u8>, CardError>;

    /// Writes a file, replacing one of that name, then reads it back and
    /// compares.
    fn write(&mut self, name: &str, data: &[u8]) -> Result<(), CardError>;
}

/// Whether `name` is an unsigned PSBT file to list: extension `PSB`, and
/// not one of our outputs.
pub fn is_input_name(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    match up.rsplit_once('.') {
        Some((stem, "PSB")) => !stem.is_empty() && !stem.ends_with("-S"),
        _ => false,
    }
}

/// The name the signed PSBT gets: the input's stem cut to six characters,
/// then `-S.PSB`. It is still a valid 8.3 name.
pub fn signed_name(input: &str) -> String {
    let up = input.to_ascii_uppercase();
    let stem = up.rsplit_once('.').map_or(up.as_str(), |(s, _)| s);
    let mut out: String = stem.chars().take(6).collect();
    out.push_str("-S.PSB");
    out
}

/// A card in memory, for tests. It can be pulled out, and can fail a
/// write part way.
#[derive(Clone, Debug, Default)]
pub struct MemCard {
    /// Files by name.
    pub files: BTreeMap<String, Vec<u8>>,
    /// Whether a card is inserted.
    pub present: bool,
    /// Whether the file system is damaged.
    pub damaged: bool,
    /// If set, the next write stops after this many bytes, as if the card
    /// had been pulled, and the card is gone afterwards.
    pub pull_after: Option<usize>,
    /// Writes done.
    pub writes: usize,
}

impl MemCard {
    /// An inserted, empty card.
    pub fn new() -> MemCard {
        MemCard { present: true, ..MemCard::default() }
    }

    /// The card with a file added.
    pub fn with(mut self, name: &str, data: &[u8]) -> MemCard {
        self.files.insert(String::from(name), data.to_vec());
        self
    }

    fn check(&self) -> Result<(), CardError> {
        if !self.present {
            return Err(CardError::NoCard);
        }
        if self.damaged {
            return Err(CardError::Filesystem);
        }
        Ok(())
    }
}

impl Card for MemCard {
    fn list(&mut self) -> Result<Vec<FileInfo>, CardError> {
        self.check()?;
        Ok(self
            .files
            .iter()
            .filter(|(n, _)| is_input_name(n))
            .map(|(n, d)| FileInfo { name: n.clone(), size: d.len() as u32 })
            .collect())
    }

    fn read(&mut self, name: &str, max: u32) -> Result<Vec<u8>, CardError> {
        self.check()?;
        let d = self.files.get(name).ok_or(CardError::NotFound)?;
        if d.len() as u64 > max as u64 {
            return Err(CardError::TooLarge { size: d.len() as u32 });
        }
        Ok(d.clone())
    }

    fn write(&mut self, name: &str, data: &[u8]) -> Result<(), CardError> {
        self.check()?;
        self.writes += 1;
        if let Some(n) = self.pull_after.take() {
            self.files.insert(String::from(name), data[..n.min(data.len())].to_vec());
            self.present = false;
            return Err(CardError::Io);
        }
        self.files.insert(String::from(name), data.to_vec());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(is_input_name("PAYMEN~1.PSB"));
        assert!(is_input_name("tx.psb"));
        assert!(!is_input_name("TX-S.PSB"));
        assert!(!is_input_name("TX.TXT"));
        assert!(!is_input_name(".PSB"));
        assert_eq!(signed_name("PAYMEN~1.PSB"), "PAYMEN-S.PSB");
        assert_eq!(signed_name("tx.psb"), "TX-S.PSB");
        assert!(!is_input_name(&signed_name("ABCDEFGH.PSB")));
    }
}
