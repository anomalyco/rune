//! Pure cross-platform macOS popup keyboard translation and non-activating panel focus routing.
//!
//! Translates AppKit `NSEvent` keystrokes (`keyCode`, modifier flags, `characters`, and
//! `charactersIgnoringModifiers`) into Rune [`KeyEvent`], [`PhysicalKeyCode`], [`Mods`], and
//! [`KeyModifierState`] values, and manages keyboard focus ownership across non-activating
//! `NSPanel` popup stacks without ever making a popup panel AppKit's key window (preserving the
//! parent window's active titlebar and key-window chrome).

use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};

use super::types::PopupId;

/// macOS Carbon virtual key code (`kVK_Escape`).
#[doc(hidden)] pub const MAC_KEYCODE_ESCAPE: u16 = 0x35;

/// Snapshot of AppKit `NSEventModifierFlags` bits relevant to popup keyboard translation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct MacModifierFlags {
    pub shift: bool,
    pub ctrl: bool,
    pub option: bool,
    pub command: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

impl MacModifierFlags {
    /// Converts AppKit modifier flags into Rune's `(Mods, KeyModifierState)`.
    /// On macOS, `Mods::cmd` mirrors `Command` (`logo`).
    #[doc(hidden)] pub fn to_mods_and_state(self) -> (Mods, KeyModifierState) {
        let mods = Mods {
            shift: self.shift,
            ctrl: self.ctrl,
            alt: self.option,
            cmd: self.command,
            logo: self.command,
        };
        let state = KeyModifierState::default()
            .with_caps_lock(self.caps_lock)
            .with_num_lock(self.num_lock);
        (mods, state)
    }
}

/// Platform-independent snapshot of one macOS `NSEvent` (`KeyDown` or `KeyUp`).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct MacKeyInput<'a> {
    pub key_code: u16,
    pub mods: MacModifierFlags,
    pub characters: Option<&'a str>,
    pub characters_ignoring_modifiers: Option<&'a str>,
    pub pressed: bool,
    pub repeat: bool,
}

/// Decoded macOS popup keyboard event ready to publish via `BackendEvent::KeyboardKey`.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct TranslatedMacKey {
    pub physical: Option<PhysicalKeyCode>,
    pub logical: Option<KeyEvent>,
    pub text: Option<String>,
    pub consumed_mods: Mods,
    pub logical_modifier: Option<Modifier>,
    pub mods: Mods,
    pub modifier_state: KeyModifierState,
}

/// Filters AppKit `characters` / `charactersIgnoringModifiers` strings, dropping empty strings,
/// control characters, and AppKit's Private Use Area function-key scalars (`U+F700..=U+F8FF`).
#[doc(hidden)] pub fn clean_mac_text(raw: Option<&str>) -> Option<&str> {
    let s = raw?;
    if s.is_empty() {
        return None;
    }
    if s.chars()
        .any(|c| c.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&c))
    {
        return None;
    }
    Some(s)
}

/// Maps a Carbon / AppKit hardware virtual key code (`kVK_*`) to its Rune [`PhysicalKeyCode`],
/// optional named [`Key`], and optional [`Modifier`].
#[doc(hidden)] pub fn decode_mac_keycode(
    key_code: u16,
) -> (Option<PhysicalKeyCode>, Option<Key>, Option<Modifier>) {
    use PhysicalKeyCode as P;
    match key_code {
        // Letters (ANSI layout physical positions)
        0x00 => (Some(P::KeyA), None, None),
        0x01 => (Some(P::KeyS), None, None),
        0x02 => (Some(P::KeyD), None, None),
        0x03 => (Some(P::KeyF), None, None),
        0x04 => (Some(P::KeyH), None, None),
        0x05 => (Some(P::KeyG), None, None),
        0x06 => (Some(P::KeyZ), None, None),
        0x07 => (Some(P::KeyX), None, None),
        0x08 => (Some(P::KeyC), None, None),
        0x09 => (Some(P::KeyV), None, None),
        0x0A => (Some(P::IntlBackslash), None, None),
        0x0B => (Some(P::KeyB), None, None),
        0x0C => (Some(P::KeyQ), None, None),
        0x0D => (Some(P::KeyW), None, None),
        0x0E => (Some(P::KeyE), None, None),
        0x0F => (Some(P::KeyR), None, None),
        0x10 => (Some(P::KeyY), None, None),
        0x11 => (Some(P::KeyT), None, None),
        // Digits & punctuation
        0x12 => (Some(P::Digit1), None, None),
        0x13 => (Some(P::Digit2), None, None),
        0x14 => (Some(P::Digit3), None, None),
        0x15 => (Some(P::Digit4), None, None),
        0x16 => (Some(P::Digit6), None, None),
        0x17 => (Some(P::Digit5), None, None),
        0x18 => (Some(P::Equal), None, None),
        0x19 => (Some(P::Digit9), None, None),
        0x1A => (Some(P::Digit7), None, None),
        0x1B => (Some(P::Minus), None, None),
        0x1C => (Some(P::Digit8), None, None),
        0x1D => (Some(P::Digit0), None, None),
        0x1E => (Some(P::BracketRight), None, None),
        0x1F => (Some(P::KeyO), None, None),
        0x20 => (Some(P::KeyU), None, None),
        0x21 => (Some(P::BracketLeft), None, None),
        0x22 => (Some(P::KeyI), None, None),
        0x23 => (Some(P::KeyP), None, None),
        0x24 => (Some(P::Enter), Some(Key::Enter), None),
        0x25 => (Some(P::KeyL), None, None),
        0x26 => (Some(P::KeyJ), None, None),
        0x27 => (Some(P::Quote), None, None),
        0x28 => (Some(P::KeyK), None, None),
        0x29 => (Some(P::Semicolon), None, None),
        0x2A => (Some(P::Backslash), None, None),
        0x2B => (Some(P::Comma), None, None),
        0x2C => (Some(P::Slash), None, None),
        0x2D => (Some(P::KeyN), None, None),
        0x2E => (Some(P::KeyM), None, None),
        0x2F => (Some(P::Period), None, None),
        0x30 => (Some(P::Tab), Some(Key::Tab), None),
        0x31 => (Some(P::Space), None, None),
        0x32 => (Some(P::Backquote), None, None),
        0x33 => (Some(P::Backspace), Some(Key::Backspace), None),
        0x35 => (Some(P::Escape), Some(Key::Escape), None),
        // Modifiers
        0x36 => (Some(P::SuperRight), None, Some(Modifier::SuperRight)),
        0x37 => (Some(P::SuperLeft), None, Some(Modifier::SuperLeft)),
        0x38 => (Some(P::ShiftLeft), None, Some(Modifier::ShiftLeft)),
        0x39 => (Some(P::CapsLock), Some(Key::CapsLock), None),
        0x3A => (Some(P::AltLeft), None, Some(Modifier::AltLeft)),
        0x3B => (Some(P::ControlLeft), None, Some(Modifier::ControlLeft)),
        0x3C => (Some(P::ShiftRight), None, Some(Modifier::ShiftRight)),
        0x3D => (Some(P::AltRight), None, Some(Modifier::AltRight)),
        0x3E => (Some(P::ControlRight), None, Some(Modifier::ControlRight)),
        0x3F => (Some(P::Fn), None, Some(Modifier::Fn)),
        // Numpad
        0x41 => (Some(P::NumpadDecimal), None, None),
        0x43 => (Some(P::NumpadMultiply), None, None),
        0x45 => (Some(P::NumpadAdd), None, None),
        0x47 => (Some(P::NumLock), Some(Key::NumLock), None),
        0x4B => (Some(P::NumpadDivide), None, None),
        0x4C => (Some(P::NumpadEnter), Some(Key::Enter), None),
        0x4E => (Some(P::NumpadSubtract), None, None),
        0x51 => (Some(P::NumpadEqual), None, None),
        0x52 => (Some(P::Numpad0), None, None),
        0x53 => (Some(P::Numpad1), None, None),
        0x54 => (Some(P::Numpad2), None, None),
        0x55 => (Some(P::Numpad3), None, None),
        0x56 => (Some(P::Numpad4), None, None),
        0x57 => (Some(P::Numpad5), None, None),
        0x58 => (Some(P::Numpad6), None, None),
        0x59 => (Some(P::Numpad7), None, None),
        0x5B => (Some(P::Numpad8), None, None),
        0x5C => (Some(P::Numpad9), None, None),
        // Function & navigation keys
        0x40 => (Some(P::F17), Some(Key::Function(17)), None),
        0x4F => (Some(P::F18), Some(Key::Function(18)), None),
        0x50 => (Some(P::F19), Some(Key::Function(19)), None),
        0x5A => (Some(P::F20), Some(Key::Function(20)), None),
        0x60 => (Some(P::F5), Some(Key::Function(5)), None),
        0x61 => (Some(P::F6), Some(Key::Function(6)), None),
        0x62 => (Some(P::F7), Some(Key::Function(7)), None),
        0x63 => (Some(P::F3), Some(Key::Function(3)), None),
        0x64 => (Some(P::F8), Some(Key::Function(8)), None),
        0x65 => (Some(P::F9), Some(Key::Function(9)), None),
        0x67 => (Some(P::F11), Some(Key::Function(11)), None),
        0x69 => (Some(P::F13), Some(Key::Function(13)), None),
        0x6A => (Some(P::F16), Some(Key::Function(16)), None),
        0x6B => (Some(P::F14), Some(Key::Function(14)), None),
        0x6D => (Some(P::F10), Some(Key::Function(10)), None),
        0x6F => (Some(P::F12), Some(Key::Function(12)), None),
        0x71 => (Some(P::F15), Some(Key::Function(15)), None),
        0x72 => (Some(P::Insert), Some(Key::Insert), None),
        0x73 => (Some(P::Home), Some(Key::Home), None),
        0x74 => (Some(P::PageUp), Some(Key::PageUp), None),
        0x75 => (Some(P::Delete), Some(Key::Delete), None),
        0x76 => (Some(P::F4), Some(Key::Function(4)), None),
        0x77 => (Some(P::End), Some(Key::End), None),
        0x78 => (Some(P::F2), Some(Key::Function(2)), None),
        0x79 => (Some(P::PageDown), Some(Key::PageDown), None),
        0x7A => (Some(P::F1), Some(Key::Function(1)), None),
        0x7B => (Some(P::ArrowLeft), Some(Key::Left), None),
        0x7C => (Some(P::ArrowRight), Some(Key::Right), None),
        0x7D => (Some(P::ArrowDown), Some(Key::Down), None),
        0x7E => (Some(P::ArrowUp), Some(Key::Up), None),
        _ => (None, None, None),
    }
}

/// Translates one macOS `NSEvent` key press/release snapshot into a [`TranslatedMacKey`].
#[doc(hidden)] pub fn translate_mac_key(input: MacKeyInput<'_>) -> TranslatedMacKey {
    let (mods, modifier_state) = input.mods.to_mods_and_state();
    let (physical, named, logical_modifier) = decode_mac_keycode(input.key_code);

    if let Some(key) = named {
        return TranslatedMacKey {
            physical,
            logical: Some(KeyEvent { key, mods }),
            text: None,
            consumed_mods: Mods::default(),
            logical_modifier,
            mods,
            modifier_state,
        };
    }

    if physical == Some(PhysicalKeyCode::Space) {
        let typed = clean_mac_text(input.characters);
        let chosen = if mods.cmd || mods.ctrl {
            " "
        } else {
            typed.unwrap_or(" ")
        };
        let text = input.pressed.then(|| chosen.to_owned());
        let consumed_mods = crate::window::consumed_from(false, mods, text.as_deref(), Some(" "));
        return TranslatedMacKey {
            physical,
            logical: Some(KeyEvent {
                key: Key::Text(chosen.to_owned()),
                mods,
            }),
            text,
            consumed_mods,
            logical_modifier: None,
            mods,
            modifier_state,
        };
    }

    let typed = clean_mac_text(input.characters);
    let unmod = clean_mac_text(input.characters_ignoring_modifiers);

    if mods.cmd {
        let base = unmod
            .or(typed)
            .and_then(|s| {
                // Exactly one char: two `next` calls, not a count of the whole text.
                let mut chars = s.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Some(c),
                    _ => None,
                }
            })
            .or_else(|| physical.and_then(crate::shortcuts::us_char));
        if let Some(c) = base {
            let key = if c == ' ' {
                Key::Text(" ".to_owned())
            } else {
                Key::Command(c.to_ascii_lowercase())
            };
            let text = input.pressed.then(|| c.to_string());
            return TranslatedMacKey {
                physical,
                logical: Some(KeyEvent { key, mods }),
                text,
                consumed_mods: Mods::default(),
                logical_modifier,
                mods,
                modifier_state,
            };
        }
    }

    if let Some(chosen) = typed.or(unmod) {
        let text = input.pressed.then(|| chosen.to_owned());
        let consumed_mods = crate::window::consumed_from(false, mods, text.as_deref(), unmod);
        return TranslatedMacKey {
            physical,
            logical: Some(KeyEvent {
                key: Key::Text(chosen.to_owned()),
                mods,
            }),
            text,
            consumed_mods,
            logical_modifier,
            mods,
            modifier_state,
        };
    }

    if let Some(c) = physical.and_then(crate::shortcuts::us_char) {
        let s = c.to_string();
        let text = input.pressed.then(|| s.clone());
        return TranslatedMacKey {
            physical,
            logical: Some(KeyEvent {
                key: Key::Text(s),
                mods,
            }),
            text,
            consumed_mods: Mods::default(),
            logical_modifier,
            mods,
            modifier_state,
        };
    }

    TranslatedMacKey {
        physical,
        logical: None,
        text: None,
        consumed_mods: Mods::default(),
        logical_modifier,
        mods,
        modifier_state,
    }
}

/// Returns `true` for macOS system/application lifecycle chords (`Cmd+Q`, `Cmd+H`, `Cmd+M`,
/// `Cmd+Tab`, ``Cmd+` ``) that must pass through to AppKit instead of being trapped by a popup.
/// Editing chords (`Cmd+A/C/V/X/Z/Y`, `Cmd+Arrow`, `Cmd+Backspace`) return `false` so text inputs
/// inside non-activating `NSPanel` popups support standard macOS editing shortcuts.
#[doc(hidden)] pub fn is_macos_app_passthrough_chord(ev: Option<&KeyEvent>) -> bool {
    let Some(ev) = ev else {
        return false;
    };
    if !ev.mods.cmd {
        return false;
    }
    matches!(&ev.key, Key::Command('q' | 'h' | 'm' | '`') | Key::Tab)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct MacPanelKeyEntry {
    #[doc(hidden)] pub id: PopupId,
    #[doc(hidden)] pub passive: bool,
    #[doc(hidden)] pub grabbed: bool,
    #[doc(hidden)] pub dismiss_on_escape: bool,
}

/// Decision produced when routing a macOS `KeyDown` or `KeyUp` event through [`MacPopupKeyFocus`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct MacRoutedKey {
    pub target: PopupId,
    pub translated: TranslatedMacKey,
    pub consume_event: bool,
}

/// Pure keyboard focus and routing state machine for non-activating macOS `NSPanel` popups.
///
/// Tracks the z-ordered stack of live popup panels and which popup currently owns virtual keyboard
/// focus inside the parent window's AppKit key-window session:
/// - Showing a non-passive grabbed popup focuses it automatically (restoring focus to the parent
///   submenu when a nested grabbed popup closes).
/// - Clicking inside any non-passive popup (including ungrabbed filterable/search popovers) moves
///   popup keyboard focus into that panel so typeahead and text inputs work without making the
///   `NSPanel` key window.
/// - Clicking outside all popups or deactivating the parent window clears popup keyboard focus.
/// - Plain Escape still dismisses the topmost non-passive `dismiss_on_escape` popup even when no
///   popup holds keyboard focus.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct MacPopupKeyFocus {
    #[doc(hidden)] pub panels: Vec<MacPanelKeyEntry>,
    #[doc(hidden)] pub focused: Option<PopupId>,
}

impl MacPopupKeyFocus {
    /// Currently keyboard-focused popup panel, if any.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn focused(&self) -> Option<PopupId> {
        self.focused
    }

    #[doc(hidden)] pub fn set_focused(&mut self, next: Option<PopupId>, emit_old_blur: bool) -> Vec<(PopupId, bool)> {
        if self.focused == next {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(2);
        if let Some(prev) = self.focused.take()
            && emit_old_blur
        {
            out.push((prev, false));
        }
        if let Some(target) = next {
            self.focused = Some(target);
            out.push((target, true));
        }
        out
    }

    #[doc(hidden)] pub fn topmost_grabbed(&self) -> Option<PopupId> {
        self.panels
            .iter()
            .rev()
            .find(|p| !p.passive && p.grabbed)
            .map(|p| p.id)
    }

    #[doc(hidden)] pub fn topmost_escape_target(&self) -> Option<PopupId> {
        self.panels
            .iter()
            .rev()
            .find(|p| !p.passive && p.dismiss_on_escape)
            .map(|p| p.id)
    }

    /// Registers a newly revealed popup panel and returns any `(PopupId, focused)` transitions to
    /// emit as `BackendEvent::KeyboardFocus`.
    #[doc(hidden)] pub fn on_panel_shown(
        &mut self,
        id: PopupId,
        passive: bool,
        grabbed: bool,
        dismiss_on_escape: bool,
    ) -> Vec<(PopupId, bool)> {
        self.panels.retain(|p| p.id != id);
        self.panels.push(MacPanelKeyEntry {
            id,
            passive,
            grabbed,
            dismiss_on_escape,
        });
        if !passive && grabbed {
            self.set_focused(Some(id), true)
        } else {
            Vec::new()
        }
    }

    /// Focuses a non-passive popup when the user clicks inside it (enabling text inputs and
    /// typeahead inside non-grabbed `NSPanel` popups without stealing parent key-window chrome).
    #[doc(hidden)] pub fn on_panel_pointer_down(&mut self, id: PopupId) -> Vec<(PopupId, bool)> {
        if self.panels.iter().any(|p| p.id == id && !p.passive) {
            self.set_focused(Some(id), true)
        } else {
            Vec::new()
        }
    }

    /// Clears virtual popup keyboard focus when the user clicks outside every open popup panel.
    #[doc(hidden)] pub fn on_outside_pointer_press(&mut self) -> Vec<(PopupId, bool)> {
        self.set_focused(None, true)
    }

    /// Clears virtual popup keyboard focus when the parent window resigns key / deactivates.
    #[doc(hidden)] pub fn on_parent_deactivated(&mut self) -> Vec<(PopupId, bool)> {
        self.set_focused(None, true)
    }

    /// Unregisters a closed popup panel. When the closed panel held focus, omits a redundant blur
    /// on the already-closing popup (so `PopupHost` preserves `RestoreParentKeyboardFocus`) and
    /// transfers focus down to the next topmost open grabbed popup, if any.
    #[doc(hidden)] pub fn on_panel_closed(&mut self, id: PopupId) -> Vec<(PopupId, bool)> {
        self.panels.retain(|p| p.id != id);
        if self.focused == Some(id) {
            let next = self.topmost_grabbed();
            self.set_focused(next, false)
        } else {
            Vec::new()
        }
    }

    /// Resets all tracked panels and focus state (parent window closing or host shutdown).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn clear_all(&mut self) {
        self.panels.clear();
        self.focused = None;
    }

    /// Routes one macOS `KeyDown` or `KeyUp` event, returning `None` when AppKit should deliver
    /// the event normally to the parent window.
    #[doc(hidden)] pub fn route_key(&self, input: MacKeyInput<'_>) -> Option<MacRoutedKey> {
        let translated = translate_mac_key(input);
        if let Some(target) = self.focused {
            if is_macos_app_passthrough_chord(translated.logical.as_ref()) {
                return None;
            }
            if translated.physical.is_some() || translated.logical.is_some() {
                return Some(MacRoutedKey {
                    target,
                    translated,
                    consume_event: true,
                });
            }
            return None;
        }

        // No popup owns keyboard focus: still honor plain Escape on the topmost non-passive
        // escape-dismissible popup so ungrabbed popovers dismiss cleanly on Escape.
        if input.pressed
            && !input.repeat
            && input.key_code == MAC_KEYCODE_ESCAPE
            && translated.mods == Mods::default()
            && let Some(target) = self.topmost_escape_target()
        {
            return Some(MacRoutedKey {
                target,
                translated,
                consume_event: true,
            });
        }
        None
    }

    /// Routes a macOS `FlagsChanged` modifier update to the focused popup (if any). Callers must
    /// never swallow `FlagsChanged` so the parent window's modifier tracking stays synchronized.
    #[doc(hidden)] pub fn route_modifiers(
        &self,
        mods: MacModifierFlags,
    ) -> Option<(PopupId, Mods, KeyModifierState)> {
        let target = self.focused?;
        let (m, state) = mods.to_mods_and_state();
        Some((target, m, state))
    }
}
