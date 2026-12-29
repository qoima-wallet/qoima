//! The screens and buttons of the qoima device.
//!
//! The firmware and the simulator run the same code from here:
//!
//! - [`input`] turns raw button levels into debounced presses, clicks and
//!   long presses;
//! - [`app`] is the device's state machine: setup, PIN entry, the review
//!   and signing flow, the vault and wiping. It builds a [`view::View`]
//!   for every state;
//! - [`layout`] wraps and pages the review screens of `qoima-core` so
//!   every output keeps its full address on one page;
//! - [`draw`] paints a view on any `embedded-graphics` target of
//!   320x240 pixels, and [`strip`] does it a band of rows at a time, so the
//!   firmware needs 15 KiB for pixels instead of a 150 KiB framebuffer;
//! - [`qr`] animates the signed PSBT as BC-UR QR codes sized for the
//!   2.0" screen;
//! - [`card`] is the interface to the microSD card;
//! - [`drive`] presses buttons from a script, for the simulator and the
//!   tests.
//!
//! The only third-party code here is `embedded-graphics`, for fonts and
//! shapes. Keys, PINs and signatures go through `qoima-storage` and
//! `qoima-core`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod boot;
pub mod card;
pub mod draw;
pub mod drive;
pub mod input;
pub mod layout;
pub mod qr;
pub mod strip;
pub mod view;

pub use app::{App, Config};
pub use input::{Buttons, Event, Key};
pub use layout::{HEIGHT, WIDTH};
pub use view::View;
