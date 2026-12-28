//! The animated QR codes: every part of payloads up to the file limit
//! fits version 9 at 4 pixels per module, and frames rendered to pixels
//! decode with an independent reader (rqrr) back to the payload.

use qoima_transport::qr::QrCode;
use qoima_transport::{registry, ur};
use qoima_ui::qr::{Anim, MAX_VERSION, MIN_MODULE_PX, module_px};
use qoima_ui::strip::Frame;
use qoima_ui::view::{Body, Tone, View};
use qoima_ui::{HEIGHT, WIDTH};

fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[test]
fn every_part_fits_version_9_at_4_pixels() {
    let mut checked = 0;
    for (i, len) in [40usize, 110, 111, 500, 2_000, 10_000, 65_536].into_iter().enumerate() {
        let cbor = registry::psbt_to_cbor(&payload(len, i as u64 + 1));
        let mut a = Anim::new(registry::CRYPTO_PSBT, &cbor).unwrap();
        let first = a.code().version();
        // The first pass, then mixed parts well past it.
        let frames = (a.parts() * 2 + 20).min(1500);
        for _ in 0..frames {
            assert!(a.code().version() <= MAX_VERSION, "{len} bytes: version {}", a.code().version());
            assert!(a.code().version() >= first, "the code shrank");
            assert!(a.px() >= MIN_MODULE_PX);
            assert!((a.code().size() as u32 + 4) * a.px() <= HEIGHT);
            a.advance().unwrap();
            checked += 1;
        }
    }
    assert_eq!(module_px(53), 4);
    eprintln!("QOIMA-TALLY|Screens|UR parts within QR version 9 at 4 px per module|{checked}");
}

fn read_qr(f: &Frame) -> String {
    let rgb = f.to_rgb8();
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(WIDTH as usize, HEIGHT as usize, |x, y| {
        let i = (y * WIDTH as usize + x) * 3;
        ((rgb[i] as u16 + rgb[i + 1] as u16 + rgb[i + 2] as u16) / 3) as u8
    });
    let grids = img.detect_grids();
    assert_eq!(grids.len(), 1, "expected one code on screen");
    grids[0].decode().expect("rqrr could not decode the frame").1
}

fn view_of(code: &QrCode, px: u32) -> View {
    View::new("Signed", Tone::Good, Body::Qr { code: code.clone(), px, caption: String::from("test") })
}

#[test]
fn rendered_frames_decode_back_to_the_payload() {
    let mut decoded = 0;
    for (i, len) in [60usize, 700, 3_000].into_iter().enumerate() {
        let cbor = registry::psbt_to_cbor(&payload(len, 99 + i as u64));
        let mut a = Anim::new(registry::CRYPTO_PSBT, &cbor).unwrap();
        let mut dec = ur::Decoder::new();
        let mut n = 0;
        while !dec.is_complete() {
            let frame = Frame::by_strips(&view_of(a.code(), a.px()), 24);
            let text = read_qr(&frame);
            assert!(text.eq_ignore_ascii_case(a.text()));
            dec.receive(&text.to_ascii_lowercase()).unwrap();
            a.advance().unwrap();
            n += 1;
            decoded += 1;
            assert!(n < a.parts() * 3 + 10);
        }
        let (t, got) = dec.result().unwrap().unwrap();
        assert_eq!(t, registry::CRYPTO_PSBT);
        assert_eq!(got, cbor.as_slice());
    }
    eprintln!("QOIMA-TALLY|Screens|rendered QR frames decoded by rqrr|{decoded}");
}
