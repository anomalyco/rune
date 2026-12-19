//! Synthetic delete-sentinel helpers for `DocKind::AppEditor` sessions with
//! `ImePurpose::Terminal`.
//!
//! UIKit's soft keyboard stops repeating held Delete (and cannot perform accelerated
//! word-at-a-time deletion) when `selectedTextRange.start == beginningOfDocument` or
//! `textInRange:` reports no text before the caret. Keeping a pure-ASCII prefix of
//! space-separated multi-letter tokens before the caret satisfies UIKit's document-context
//! checks and `UITextInputStringTokenizer` without exposing Rune's unowned terminal buffer
//! or ever emitting sentinel bytes through `KeyboardEdit`.

use std::ops::Range;

use crate::runtime::KeyboardEdit;
use crate::{Key, KeyEvent, Mods};

use super::{
    DocKind, TextDoc, clamp_char_boundary, prev_backspace_byte, utf16_to_byte_ceil,
    utf16_to_byte_floor,
};

/// Sixteen `"aaaa "` tokens (80 ASCII bytes / UTF-16 code units).
///
/// Pure ASCII keeps UTF-8 bytes and UTF-16 code units 1:1. Ending with `' '` avoids
/// trailing-letter punctuation shortcuts or spurious leading spaces, and 4-letter tokens
/// ensure word-granularity deletions remove more than one character (`> 1`).
pub(crate) const TERMINAL_DELETE_SENTINEL: &str =
    "aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa ";

/// Minimum remaining sentinel bytes before the caret before silently re-arming to
/// [`TERMINAL_DELETE_SENTINEL`] (always strictly positive with >3 tokens of runway).
pub(crate) const TERMINAL_SENTINEL_MIN_LEN: usize = 16;

#[inline]
pub(super) fn is_valid_terminal_sentinel(s: &str) -> bool {
    s.len() >= TERMINAL_SENTINEL_MIN_LEN && TERMINAL_DELETE_SENTINEL.starts_with(s)
}

#[inline]
fn backspace_for_removed_chars(removed_chars: usize) -> KeyEvent {
    if removed_chars > 1 {
        KeyEvent {
            key: Key::Backspace,
            mods: Mods::ALT,
        }
    } else {
        KeyEvent::from(Key::Backspace)
    }
}

impl TextDoc {
    /// Enables or disables the synthetic terminal delete sentinel (only active for
    /// [`DocKind::AppEditor`]). Returns `true` when the exposed shadow text or selection changed.
    pub(crate) fn set_delete_sentinel(&mut self, enabled: bool) -> bool {
        let next = enabled && self.kind == DocKind::AppEditor;
        if self.delete_sentinel == next {
            return false;
        }
        self.delete_sentinel = next;
        if let Some(mr) = self.marked.clone() {
            if next {
                self.text.insert_str(0, TERMINAL_DELETE_SENTINEL);
                let shift = TERMINAL_DELETE_SENTINEL.len();
                self.marked = Some((mr.start + shift)..(mr.end + shift));
                self.selection = (self.selection.start + shift)..(self.selection.end + shift);
            } else {
                let shift = mr.start;
                self.text.drain(..shift);
                self.marked = Some(0..(mr.end - shift));
                self.selection = self.selection.start.saturating_sub(shift)
                    ..self.selection.end.saturating_sub(shift);
            }
            return true;
        }
        self.reset_app_editor();
        true
    }

    #[inline]
    pub(super) fn is_armed_unmarked(&self) -> bool {
        self.marked.is_none()
            && self.selection == (self.text.len()..self.text.len())
            && is_valid_terminal_sentinel(&self.text)
    }

    pub(super) fn arm_terminal_sentinel(&mut self) {
        if self.text != TERMINAL_DELETE_SENTINEL {
            self.text.clear();
            self.text.push_str(TERMINAL_DELETE_SENTINEL);
        }
        let end = self.text.len();
        self.selection = end..end;
        self.marked = None;
    }

    #[inline]
    pub(super) fn ensure_terminal_sentinel_armed(&mut self) {
        if !self.is_armed_unmarked() {
            self.arm_terminal_sentinel();
        }
    }

    #[inline]
    pub(super) fn reset_app_editor(&mut self) {
        if self.delete_sentinel {
            self.arm_terminal_sentinel();
        } else {
            self.text.clear();
            self.selection = 0..0;
            self.marked = None;
        }
    }

    /// Returns the byte range to overwrite when opening marked text on an unmarked terminal doc,
    /// preserving a valid sentinel prefix and leaving no sentinel bytes after the marked range.
    pub(super) fn prepare_terminal_marked_range(&mut self) -> Range<usize> {
        if !is_valid_terminal_sentinel(&self.text[..self.selection.start]) {
            self.arm_terminal_sentinel();
        }
        self.selection.start..self.text.len()
    }

    /// Applies an unmarked `deleteBackward` against the terminal sentinel, mapping a multi-char
    /// selection (e.g. UIKit `extendCurrentSelection:` + `deleteBackward`) to `Alt+Backspace`.
    pub(super) fn delete_terminal_sentinel_backward(&mut self) -> Vec<KeyboardEdit> {
        let removed_chars = if self.selection.start < self.selection.end {
            let a = self.selection.start;
            let b = self.selection.end;
            let count = self.text[a..b].chars().count();
            self.text.replace_range(a..b, "");
            self.selection = a..a;
            count
        } else {
            if self.selection.start > 0 {
                let a = self.selection.start;
                let from = prev_backspace_byte(&self.text, a);
                self.text.replace_range(from..a, "");
                self.selection = from..from;
            }
            1
        };
        self.ensure_terminal_sentinel_armed();
        vec![KeyboardEdit::Key(backspace_for_removed_chars(
            removed_chars,
        ))]
    }

    /// Applies an unmarked empty `replaceRange:withText:` against the terminal sentinel, mapping
    /// a 1-char deletion to `Backspace` and `> 1` chars (word step) to `Alt+Backspace`.
    pub(super) fn delete_terminal_sentinel_range(
        &mut self,
        start_u16: usize,
        end_u16: usize,
    ) -> Vec<KeyboardEdit> {
        let a = utf16_to_byte_floor(&self.text, start_u16);
        let b = utf16_to_byte_ceil(&self.text, end_u16).max(a);
        let removed_chars = self.text[a..b].chars().count();
        if removed_chars == 0 {
            return Vec::new();
        }
        self.text.replace_range(a..b, "");
        self.selection = a..a;
        self.ensure_terminal_sentinel_armed();
        vec![KeyboardEdit::Key(backspace_for_removed_chars(
            removed_chars,
        ))]
    }

    /// Reconciles an active `ImePurpose::Terminal` `AppEditor` shadow document against `preedit`
    /// without firing spurious `UITextInputDelegate` notifications while the sentinel shrinks.
    pub(super) fn reconcile_terminal_app(
        &mut self,
        preedit: Option<(&str, Option<(usize, usize)>)>,
    ) -> bool {
        match preedit {
            Some((comp_text, cursor)) if !comp_text.is_empty() => {
                let (ca, cb) = cursor.unwrap_or((comp_text.len(), comp_text.len()));
                let ca = clamp_char_boundary(comp_text, ca);
                let cb = clamp_char_boundary(comp_text, cb).max(ca);
                if let Some(mr) = self.marked.clone()
                    && mr.end == self.text.len()
                    && is_valid_terminal_sentinel(&self.text[..mr.start])
                {
                    let next_sel = (mr.start + ca)..(mr.start + cb);
                    if &self.text[mr.clone()] == comp_text && self.selection == next_sel {
                        return false;
                    }
                    self.text.truncate(mr.start);
                    self.text.push_str(comp_text);
                    self.marked = Some(mr.start..(mr.start + comp_text.len()));
                    self.selection = next_sel;
                    return true;
                }
                self.arm_terminal_sentinel();
                let prefix = self.text.len();
                self.text.push_str(comp_text);
                self.marked = Some(prefix..(prefix + comp_text.len()));
                self.selection = (prefix + ca)..(prefix + cb);
                true
            }
            _ => {
                if self.is_armed_unmarked() {
                    return false;
                }
                self.arm_terminal_sentinel();
                true
            }
        }
    }
}
