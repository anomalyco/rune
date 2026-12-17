//! Pending dead-key / compose cancellation state machine for hosts whose XKB
//! compose layer does not report pending dead keys through `Ime::Preedit`.
//!
//! On Linux (Wayland and X11 via winit's XKB backend), pressing a dead key
//! (`'` under `us(intl)`, `AltGr+3` under `cn(altgr-pinyin)`) enters
//! `XKB_COMPOSE_COMPOSING` and emits `Key::Dead(...)` with no `Ime::Preedit`.
//! A subsequent `Escape` press cancels the compose sequence inside XKB, yet
//! winit still emits `Key::Named(NamedKey::Escape)`. Tracking the pending
//! dead-key state lets the host swallow that cancelling `Escape` press (plus
//! its auto-repeats and matching release) so it does not reach `on_input_key`,
//! `on_key`, `on_key_up`, or `TextEdit`, while leaving ordinary `Escape`
//! presses untouched.

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::keyboard::{Key as WKey, NamedKey};

use crate::machine::Effects;

/// Pending dead-key / compose cancellation phase for one host window or overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub enum State {
    /// No dead-key sequence is pending.
    #[default]
    Idle,
    /// A dead key (or Compose / `Multi_key`) is pending and awaiting a follow-up key.
    Pending,
    /// An `Escape` press cancelled a `Pending` dead key; swallow its auto-repeats
    /// and matching release so no orphan `Key::Escape` reaches logical handlers.
    SwallowingEscape,
}

/// Classified keyboard or lifecycle input for [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub enum Event {
    /// A non-repeat key press started or continued a dead-key / Compose sequence
    /// (no printable text was produced).
    DeadKeyPress,
    /// A modifier or lock key press (ignored by XKB compose).
    ModifierPress,
    /// An `Escape` key press.
    EscapePress { repeat: bool },
    /// An `Escape` key release.
    EscapeRelease,
    /// Any other non-modifier key press (completes or cancels any pending dead key).
    OtherPress { repeat: bool },
    /// Any non-Escape key release.
    OtherRelease,
    /// Focus change, blur/IME reset, IME event, hide, or window teardown.
    Reset,
}

/// Decision emitted by [`step`] for the current key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub enum Effect {
    /// Swallow this `Escape` press, auto-repeat, or release from logical key
    /// routing (`on_input_key`, `on_key`, `on_key_up`, `TextEdit`, and unhandled
    /// window/menu actions).
    SwallowEscape,
}

/// Classifies a winit logical key event (with whether it carried printable text)
/// into a [`Event`].
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos")))), allow(dead_code))]
#[doc(hidden)] pub fn classify(
    logical: &WKey,
    has_printable_text: bool,
    pressed: bool,
    repeat: bool,
) -> Event {
    if !pressed {
        return if matches!(logical, WKey::Named(NamedKey::Escape)) {
            Event::EscapeRelease
        } else {
            Event::OtherRelease
        };
    }
    match logical {
        WKey::Named(NamedKey::Escape) => Event::EscapePress { repeat },
        WKey::Named(n) if is_modifier_named(*n) => Event::ModifierPress,
        WKey::Dead(_) if !repeat && !has_printable_text => Event::DeadKeyPress,
        WKey::Named(NamedKey::Compose) if !repeat && !has_printable_text => Event::DeadKeyPress,
        _ => Event::OtherPress { repeat },
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos")))), allow(dead_code))]
fn is_modifier_named(n: NamedKey) -> bool {
    matches!(
        n,
        NamedKey::Shift
            | NamedKey::Control
            | NamedKey::Alt
            | NamedKey::AltGraph
            | NamedKey::Super
            | NamedKey::Meta
            | NamedKey::Hyper
            | NamedKey::CapsLock
            | NamedKey::NumLock
            | NamedKey::ScrollLock
            | NamedKey::Fn
            | NamedKey::FnLock
            | NamedKey::Symbol
            | NamedKey::SymbolLock
            | NamedKey::ModeChange
            | NamedKey::GroupNext
            | NamedKey::GroupPrevious
            | NamedKey::GroupFirst
            | NamedKey::GroupLast
    )
}

/// Advances `state` for `event` and returns any cancellation effect.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (_, Event::Reset) => {
            *state = State::Idle;
            Effects::none()
        }
        (_, Event::DeadKeyPress) => {
            *state = State::Pending;
            Effects::none()
        }
        (State::Pending, Event::EscapePress { repeat: false }) => {
            *state = State::SwallowingEscape;
            Effects::one(Effect::SwallowEscape)
        }
        (State::Pending, Event::EscapePress { repeat: true }) => {
            // Auto-repeat does not feed XKB compose; keep Pending.
            Effects::none()
        }
        (State::Pending, Event::OtherPress { repeat: false }) => {
            *state = State::Idle;
            Effects::none()
        }
        (
            State::Pending,
            Event::ModifierPress
            | Event::OtherPress { repeat: true }
            | Event::OtherRelease
            | Event::EscapeRelease,
        ) => Effects::none(),
        (State::SwallowingEscape, Event::EscapePress { repeat: true }) => {
            Effects::one(Effect::SwallowEscape)
        }
        (State::SwallowingEscape, Event::EscapeRelease) => {
            *state = State::Idle;
            Effects::one(Effect::SwallowEscape)
        }
        (State::SwallowingEscape, Event::EscapePress { repeat: false }) => {
            // A fresh Escape press arrived without a prior release: deliver it normally.
            *state = State::Idle;
            Effects::none()
        }
        (
            State::SwallowingEscape,
            Event::ModifierPress | Event::OtherPress { .. } | Event::OtherRelease,
        ) => Effects::none(),
        (State::Idle, _) => Effects::none(),
    }
}

impl State {
    /// Steps dead-key cancellation for a winit `KeyEvent` on Linux/Unix desktop hosts
    /// (returns `true` when this `Escape` press/repeat/release cancelled a pending dead
    /// key and must be swallowed from logical key routing). No-op on other platforms.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn step_winit(&mut self, event: &winit::event::KeyEvent) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.step_winit_enabled(event)
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            let _ = event;
            false
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn step_winit_enabled(&mut self, event: &winit::event::KeyEvent) -> bool {
        let pressed = event.state == winit::event::ElementState::Pressed;
        let has_printable_text = crate::window::typed_text(event)
            .is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control));
        let ev = classify(&event.logical_key, has_printable_text, pressed, event.repeat);
        step(self, ev).into_iter().any(|e| e == Effect::SwallowEscape)
    }

    /// Arms `SwallowingEscape` directly after an external XKB compose state (such as
    /// Wayland layer-shell) reported `ComposeOutcome::Cancelled` on an `Escape` press.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn arm_swallow_escape(&mut self) {
        *self = State::SwallowingEscape;
    }

    /// Steps armed `SwallowingEscape` for follow-up repeats/releases on external XKB
    /// compose hosts (Wayland layer-shell). Returns `true` when this `Escape` repeat
    /// or release should be swallowed.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn step_escape_swallow(&mut self, is_escape: bool, pressed: bool, repeat: bool) -> bool {
        let ev = match (is_escape, pressed) {
            (true, true) => Event::EscapePress { repeat },
            (true, false) => Event::EscapeRelease,
            (false, true) => Event::OtherPress { repeat },
            (false, false) => Event::OtherRelease,
        };
        step(self, ev).into_iter().any(|e| e == Effect::SwallowEscape)
    }

    /// Clears any pending dead-key or Escape-swallow state (focus change, blur, IME, hide).
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn reset(&mut self) {
        let _ = step(self, Event::Reset);
    }
}
