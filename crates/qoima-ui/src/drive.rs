//! Pressing buttons from a script.
//!
//! The simulator's `device` command and the tests drive [`App`] through
//! the same debouncing as the firmware: [`Driver`] turns "press Y for 2
//! seconds" into raw levels sampled every [`STEP_MS`].

use crate::app::App;
use crate::card::Card;
use crate::input::{Key, LONG_MS};
use crate::view::{Body, View};
use alloc::string::String;
use qoima_storage::device::{Rng, Store};

/// Sampling period, as in the firmware.
pub const STEP_MS: u32 = 5;

/// An [`App`] with a clock and four scripted buttons.
pub struct Driver<S: Store, C: Card, R: Rng> {
    /// The flow.
    pub app: App<S, C, R>,
    /// The clock, in milliseconds.
    pub now: u32,
    raw: [bool; 4],
    /// How often the flow asked to be drawn.
    pub redraws: usize,
}

impl<S: Store, C: Card, R: Rng> Driver<S, C, R> {
    /// Drives `app`, whose clock started at `now`.
    pub fn new(app: App<S, C, R>, now: u32) -> Self {
        let mut d = Driver { app, now, raw: [false; 4], redraws: 0 };
        d.step();
        d
    }

    /// One sampling period.
    pub fn step(&mut self) {
        self.now = self.now.wrapping_add(STEP_MS);
        self.app.step(self.now, self.raw);
        if self.app.take_redraw() {
            self.redraws += 1;
        }
    }

    /// Lets `ms` pass with the buttons as they are.
    pub fn wait(&mut self, ms: u32) {
        for _ in 0..ms.div_ceil(STEP_MS) {
            self.step();
        }
    }

    /// Holds `key` for `ms`, releases it and waits until the release
    /// has been handled.
    pub fn press(&mut self, key: Key, ms: u32) {
        self.raw[key.index()] = true;
        self.wait(ms);
        self.raw[key.index()] = false;
        self.wait(50);
    }

    /// Presses `key` down and leaves it down for `ms`.
    pub fn hold_down(&mut self, key: Key, ms: u32) {
        self.raw[key.index()] = true;
        self.wait(ms);
    }

    /// Lets go of `key`.
    pub fn release(&mut self, key: Key) {
        self.raw[key.index()] = false;
        self.wait(50);
    }

    /// A short press.
    pub fn click(&mut self, key: Key) {
        self.press(key, 60);
    }

    /// A long press.
    pub fn long(&mut self, key: Key) {
        self.press(key, LONG_MS + 100);
    }

    /// Types `digits` on a PIN screen and holds Y to finish. Fails if the
    /// screen is not a PIN screen or `digits` has something else.
    pub fn enter_pin(&mut self, digits: &str) -> Result<(), &'static str> {
        for c in digits.bytes() {
            if !c.is_ascii_digit() {
                return Err("a PIN has digits only");
            }
            let want = c - b'0';
            let cur = match self.app.view().body {
                Body::Pin { digit, .. } => digit,
                _ => return Err("not a PIN screen"),
            };
            for _ in 0..(want + 10 - cur) % 10 {
                self.click(Key::X);
            }
            self.click(Key::Y);
        }
        self.long(Key::Y);
        Ok(())
    }

    /// The view on screen.
    pub fn view(&self) -> View {
        self.app.view()
    }

    /// The view on screen as text.
    pub fn text(&self) -> String {
        self.app.view().to_text()
    }

    /// The title on screen.
    pub fn title(&self) -> String {
        self.app.view().title.clone()
    }
}
