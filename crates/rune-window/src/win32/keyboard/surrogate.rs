//! UTF-16 surrogate pair assembly and posted-key `TranslateMessage` copy deduplication.
//!
//! Handles split surrogate pairs from `VK_PACKET` (`SendInput(KEYEVENTF_UNICODE)`), `Win+.` emoji
//! picker, `Win+H` voice typing, and bare `WM_CHAR` text injectors, while suppressing duplicate
//! or out-of-order `TranslateMessage` `WM_CHAR` copies from automation key bursts.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_PACKET};

use crate::event::{ElementState, KeyEvent};
use crate::keyboard::{Key, KeyLocation, NativeKey, NativeKeyCode, PhysicalKey, SmolStr};

/// Maximum remembered key-downs in [`TranslatedRing`].
pub(crate) const TRANSLATED_KEEP: usize = 256;

/// Retention window for remembered key-downs in [`TranslatedRing`].
pub(crate) const TRANSLATED_FOR: Duration = Duration::from_secs(1);

/// Assembles split UTF-16 surrogate pairs across consecutive `VK_PACKET` or bare `WM_CHAR` events.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SurrogateAssembler {
    pending_high: Option<u16>,
}

impl SurrogateAssembler {
    /// Clears any unpaired pending high surrogate.
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.pending_high = None;
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn pending(&self) -> Option<u16> {
        self.pending_high
    }

    /// Pairs a pending high surrogate with a leading low surrogate in `units` and stashes a
    /// trailing lone high surrogate for the next message.
    ///
    /// Returns `false` when `units` was empty (keeping any pending high half intact) or contained
    /// only a lone high half that is now waiting for its low half.
    pub(crate) fn resolve(&mut self, units: &mut Vec<u16>) -> bool {
        if units.is_empty() {
            return false;
        }
        if units.first().copied().is_some_and(|u| (0xdc00..=0xdfff).contains(&u)) {
            if let Some(hi) = self.pending_high.take() {
                units.insert(0, hi);
            }
        } else {
            self.pending_high = None;
        }
        if units.last().copied().is_some_and(|u| (0xd800..=0xdbff).contains(&u)) {
            self.pending_high = units.pop();
            if units.is_empty() {
                return false;
            }
        }
        true
    }

    /// Decodes a bare `WM_CHAR` (`wparam`) with no preceding `WM_KEYDOWN`.
    ///
    /// Drops `wparam == 0` (leaving any pending high half untouched), suppresses all text while
    /// `ime_composing` is true (clearing any pending high half), pairs split surrogates, and
    /// ignores control characters (`\x08`, `\r`, `\x1b`, etc.).
    pub(crate) fn bare_char_text(&mut self, wparam: usize, ime_composing: bool) -> Option<String> {
        if wparam == 0 {
            return None;
        }
        if ime_composing {
            self.pending_high = None;
            return None;
        }
        let mut units = Vec::with_capacity(2);
        append_wparam_utf16(wparam, &mut units);
        if !self.resolve(&mut units) {
            return None;
        }
        let text = String::from_utf16(&units).ok()?;
        (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
    }
}

/// Appends a `WM_CHAR` `wparam` (UTF-16 surrogate unit or Unicode scalar) onto `utf16parts`.
pub(crate) fn append_wparam_utf16(wparam: usize, utf16parts: &mut Vec<u16>) {
    let is_high = (0xd800..=0xdbff).contains(&wparam);
    let is_low = (0xdc00..=0xdfff).contains(&wparam);
    if is_high || is_low {
        utf16parts.push(wparam as u16);
    } else if let Some(ch) = char::from_u32(wparam as u32) {
        let mut buf = [0u16; 2];
        utf16parts.extend_from_slice(ch.encode_utf16(&mut buf));
    }
}

/// Returns whether a `WM_CHAR` following a key-down is part of that key's text.
///
/// `TranslateMessage` synthesizes `WM_CHAR(0)` after a posted `VK_PACKET` key-down carrying no
/// packet — ignore that NUL while preserving real key NULs (`Ctrl+2` / `Ctrl+@`).
#[inline]
pub(crate) fn keyed_char_is_text(wparam: usize, vkey: VIRTUAL_KEY) -> bool {
    !(wparam == 0 && vkey == VK_PACKET)
}

/// Builds a pressed `KeyEvent` carrying `text` with `PhysicalKey::Unidentified(Unidentified)`.
pub(crate) fn standalone_char_event(text: String, is_repeat: bool) -> KeyEvent {
    let text = SmolStr::new(text);
    KeyEvent {
        physical_key: PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
        logical_key: Key::Character(text.clone()),
        text: Some(text.clone()),
        location: KeyLocation::Standard,
        state: ElementState::Pressed,
        repeat: is_repeat,
        text_with_all_modifiers: Some(text),
        key_without_modifiers: Key::Unidentified(NativeKey::Unidentified),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TranslatedEntry {
    lparam: isize,
    typed: Option<usize>,
    at: Instant,
}

/// 256-entry, 1-second ring remembering recent `WM_KEYDOWN` messages so posted key bursts neither
/// duplicate nor drop their `TranslateMessage`-synthesized `WM_CHAR` copies.
#[derive(Debug, Default)]
pub(crate) struct TranslatedRing {
    entries: VecDeque<TranslatedEntry>,
}

impl TranslatedRing {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self { entries: VecDeque::new() }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn front_lparam(&self) -> Option<isize> {
        self.entries.front().map(|e| e.lparam)
    }

    /// Records a non-`VK_PACKET` `WM_KEYDOWN` with `lparam` at `now`.
    pub(crate) fn note_key_down(&mut self, lparam: isize, now: Instant) {
        self.entries.retain(|t| now.saturating_duration_since(t.at) < TRANSLATED_FOR);
        self.entries.push_back(TranslatedEntry { lparam, typed: None, at: now });
        while self.entries.len() > TRANSLATED_KEEP {
            self.entries.pop_front();
        }
    }

    /// Marks the most recent untyped key-down matching `down_lparam` as having typed `wparam`.
    pub(crate) fn note_keyed_text(&mut self, down_lparam: isize, wparam: usize) {
        if let Some(t) = self.entries.iter_mut().rev().find(|t| t.lparam == down_lparam && t.typed.is_none()) {
            t.typed = Some(wparam);
        }
    }

    /// Returns `true` if a bare `WM_CHAR` is a duplicate `TranslateMessage` copy of a key-down
    /// that already typed `wparam` (so it must be dropped). Untyped key-downs claim their copy
    /// oldest-first and return `false` so the character types once.
    pub(crate) fn bare_char_is_copy(&mut self, wparam: usize, lparam: isize, now: Instant) -> bool {
        self.entries.retain(|t| now.saturating_duration_since(t.at) < TRANSLATED_FOR);
        if let Some(i) = self.entries.iter().position(|t| t.lparam == lparam && t.typed.is_none()) {
            self.entries.remove(i);
            return false;
        }
        if let Some(i) = self.entries.iter().position(|t| t.lparam == lparam && t.typed == Some(wparam)) {
            self.entries.remove(i);
            return true;
        }
        false
    }

    /// Claims an earlier untyped key-down entry whose `TranslateMessage` copy arrived while a
    /// newer key-down is waiting for its own `WM_CHAR`.
    pub(crate) fn claim_untyped_copy(&mut self, lparam: isize, now: Instant) -> bool {
        self.entries.retain(|t| now.saturating_duration_since(t.at) < TRANSLATED_FOR);
        let Some(i) = self.entries.iter().position(|t| t.lparam == lparam && t.typed.is_none()) else {
            return false;
        };
        self.entries.remove(i);
        true
    }
}