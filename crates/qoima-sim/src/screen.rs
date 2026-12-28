//! `qoima-sim device`: the device's own screens and buttons, from
//! `qoima-ui`, driven by a script of button presses. A directory stands
//! in for the microSD card and screenshots are written as PNG files.

use crate::store::FileStore;
use crate::{Args, Global, Io, SimError, device_secret, drbg, err, png};
use qoima_core::Network;
use qoima_storage::device::{Device, Settings};
use qoima_storage::format::KdfParams;
use qoima_ui::card::{Card, CardError, FileInfo, is_input_name};
use qoima_ui::drive::Driver;
use qoima_ui::input::Key;
use qoima_ui::strip::Frame;
use qoima_ui::{App, Config, HEIGHT, WIDTH};
use std::path::PathBuf;

/// A directory as the card. Like the device, it lists files named
/// `NAME.PSB` in the top folder.
pub struct DirCard {
    dir: PathBuf,
}

impl DirCard {
    /// The card in `dir`; a missing directory is a missing card.
    pub fn new(dir: PathBuf) -> DirCard {
        DirCard { dir }
    }
}

impl Card for DirCard {
    fn list(&mut self) -> Result<Vec<FileInfo>, CardError> {
        let rd = std::fs::read_dir(&self.dir).map_err(|_| CardError::NoCard)?;
        let mut files = Vec::new();
        for e in rd {
            let e = e.map_err(|_| CardError::Io)?;
            let Ok(name) = e.file_name().into_string() else { continue };
            let meta = e.metadata().map_err(|_| CardError::Io)?;
            if meta.is_file() && is_input_name(&name) {
                files.push(FileInfo { name, size: meta.len().min(u32::MAX as u64) as u32 });
            }
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }

    fn read(&mut self, name: &str, max: u32) -> Result<Vec<u8>, CardError> {
        let path = self.dir.join(name);
        let meta = std::fs::metadata(&path).map_err(|_| CardError::NotFound)?;
        if meta.len() > max as u64 {
            return Err(CardError::TooLarge { size: meta.len().min(u32::MAX as u64) as u32 });
        }
        std::fs::read(&path).map_err(|_| CardError::Io)
    }

    fn write(&mut self, name: &str, data: &[u8]) -> Result<(), CardError> {
        if !self.dir.is_dir() {
            return Err(CardError::NoCard);
        }
        let path = self.dir.join(name);
        std::fs::write(&path, data).map_err(|_| CardError::Io)?;
        match std::fs::read(&path) {
            Ok(back) if back == data => Ok(()),
            Ok(_) => Err(CardError::Mismatch),
            Err(_) => Err(CardError::Io),
        }
    }
}

fn key(s: &str) -> Result<Key, SimError> {
    match s {
        "a" | "A" => Ok(Key::A),
        "b" | "B" => Ok(Key::B),
        "x" | "X" => Ok(Key::X),
        "y" | "Y" => Ok(Key::Y),
        _ => err(format!("device: no button {s}; use a, b, x or y")),
    }
}

fn ms(s: &str) -> Result<u32, SimError> {
    s.parse().map_err(|_| SimError(format!("device: {s} is not a number of milliseconds")))
}

/// Usage of the `device` command.
pub const DEVICE_USAGE: &str = "\
device [--card DIR] [--shots DIR] [--kdf device|test]
  Runs the device's screens. Reads commands, one per line:
    click KEY | long KEY | hold KEY MS   press a button (a, b, x, y)
    wait MS                              let time pass
    pin DIGITS                           type a PIN on a PIN screen
    shot NAME                            save the screen as DIR/NAME.png
  and prints the screen as text after each one. The card is DIR/card
  unless --card is given; it holds unsigned PSBTs named NAME.PSB.
";

pub(crate) fn run_device(g: &Global, a: &mut Args, io: &mut Io<'_>) -> Result<(), SimError> {
    let card_dir = a.value("--card")?.map(PathBuf::from).unwrap_or_else(|| g.dir.join("card"));
    let shots = a.value("--shots")?.map(PathBuf::from);
    let settings = match a.value("--kdf")?.as_deref() {
        None | Some("device") => Settings::DEVICE,
        // Fast and weak, for automated tests only.
        Some("test") => Settings { kdf: KdfParams { m_cost: 64, t_cost: 1, lanes: 1 }, ..Settings::DEVICE },
        Some(k) => return err(format!("unknown --kdf: {k}")),
    };
    a.done()?;
    let store = FileStore::open(&g.dir)?;
    let secret = device_secret(&g.dir, true)?;
    let cfg = Config {
        networks: vec![Network::Regtest, Network::Signet, Network::Testnet],
        settings,
        secret_in_flash: false,
    };
    let app = App::new(Device::new(store), DirCard::new(card_dir), drbg()?, secret, cfg, 0);
    let mut d = Driver::new(app, 0);
    io.print(&d.text())?;
    while let Some(line) = io.read_line()? {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            [] => continue,
            [w, ..] if w.starts_with('#') => continue,
            ["click", k] => d.click(key(k)?),
            ["long", k] => d.long(key(k)?),
            ["hold", k, t] => d.press(key(k)?, ms(t)?),
            ["wait", t] => d.wait(ms(t)?),
            ["pin", digits] => d.enter_pin(digits).map_err(|e| SimError(format!("device: {e}")))?,
            ["shot", name] => {
                let Some(dir) = &shots else { return err("device: shot needs --shots DIR") };
                if name.contains(['/', '\\']) || name.starts_with('.') {
                    return err("device: a shot name is a plain file name");
                }
                std::fs::create_dir_all(dir)?;
                let rgb = Frame::of(&d.view()).to_rgb8();
                std::fs::write(dir.join(format!("{name}.png")), png::encode_rgb(WIDTH, HEIGHT, &rgb))?;
                continue;
            }
            _ => return err(format!("device: unknown command: {}", words.join(" "))),
        }
        io.print(&d.text())?;
    }
    Ok(())
}
