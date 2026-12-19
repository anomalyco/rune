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

use crate::edit::Ime;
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
        self.pending_sentinel_delete = None;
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
        self.pending_sentinel_delete = None;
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
            self.pending_sentinel_delete = None;
        }
    }

    /// Records a pending non-empty deletion range inside the unmarked terminal sentinel while
    /// keeping `selection` collapsed at the end so `selectedTextRange` / `textInRange:` never
    /// expose sentinel bytes. A collapsed range clears any pending deletion.
    pub(super) fn set_terminal_sentinel_selection(&mut self, start_u16: usize, end_u16: usize) {
        let (s, e) = if start_u16 <= end_u16 {
            (start_u16, end_u16)
        } else {
            (end_u16, start_u16)
        };
        let a = utf16_to_byte_floor(&self.text, s);
        let b = utf16_to_byte_ceil(&self.text, e).max(a);
        self.pending_sentinel_delete = (a < b).then_some(a..b);
        let end = self.text.len();
        self.selection = end..end;
    }

    /// Returns the byte range to overwrite when opening marked text on an unmarked terminal doc,
    /// preserving a valid sentinel prefix and leaving no sentinel bytes after the marked range.
    pub(super) fn prepare_terminal_marked_range(&mut self) -> Range<usize> {
        self.pending_sentinel_delete = None;
        if !is_valid_terminal_sentinel(&self.text[..self.selection.start]) {
            self.arm_terminal_sentinel();
        }
        self.selection.start..self.text.len()
    }

    fn delete_one_sentinel_char(&mut self) -> usize {
        if self.selection.start > 0 {
            let a = self.selection.start;
            let from = prev_backspace_byte(&self.text, a);
            self.text.replace_range(from..a, "");
            self.selection = from..from;
        }
        1
    }

    /// Applies an unmarked `deleteBackward` against the terminal sentinel, mapping a pending
    /// multi-char selection (e.g. UIKit `setSelectedTextRange:` + `deleteBackward`) to
    /// `Alt+Backspace`.
    pub(super) fn delete_terminal_sentinel_backward(&mut self) -> Vec<KeyboardEdit> {
        let removed_chars = if let Some(range) = self.pending_sentinel_delete.take() {
            let a = range.start.min(self.text.len());
            let b = range.end.clamp(a, self.text.len());
            if let Some(slice) = self.text.get(a..b)
                && !slice.is_empty()
            {
                let count = slice.chars().count();
                self.text.replace_range(a..b, "");
                self.selection = a..a;
                count
            } else {
                self.delete_one_sentinel_char()
            }
        } else {
            self.delete_one_sentinel_char()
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
        self.pending_sentinel_delete = None;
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

    /// Splices `s..e` inside a terminal `AppEditor`'s active marked range `mr`, preserving
    /// unaffected marked characters for partial edits and committing/cancelling only when all of
    /// `mr` is replaced.
    pub(super) fn replace_terminal_marked(
        &mut self,
        mr: Range<usize>,
        s: usize,
        e: usize,
        text: &str,
    ) -> Vec<KeyboardEdit> {
        if s == e && text.is_empty() {
            return Vec::new();
        }
        let a = utf16_to_byte_floor(&self.text, s);
        let b = utf16_to_byte_ceil(&self.text, e).max(a);
        if a == b && text.is_empty() {
            return Vec::new();
        }
        if a < mr.start && b <= mr.start {
            if text.is_empty() {
                return Vec::new();
            }
            let mut edits = self.unmark_text();
            edits.extend(self.insert_text(text));
            return edits;
        }
        let sub_a = a.clamp(mr.start, mr.end);
        let sub_b = b.clamp(sub_a, mr.end);
        if sub_a == mr.start && sub_b == mr.end {
            self.reset_app_editor();
            return if text.is_empty() {
                vec![KeyboardEdit::Ime(Ime::Preedit(
                    String::new(),
                    None,
                    Vec::new(),
                ))]
            } else {
                vec![KeyboardEdit::Ime(Ime::Commit(text.to_owned()))]
            };
        }
        self.text.replace_range(sub_a..sub_b, text);
        let new_end = mr.end - (sub_b - sub_a) + text.len();
        let caret = sub_a + text.len();
        self.selection = caret..caret;
        self.marked = Some(mr.start..new_end);
        let preedit = self.text[mr.start..new_end].to_owned();
        vec![KeyboardEdit::Ime(Ime::Preedit(
            preedit,
            Some((caret - mr.start, caret - mr.start)),
            Vec::new(),
        ))]
    }

    /// Resolves the relative marked-text cursor during terminal `AppEditor` reconciliation. When
    /// the runtime does not report a cursor (`None`), preserves an existing interior selection
    /// offset (clamped to `comp_text`'s UTF-8 char boundaries) instead of snapping it to the end.
    fn resolve_terminal_marked_cursor(
        &self,
        mr: Option<&Range<usize>>,
        comp_text: &str,
        cursor: Option<(usize, usize)>,
    ) -> (usize, usize) {
        let (raw_a, raw_b) = cursor.unwrap_or_else(|| {
            if let Some(mr) = mr
                && self.selection.start >= mr.start
                && self.selection.end <= mr.end
                && (self.text.get(mr.clone()) == Some(comp_text)
                    || self.selection != (mr.end..mr.end))
            {
                (
                    self.selection.start - mr.start,
                    self.selection.end - mr.start,
                )
            } else {
                (comp_text.len(), comp_text.len())
            }
        });
        let ca = clamp_char_boundary(comp_text, raw_a);
        let cb = clamp_char_boundary(comp_text, raw_b).max(ca);
        (ca, cb)
    }

    /// Reconciles an active `ImePurpose::Terminal` `AppEditor` shadow document against `preedit`
    /// without firing spurious `UITextInputDelegate` notifications while the sentinel shrinks or
    /// dropping a pending multi-char deletion range across frames.
    pub(super) fn reconcile_terminal_app(
        &mut self,
        preedit: Option<(&str, Option<(usize, usize)>)>,
    ) -> bool {
        match preedit {
            Some((comp_text, cursor)) if !comp_text.is_empty() => {
                self.pending_sentinel_delete = None;
                let (ca, cb) =
                    self.resolve_terminal_marked_cursor(self.marked.as_ref(), comp_text, cursor);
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
