//! Auto-repeat and held-key tracking for hardware keyboards.

use crate::Mods;
use crate::machine::{Attempt, Effects, Seq};

use super::{HID_KEYBOARD_LEFT_ALT, HID_KEYBOARD_RIGHT_ALT, MappedKey};

/// Standard iPadOS/macOS initial delay before a held hardware key begins repeating (400 ms).
pub(crate) const KEY_REPEAT_DELAY_SECS: f64 = 0.4;
/// Standard iPadOS/macOS repeat interval while a hardware key remains held (50 ms, 20 keys/s).
pub(crate) const KEY_REPEAT_INTERVAL_SECS: f64 = 0.05;

/// Maximum simultaneously held hardware keys tracked per `RuneView`.
const MAX_HELD_KEYS: usize = 16;

/// Explicit state machine for iOS hardware key auto-repeat.
///
/// UIKit's `pressesBegan:withEvent:` does not synthesize repeat events while a hardware key stays
/// held; this machine arms an initial delay (`KEY_REPEAT_DELAY_SECS`), then emits repeated presses
/// every `KEY_REPEAT_INTERVAL_SECS` fenced by a monotonic [`Attempt`] token so stale main-queue
/// timers after release, focus loss, or backgrounding are ignored.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum RepeatState {
    /// No hardware key is currently repeating.
    #[default]
    Idle,
    /// `key` is held and will repeat when `attempt` fires.
    Holding {
        key: MappedKey,
        attempt: Attempt,
    },
}

/// Input events for [`step_repeat`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RepeatEvent {
    /// A hardware key went down.
    Press(MappedKey),
    /// A hardware key went up or was cancelled.
    Release(MappedKey),
    /// Modifier flags changed while keys may be held (`pressesChanged:withEvent:`).
    ModifiersChanged(Mods),
    /// A scheduled repeat timer fired.
    Timer(Attempt),
    /// View backgrounded, detached, or destroyed; cancel any active repeat.
    Cancel,
}

/// Declarative effects produced by [`step_repeat`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RepeatEffect {
    /// Deliver a repeated key press to the runtime (`repeat: true`).
    EmitRepeat(MappedKey),
    /// Arm a one-shot timer on the main queue for `attempt` after `secs`.
    Schedule { attempt: Attempt, secs: f64 },
}

/// Advances the iOS hardware key-repeat state machine by one [`RepeatEvent`].
pub(crate) fn step_repeat(
    seq: &mut Seq,
    state: &mut RepeatState,
    event: RepeatEvent,
) -> Effects<RepeatEffect> {
    match event {
        RepeatEvent::Press(key) => {
            if !key.repeats {
                return Effects::none();
            }
            let attempt = seq.next();
            *state = RepeatState::Holding { key, attempt };
            Effects::one(RepeatEffect::Schedule {
                attempt,
                secs: KEY_REPEAT_DELAY_SECS,
            })
        }
        RepeatEvent::Release(released) => {
            if let RepeatState::Holding { key, .. } = state
                && (released.is_modifier || key.same_key(&released))
            {
                *state = RepeatState::Idle;
            }
            Effects::none()
        }
        RepeatEvent::ModifiersChanged(next_mods) => {
            if let RepeatState::Holding { key, .. } = state
                && key.mods != next_mods
            {
                *state = RepeatState::Idle;
            }
            Effects::none()
        }
        RepeatEvent::Timer(attempt) => {
            let RepeatState::Holding { key, attempt: armed } = state else {
                return Effects::none();
            };
            if *armed != attempt {
                return Effects::none();
            }
            let repeated = key.clone();
            let next_attempt = seq.next();
            *armed = next_attempt;
            Effects::two(
                RepeatEffect::EmitRepeat(repeated),
                RepeatEffect::Schedule {
                    attempt: next_attempt,
                    secs: KEY_REPEAT_INTERVAL_SECS,
                },
            )
        }
        RepeatEvent::Cancel => {
            *state = RepeatState::Idle;
            Effects::none()
        }
    }
}

/// Bitmask of held left/right Option (Alt) keys observed via USB HID usage codes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeldAlt(u8);

impl HeldAlt {
    const LEFT: u8 = 0b01;
    const RIGHT: u8 = 0b10;

    #[inline]
    const fn bit_for_hid(hid_usage: isize) -> u8 {
        match hid_usage {
            HID_KEYBOARD_LEFT_ALT => Self::LEFT,
            HID_KEYBOARD_RIGHT_ALT => Self::RIGHT,
            _ => 0,
        }
    }

    #[inline]
    pub(crate) const fn has_left(self) -> bool {
        (self.0 & Self::LEFT) != 0
    }

    #[inline]
    pub(crate) const fn has_right(self) -> bool {
        (self.0 & Self::RIGHT) != 0
    }
}

/// Tracks active pressed hardware keys (by HID usage) so backgrounding, detaching, or destroying
/// a `RuneView` emits `KeysLost` only when hardware keys or modifiers are actually held.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeldKeys {
    usages: Vec<isize>,
    had_mods: bool,
    alt: HeldAlt,
}

impl HeldKeys {
    pub(crate) fn press(&mut self, hid_usage: isize, mods: Mods) {
        if mods != Mods::default() {
            self.had_mods = true;
        }
        if mods.alt {
            self.alt.0 |= HeldAlt::bit_for_hid(hid_usage);
        } else {
            self.alt = HeldAlt(0);
        }
        if hid_usage != 0 && !self.usages.contains(&hid_usage) && self.usages.len() < MAX_HELD_KEYS {
            self.usages.push(hid_usage);
        }
    }

    pub(crate) fn release(&mut self, hid_usage: isize, mods: Mods) {
        if let Some(pos) = self.usages.iter().position(|&u| u == hid_usage) {
            self.usages.swap_remove(pos);
        }
        self.had_mods = mods != Mods::default();
        self.alt.0 &= !HeldAlt::bit_for_hid(hid_usage);
        if !mods.alt {
            self.alt = HeldAlt(0);
        }
    }

    pub(crate) fn note_mods(&mut self, mods: Mods) {
        self.had_mods = mods != Mods::default();
        if !mods.alt {
            self.alt = HeldAlt(0);
        }
    }

    /// Returns which Option (Alt) key sides are currently tracked as held.
    #[inline]
    pub(crate) const fn held_alt(&self) -> HeldAlt {
        self.alt
    }

    /// Clears all tracked keys and returns `true` if any key or modifier was held.
    pub(crate) fn clear_any(&mut self) -> bool {
        let had = !self.usages.is_empty() || self.had_mods || self.alt.0 != 0;
        self.usages.clear();
        self.had_mods = false;
        self.alt = HeldAlt(0);
        had
    }
}
