//! X11 autorepeat filter for grabbed shortcuts. Without detectable autorepeat the server sends
//! each repeat as a KeyRelease and a KeyPress with the same timestamp; with it, as KeyPresses
//! with no release between. Either way only the first press of a hold fires, and the real
//! release emits once after either a differing event arrives or the short repeat-flush deadline
//! expires with no matching repeat press.

use crate::machine::Effects;

/// The keys a hold has down, and the release waiting to see whether a repeat follows it.
#[derive(Default)]
#[doc(hidden)] pub enum Held {
    /// No key is down and no release waits.
    #[default]
    Up,
    /// These keys are down, the first one having started the active grab.
    Down { keys: Vec<u8> },
    /// `code` was released at `time`; the next event or flush deadline says whether a repeat
    /// follows it.
    AwaitingRepeat { keys: Vec<u8>, code: u8, time: u32 },
}

impl Held {
    /// True while a KeyRelease is buffered waiting to rule out an immediate synthetic repeat.
    #[cfg_attr(not(all(target_os = "linux", feature = "x11")), allow(dead_code))]
    #[doc(hidden)] pub fn awaiting_repeat(&self) -> bool {
        matches!(self, Self::AwaitingRepeat { .. })
    }
}

/// A grabbed key the server reported, or the short repeat-pair flush timeout firing.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum Event {
    Press { code: u8, time: u32 },
    Release { code: u8, time: u32 },
    /// No matching repeat KeyPress arrived within the flush window, so the buffered release is real.
    Flush,
}

/// What a transition asks its caller to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// This press starts a hold for `code`, so the shortcut fires `Pressed`.
    Press(u8),
    /// A held key `code` was genuinely released (not an autorepeat pair), so emit `Released`.
    Release(u8),
}

/// The hold after `event`, and what the caller carries out.
#[doc(hidden)] pub fn step(state: &mut Held, event: Event) -> Effects<Effect> {
    match event {
        Event::Press { code, time } => {
            let mut effects = Effects::none();
            let mut keys = match std::mem::take(state) {
                Held::Up => Vec::new(),
                Held::Down { keys } => keys,
                // A release with this press's own timestamp is the repeat itself: the key stayed
                // down, and the release is spent rather than emitted.
                Held::AwaitingRepeat { keys, code: released, time: released_at } if (released, released_at) == (code, time) => {
                    *state = held(keys);
                    return Effects::none();
                }
                Held::AwaitingRepeat { keys, code: released, .. } => {
                    if keys.contains(&released) {
                        effects.push(Effect::Release(released));
                    }
                    forget(keys, released)
                }
            };
            if keys.contains(&code) {
                *state = held(keys);
                return effects;
            }
            keys.push(code);
            *state = Held::Down { keys };
            effects.push(Effect::Press(code));
            effects
        }
        Event::Release { code, time } => {
            let mut effects = Effects::none();
            let keys = match std::mem::take(state) {
                Held::Up => Vec::new(),
                Held::Down { keys } => keys,
                Held::AwaitingRepeat { keys, code: released, .. } => {
                    if keys.contains(&released) {
                        effects.push(Effect::Release(released));
                    }
                    forget(keys, released)
                }
            };
            *state = Held::AwaitingRepeat { keys, code, time };
            effects
        }
        Event::Flush => match std::mem::take(state) {
            Held::AwaitingRepeat { keys, code: released, .. } => {
                let mut effects = Effects::none();
                if keys.contains(&released) {
                    effects.push(Effect::Release(released));
                }
                *state = held(forget(keys, released));
                effects
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
    }
}

/// A hold with these keys down, or `Up` when there are none.
fn held(keys: Vec<u8>) -> Held {
    if keys.is_empty() { Held::Up } else { Held::Down { keys } }
}

/// The first key down started the active grab, which ends with its release; keys pressed
/// during the grab send their releases elsewhere, so they are forgotten with it.
fn forget(mut keys: Vec<u8>, released: u8) -> Vec<u8> {
    if keys.first() == Some(&released) { keys.clear(); } else { keys.retain(|&c| c != released); }
    keys
}

#[cfg(test)]
mod tests {
    use super::{Effect, Event, Held, step};

    fn run(r: &mut Held, event: Event) -> Vec<Effect> {
        step(r, event).into_iter().collect()
    }

    #[test]
    fn a_held_key_fires_once_and_emits_release_in_either_autorepeat_mode() {
        let mut r = Held::default();
        // Release/press pairs with matching timestamps are filtered out.
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 10 }), vec![Effect::Press(38)]);
        assert_eq!(run(&mut r, Event::Release { code: 38, time: 40 }), vec![]);
        assert!(r.awaiting_repeat());
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 40 }), vec![]);
        assert!(!r.awaiting_repeat());
        assert_eq!(run(&mut r, Event::Release { code: 38, time: 70 }), vec![]);
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 70 }), vec![]);
        // Real release settles when flushed or when a later press arrives with a new timestamp.
        assert_eq!(run(&mut r, Event::Release { code: 38, time: 90 }), vec![]);
        assert_eq!(run(&mut r, Event::Flush), vec![Effect::Release(38)]);
        assert!(!r.awaiting_repeat());
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 300 }), vec![Effect::Press(38)]);
        // Detectable autorepeat: presses without releases.
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 330 }), vec![]);
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 360 }), vec![]);
        assert_eq!(run(&mut r, Event::Release { code: 38, time: 400 }), vec![]);
        assert_eq!(
            run(&mut r, Event::Press { code: 39, time: 410 }),
            vec![Effect::Release(38), Effect::Press(39)],
            "another key settles the earlier release before firing its own press"
        );
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 420 }), vec![Effect::Press(38)]);
    }

    #[test]
    fn rapid_repress_after_release_emits_release_then_press() {
        let mut r = Held::default();
        assert_eq!(run(&mut r, Event::Press { code: 65, time: 10 }), vec![Effect::Press(65)]);
        assert_eq!(run(&mut r, Event::Release { code: 65, time: 50 }), vec![]);
        assert_eq!(
            run(&mut r, Event::Press { code: 65, time: 55 }),
            vec![Effect::Release(65), Effect::Press(65)]
        );
    }

    #[test]
    fn keys_pressed_during_a_grab_are_forgotten_when_the_grab_key_is_released() {
        let mut r = Held::default();
        assert_eq!(run(&mut r, Event::Press { code: 65, time: 10 }), vec![Effect::Press(65)]);
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 20 }), vec![Effect::Press(38)]);
        assert_eq!(run(&mut r, Event::Release { code: 65, time: 30 }), vec![]);
        assert_eq!(run(&mut r, Event::Flush), vec![Effect::Release(65)]);
        assert_eq!(run(&mut r, Event::Press { code: 38, time: 400 }), vec![Effect::Press(38)]);
        assert_eq!(run(&mut r, Event::Press { code: 65, time: 410 }), vec![Effect::Press(65)]);
    }
}
