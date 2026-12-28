//! Animated BC-UR QR codes for the 2.0" screen.
//!
//! The panel is 320x240 on a 2.0" diagonal, about 0.127 mm per pixel. With
//! at least 4 pixels per module a module is 0.5 mm, which a phone camera
//! resolves at 10 to 20 cm. The code with a quiet zone of two modules
//! must fit the 240-pixel height with a little margin, [`MAX_SIDE`], so at
//! 4 pixels per module the largest version is 9 (53 modules, 57 with the
//! quiet zone: 228 pixels). Each frame carries one UR part of at most
//! [`FRAGMENT_LEN`] payload bytes, which keeps every part within version 9
//! at error correction level L in alphanumeric mode. A test encodes
//! thousands of parts to check that, and decodes rendered frames with an
//! independent QR reader.

use alloc::format;
use alloc::string::String;
use qoima_transport::qr::{EcLevel, Options, QrCode, QrError};
use qoima_transport::ur;

/// Payload bytes per UR part.
pub const FRAGMENT_LEN: usize = 110;
/// Largest QR version used.
pub const MAX_VERSION: u8 = 9;
/// Side of the code with its quiet zone, at most, in pixels.
pub const MAX_SIDE: u32 = 228;
/// Smallest module size in pixels.
pub const MIN_MODULE_PX: u32 = 4;
/// Time each frame stays on screen.
pub const FRAME_MS: u32 = 250;

/// Pixels per module for a code of `size` modules: as large as fits in
/// [`MAX_SIDE`] with a two-module quiet zone, at most 8.
pub fn module_px(size: usize) -> u32 {
    (MAX_SIDE / (size as u32 + 4)).clamp(1, 8)
}

fn encode(text: &str, min_version: u8) -> Result<QrCode, QrError> {
    // Upper case lets the code use alphanumeric mode.
    let opts = Options { ec: EcLevel::Low, min_version, max_version: MAX_VERSION, mask: None };
    QrCode::encode_text(&text.to_ascii_uppercase(), opts)
}

/// A UR payload shown as a sequence of QR codes.
#[derive(Clone, Debug)]
pub struct Anim {
    enc: ur::Encoder,
    code: QrCode,
    text: String,
    frame: usize,
    parts: usize,
}

impl Anim {
    /// The first frame of `cbor` as UR type `ur_type`. `cbor` must not be
    /// empty.
    pub fn new(ur_type: &str, cbor: &[u8]) -> Result<Anim, QrError> {
        let mut enc = ur::Encoder::new(ur_type, cbor, FRAGMENT_LEN);
        let parts = enc.seq_len();
        let text = enc.next_part();
        let code = encode(&text, 1)?;
        Ok(Anim { enc, code, text, frame: 1, parts })
    }

    /// Moves to the next frame. A single-part UR stays as it is. Later
    /// frames use at least the first frame's version, so the code keeps
    /// its size.
    pub fn advance(&mut self) -> Result<(), QrError> {
        if self.parts == 1 {
            return Ok(());
        }
        let text = self.enc.next_part();
        self.code = encode(&text, self.code.version())?;
        self.text = text;
        self.frame += 1;
        Ok(())
    }

    /// The code on screen.
    pub fn code(&self) -> &QrCode {
        &self.code
    }

    /// The UR text of the code on screen.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Pixels per module.
    pub fn px(&self) -> u32 {
        module_px(self.code.size())
    }

    /// Number of parts the payload was split into.
    pub fn parts(&self) -> usize {
        self.parts
    }

    /// Frames shown so far, counting the current one.
    pub fn frame(&self) -> usize {
        self.frame
    }

    /// A caption: how many parts, and which frame.
    pub fn caption(&self) -> String {
        if self.parts == 1 { String::from("1 part") } else { format!("{} parts, frame {}", self.parts, self.frame) }
    }
}
