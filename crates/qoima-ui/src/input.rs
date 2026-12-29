//! The four buttons: debouncing, clicks and long presses.
//!
//! The firmware samples the GPIO pins every few milliseconds and the
//! simulator replays scripted presses; both feed the raw levels into the
//! same [`Buttons`], so the events the flow sees are the same.

/// One of the four buttons of the Pico Display Pack. Held in landscape
/// with the display facing you, A and B are on the left (A on top), X and
/// Y on the right (X on top).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// Top left.
    A,
    /// Bottom left.
    B,
    /// Top right.
    X,
    /// Bottom right.
    Y,
}

impl Key {
    /// All keys, in the order of [`Buttons::update`]'s raw levels.
    pub const ALL: [Key; 4] = [Key::A, Key::B, Key::X, Key::Y];

    /// Position in [`Key::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    /// The letter printed next to the button.
    pub fn letter(self) -> &'static str {
        match self {
            Key::A => "A",
            Key::B => "B",
            Key::X => "X",
            Key::Y => "Y",
        }
    }
}

/// A raw level must stay the same this long before it counts.
pub const DEBOUNCE_MS: u32 = 20;

/// A press held this long is a long press.
pub const LONG_MS: u32 = 800;

/// What happened to a button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// It went down (after debouncing).
    Press(Key),
    /// It came up.
    Release(Key),
    /// It went down and came up before [`LONG_MS`]. Comes right after the
    /// [`Event::Release`].
    Click(Key),
    /// It has been held for [`LONG_MS`]; sent once, while still held. No
    /// [`Event::Click`] follows.
    Long(Key),
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    raw: bool,
    raw_since: u32,
    down: bool,
    down_at: u32,
    long_sent: bool,
}

/// Debounced state of the four buttons.
#[derive(Clone, Debug, Default)]
pub struct Buttons {
    keys: [State; 4],
}

impl Buttons {
    /// All buttons up.
    pub fn new() -> Buttons {
        Buttons::default()
    }

    /// Feeds the raw levels (`true` = pressed) sampled at `now`
    /// milliseconds, in the order of [`Key::ALL`]. Calls `emit` for each
    /// event, in order. Times wrap around after about 49 days.
    pub fn update(&mut self, now: u32, raw: [bool; 4], mut emit: impl FnMut(Event)) {
        for (k, (s, level)) in self.keys.iter_mut().zip(raw).enumerate() {
            let key = Key::ALL[k];
            if level != s.raw {
                s.raw = level;
                s.raw_since = now;
            }
            if s.raw != s.down && now.wrapping_sub(s.raw_since) >= DEBOUNCE_MS {
                s.down = s.raw;
                if s.down {
                    s.down_at = now;
                    s.long_sent = false;
                    emit(Event::Press(key));
                } else {
                    emit(Event::Release(key));
                    if !s.long_sent {
                        emit(Event::Click(key));
                    }
                }
            }
            if s.down && !s.long_sent && now.wrapping_sub(s.down_at) >= LONG_MS {
                s.long_sent = true;
                emit(Event::Long(key));
            }
        }
    }

    /// Whether `key` is down (debounced).
    pub fn is_down(&self, key: Key) -> bool {
        self.keys[key.index()].down
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn run(samples: &[(u32, [bool; 4])]) -> Vec<(u32, Event)> {
        let mut b = Buttons::new();
        let mut out = Vec::new();
        for &(t, raw) in samples {
            b.update(t, raw, |e| out.push((t, e)));
        }
        out
    }

    fn y(level: bool) -> [bool; 4] {
        [false, false, false, level]
    }

    #[test]
    fn bounces_shorter_than_the_debounce_time_are_ignored() {
        let mut s = Vec::new();
        // Contact bounce: toggles every 3 ms for 15 ms, then nothing.
        for t in (0..15).step_by(3) {
            s.push((t, y(t % 2 == 0)));
        }
        for t in (15..100).step_by(5) {
            s.push((t, y(false)));
        }
        assert!(run(&s).is_empty());
    }

    #[test]
    fn a_short_press_is_a_click() {
        let mut s = Vec::new();
        for t in (0..300).step_by(5) {
            s.push((t, y((10..200).contains(&t))));
        }
        let ev: Vec<Event> = run(&s).into_iter().map(|(_, e)| e).collect();
        assert_eq!(ev, [Event::Press(Key::Y), Event::Release(Key::Y), Event::Click(Key::Y)]);
    }

    #[test]
    fn a_long_press_is_reported_once_while_held() {
        let mut s = Vec::new();
        for t in (0..2000).step_by(5) {
            s.push((t, y((10..1500).contains(&t))));
        }
        let ev = run(&s);
        let kinds: Vec<Event> = ev.iter().map(|(_, e)| *e).collect();
        assert_eq!(kinds, [Event::Press(Key::Y), Event::Long(Key::Y), Event::Release(Key::Y)]);
        let press = ev[0].0;
        assert!(ev[1].0 - press >= LONG_MS && ev[1].0 - press < LONG_MS + 10);
    }

    #[test]
    fn keys_are_independent() {
        let mut s = Vec::new();
        for t in (0..400).step_by(5) {
            s.push((t, [(0..100).contains(&t), false, (50..300).contains(&t), false]));
        }
        let ev: Vec<Event> = run(&s).into_iter().map(|(_, e)| e).collect();
        assert_eq!(
            ev,
            [
                Event::Press(Key::A),
                Event::Press(Key::X),
                Event::Release(Key::A),
                Event::Click(Key::A),
                Event::Release(Key::X),
                Event::Click(Key::X),
            ]
        );
    }

    #[test]
    fn time_may_wrap_around() {
        let start = u32::MAX - 100;
        let mut s = Vec::new();
        for i in 0..80u32 {
            let t = start.wrapping_add(i * 5);
            s.push((t, y((2..40).contains(&i))));
        }
        let ev: Vec<Event> = run(&s).into_iter().map(|(_, e)| e).collect();
        assert_eq!(ev, [Event::Press(Key::Y), Event::Release(Key::Y), Event::Click(Key::Y)]);
    }
}
