//! UTF-16 surrogate pair assembly and posted-key `TranslateMessage` copy deduplication.
//!
//! Handles split surrogate pairs from `VK_PACKET` (`SendInput(KEYEVENTF_UNICODE)`), `Win+.` emoji
//! picker, `Win+H` voice typing, and bare `WM_CHAR` text injectors, while suppressing duplicate
//! or out-of-order `TranslateMessage` `WM_CHAR` copies from automation key bursts.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_PACKET};

use crate::event::{ElementState, KeyEvent};
use crate::keyboard::{Key, KeyLocation, NativeKey, NativeKeyCode, PhysicalKey, SmolStr};

/// Maximum remembered key-downs in [`TranslatedRing`].
pub(crate) const TRANSLATED_KEEP: usize = 256;

/// Retention window for remembered key-downs in [`TranslatedRing`].
pub(crate) const TRANSLATED_FOR: Duration = Duration::from_secs(1);

/// Inline UTF-16 code-unit buffer storing up to 8 units on the stack (zero heap allocation on
/// every normal key-down, `WM_CHAR`, and key-up) and spilling to `Vec<u16>` only for long bursts.
#[derive(Debug, Clone, Default)]
pub(crate) struct InlineUtf16 {
    inline: [u16; 8],
    len: u8,
    spill: Option<Vec<u16>>,
}

impl InlineUtf16 {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u16] {
        match &self.spill {
            Some(v) => v.as_slice(),
            None => &self.inline[..usize::from(self.len)],
        }
    }

    #[inline]
    pub(crate) fn first(&self) -> Option<u16> {
        self.as_slice().first().copied()
    }

    #[inline]
    pub(crate) fn last(&self) -> Option<u16> {
        self.as_slice().last().copied()
    }

    pub(crate) fn push(&mut self, unit: u16) {
        if let Some(v) = &mut self.spill {
            v.push(unit);
            return;
        }
        let len = usize::from(self.len);
        if len < self.inline.len() {
            self.inline[len] = unit;
            self.len += 1;
        } else {
            let mut v = Vec::with_capacity(self.inline.len() + 4);
            v.extend_from_slice(&self.inline[..len]);
            v.push(unit);
            self.spill = Some(v);
        }
    }

    pub(crate) fn extend_from_slice(&mut self, slice: &[u16]) {
        for &u in slice {
            self.push(u);
        }
    }

    pub(crate) fn insert_front(&mut self, unit: u16) {
        if let Some(v) = &mut self.spill {
            v.insert(0, unit);
            return;
        }
        let len = usize::from(self.len);
        if len < self.inline.len() {
            self.inline.copy_within(0..len, 1);
            self.inline[0] = unit;
            self.len += 1;
        } else {
            let mut v = Vec::with_capacity(self.inline.len() + 4);
            v.push(unit);
            v.extend_from_slice(&self.inline[..len]);
            self.spill = Some(v);
        }
    }

    pub(crate) fn pop(&mut self) -> Option<u16> {
        if let Some(v) = &mut self.spill {
            return v.pop();
        }
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(self.inline[usize::from(self.len)])
    }

    /// Decodes UTF-16 units directly into a `SmolStr` via a stack UTF-8 scratch buffer,
    /// returning `None` when empty or when any unpaired UTF-16 surrogate is present (zero
    /// `OsString` or `String` allocation on normal keystrokes).
    pub(crate) fn decode_smol(&self) -> Option<SmolStr> {
        let units = self.as_slice();
        if units.is_empty() {
            return None;
        }
        let mut utf8 = [0u8; 32];
        let mut pos = 0usize;
        let mut spilled: Option<String> = None;
        for decoded in char::decode_utf16(units.iter().copied()) {
            let ch = decoded.ok()?;
            if let Some(s) = &mut spilled {
                s.push(ch);
            } else {
                let mut enc = [0u8; 4];
                let bytes = ch.encode_utf8(&mut enc).as_bytes();
                if pos + bytes.len() <= utf8.len() {
                    utf8[pos..pos + bytes.len()].copy_from_slice(bytes);
                    pos += bytes.len();
                } else {
                    let mut s = String::with_capacity(pos + bytes.len() + 16);
                    // SAFETY: `utf8[..pos]` only contains valid UTF-8 written by `char::encode_utf8`.
                    s.push_str(std::str::from_utf8(&utf8[..pos]).ok()?);
                    s.push(ch);
                    spilled = Some(s);
                }
            }
        }
        match spilled {
            Some(s) => Some(SmolStr::new(s)),
            None => std::str::from_utf8(&utf8[..pos]).ok().map(SmolStr::new),
        }
    }
}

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
    pub(crate) fn resolve(&mut self, units: &mut InlineUtf16) -> bool {
        if units.is_empty() {
            return false;
        }
        if units.first().is_some_and(|u| (0xdc00..=0xdfff).contains(&u)) {
            if let Some(hi) = self.pending_high.take() {
                units.insert_front(hi);
            }
        } else {
            self.pending_high = None;
        }
        if units.last().is_some_and(|u| (0xd800..=0xdbff).contains(&u)) {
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
    pub(crate) fn bare_char_text(&mut self, wparam: usize, ime_composing: bool) -> Option<SmolStr> {
        if wparam == 0 {
            return None;
        }
        if ime_composing {
            self.pending_high = None;
            return None;
        }
        let mut units = InlineUtf16::default();
        append_wparam_utf16(wparam, &mut units);
        if !self.resolve(&mut units) {
            return None;
        }
        let text = units.decode_smol()?;
        (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
    }
}

/// Appends a `WM_CHAR` `wparam` (UTF-16 surrogate unit or Unicode scalar) onto `utf16parts`.
pub(crate) fn append_wparam_utf16(wparam: usize, utf16parts: &mut InlineUtf16) {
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
pub(crate) fn standalone_char_event(text: SmolStr, is_repeat: bool) -> KeyEvent {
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