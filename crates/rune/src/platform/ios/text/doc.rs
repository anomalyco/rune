//! Synchronous shadow document for an active iOS `UITextInput` session.
//!
//! UIKit expects `UITextInput` edits (`insertText:`, `deleteBackward`, `setMarkedText:`,
//! `unmarkText`, `replaceRange:withText:`, `setSelectedTextRange:`) to be immediately visible
//! to subsequent queries (`textInRange:`, `selectedTextRange`, `markedTextRange`, `hasText`)
//! before Rune's next display-link frame commits. `TextDoc` maintains that shadow copy in UTF-8,
//! exposes UTF-16 positions/ranges for UIKit, emits Rune [`KeyboardEdit`] actions, and reconciles
//! against Rune's authoritative post-frame snapshot without spurious `UITextInputDelegate` churn.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::edit::{Ime, ImeText};
use crate::runtime::KeyboardEdit;
use crate::{Key, KeyEvent};

/// Backing mode for one [`TextDoc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DocKind {
    /// Focused plain `text_input` with a readable paragraph window (`ImeText`).
    PlainField,
    /// Focused secure `text_input`: never retains or reveals secret text to UIKit and never
    /// opens marked-text composition.
    SecureField,
    /// App-owned `El::ime_cursor` editor: Rune does not own its backing text buffer, so
    /// `TextDoc` tracks only active marked text while keeping `hasText == true` for Backspace.
    AppEditor,
}

/// Shadow text buffer for one active iOS `UITextInput` session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextDoc {
    kind: DocKind,
    single_line: bool,
    /// Visible shadow text (always empty for `SecureField`; holds only active marked text for
    /// `AppEditor`).
    text: String,
    /// Byte offset of `text`'s start in the full `TextEdit` (`ImeText::start`).
    base_start: usize,
    /// Selection byte range within `text` (always valid char boundaries, `start <= end`).
    selection: Range<usize>,
    /// Marked-text (composition) byte range within `text`, if composing.
    marked: Option<Range<usize>>,
    /// For `SecureField`: whether the field currently contains text (for `hasText`), without
    /// storing any secret characters.
    secure_nonempty: bool,
}

/// Counts UTF-16 code units in `s`.
#[inline]
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Converts a UTF-8 byte offset in `s` (clamped and floored to a char boundary) into its
/// UTF-16 code-unit offset.
pub(crate) fn byte_to_utf16(s: &str, byte: usize) -> usize {
    let b = clamp_char_boundary(s, byte);
    s[..b].encode_utf16().count()
}

/// Converts a UTF-16 code-unit offset in `s` into a UTF-8 byte offset, rounding DOWN to the
/// start of any supplementary character whose surrogate pair would be split.
pub(crate) fn utf16_to_byte_floor(s: &str, utf16: usize) -> usize {
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices() {
        let len16 = ch.len_utf16();
        if acc + len16 > utf16 {
            return idx;
        }
        acc += len16;
    }
    s.len()
}

/// Converts a UTF-16 code-unit offset in `s` into a UTF-8 byte offset, rounding UP to the
/// end of any supplementary character whose surrogate pair would be split.
pub(crate) fn utf16_to_byte_ceil(s: &str, utf16: usize) -> usize {
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices() {
        if acc >= utf16 {
            return idx;
        }
        acc += ch.len_utf16();
    }
    s.len()
}

#[inline]
fn clamp_char_boundary(s: &str, byte: usize) -> usize {
    let mut b = byte.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

/// Matches `rune_edit`'s backspace unit: CRLF or emoji grapheme clusters go whole; otherwise one
/// scalar value.
fn prev_backspace_byte(s: &str, byte: usize) -> usize {
    let i = clamp_char_boundary(s, byte);
    if i == 0 {
        return 0;
    }
    let start = s[..i]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(j, _)| j);
    let cluster = &s[start..i];
    let emoji = cluster.chars().any(|c| {
        matches!(
            c as u32,
            0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0x1F1E6..=0x1F1FF | 0xE0020..=0xE007F
        )
    }) || (cluster.contains('\u{200D}') && cluster.chars().any(rune_text::is_pictographic));
    if cluster == "\r\n" || emoji {
        return start;
    }
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

impl TextDoc {
    /// Creates a new [`TextDoc`] initialized from the current runtime state for `kind`.
    pub(crate) fn new(
        kind: DocKind,
        single_line: bool,
        ime_text: Option<&ImeText>,
        preedit: Option<(&str, Option<(usize, usize)>)>,
        secure_nonempty: bool,
    ) -> Self {
        let mut doc = Self {
            kind,
            single_line,
            text: String::new(),
            base_start: 0,
            selection: 0..0,
            marked: None,
            secure_nonempty: false,
        };
        let _ = doc.reconcile(single_line, ime_text, preedit, secure_nonempty);
        doc
    }

    /// Backing mode of this shadow document.
    #[inline]
    pub(crate) fn kind(&self) -> DocKind {
        self.kind
    }

    /// Byte offset where this shadow document's window starts in the full `TextEdit`.
    #[inline]
    pub(crate) fn base_start(&self) -> usize {
        self.base_start
    }

    /// Current shadow UTF-8 text (always empty for `SecureField`).
    #[inline]
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Converts a UTF-16 code-unit offset inside this document into a full-field UTF-8 byte
    /// offset, rounding DOWN if `utf16_offset` splits a supplementary-plane surrogate pair.
    /// Returns `None` for `SecureField` and `AppEditor` (no exposed field buffer).
    #[inline]
    pub(crate) fn field_byte(&self, utf16_offset: usize) -> Option<usize> {
        if self.kind != DocKind::PlainField {
            return None;
        }
        Some(self.base_start + utf16_to_byte_floor(&self.text, utf16_offset))
    }

    /// Converts a UTF-16 code-unit offset inside this document into a full-field UTF-8 byte
    /// offset, rounding UP if `utf16_offset` splits a supplementary-plane surrogate pair.
    /// Returns `None` for `SecureField` and `AppEditor`.
    #[inline]
    pub(crate) fn field_byte_ceil(&self, utf16_offset: usize) -> Option<usize> {
        if self.kind != DocKind::PlainField {
            return None;
        }
        Some(self.base_start + utf16_to_byte_ceil(&self.text, utf16_offset))
    }

    /// Inverse of [`Self::field_byte`]: maps a full-field UTF-8 byte offset within this document's
    /// active window (`base_start..=base_start + text.len()`) into its UTF-16 code-unit offset.
    /// Returns `None` outside the active window or for `SecureField` / `AppEditor`.
    #[inline]
    pub(crate) fn offset_of(&self, field_byte: usize) -> Option<usize> {
        if self.kind != DocKind::PlainField {
            return None;
        }
        let local = field_byte.checked_sub(self.base_start)?;
        if local > self.text.len() {
            return None;
        }
        Some(byte_to_utf16(&self.text, local))
    }

    /// Like [`Self::offset_of`], clamping out-of-window field bytes to `0` or `utf16_len()` so
    /// geometric hit tests outside the current paragraph window still land on a valid position.
    #[inline]
    pub(crate) fn offset_of_clamped(&self, field_byte: usize) -> Option<usize> {
        if self.kind != DocKind::PlainField {
            return None;
        }
        if field_byte <= self.base_start {
            return Some(0);
        }
        let local = (field_byte - self.base_start).min(self.text.len());
        Some(byte_to_utf16(&self.text, local))
    }

    /// Whether marked text (composition) is currently open in this shadow document.
    #[inline]
    pub(crate) fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    /// Total UTF-16 code units in the shadow document (`endOfDocument` offset).
    #[inline]
    pub(crate) fn utf16_len(&self) -> usize {
        utf16_len(&self.text)
    }

    /// `UIKeyInput.hasText`.
    #[inline]
    pub(crate) fn has_text(&self) -> bool {
        match self.kind {
            DocKind::PlainField => !self.text.is_empty(),
            DocKind::SecureField => self.secure_nonempty,
            // Rune does not own an `El::ime_cursor` app editor's buffer, so keep Backspace
            // enabled at all times.
            DocKind::AppEditor => true,
        }
    }

    /// `UITextInput.textInRange:`.
    pub(crate) fn text_in_range(&self, start_u16: usize, end_u16: usize) -> String {
        if self.kind == DocKind::SecureField {
            return String::new();
        }
        let (s, e) = if start_u16 <= end_u16 {
            (start_u16, end_u16)
        } else {
            (end_u16, start_u16)
        };
        let a = utf16_to_byte_floor(&self.text, s);
        let b = utf16_to_byte_ceil(&self.text, e).max(a);
        self.text[a..b].to_owned()
    }

    /// `UITextInput.selectedTextRange` as `(start_u16, end_u16)`.
    pub(crate) fn selected_range_utf16(&self) -> (usize, usize) {
        if self.kind == DocKind::SecureField {
            return (0, 0);
        }
        (
            byte_to_utf16(&self.text, self.selection.start),
            byte_to_utf16(&self.text, self.selection.end),
        )
    }

    /// `UITextInput.markedTextRange` as `Option<(start_u16, end_u16)>`.
    pub(crate) fn marked_range_utf16(&self) -> Option<(usize, usize)> {
        if self.kind == DocKind::SecureField {
            return None;
        }
        self.marked.as_ref().map(|r| {
            (
                byte_to_utf16(&self.text, r.start),
                byte_to_utf16(&self.text, r.end),
            )
        })
    }

    /// `UITextInput.positionFromPosition:offset:` — returns `None` when out of `0..=utf16_len`.
    pub(crate) fn position_from_offset(&self, from_u16: usize, delta: isize) -> Option<usize> {
        let len = self.utf16_len();
        if from_u16 > len {
            return None;
        }
        let next = from_u16.checked_add_signed(delta)?;
        (next <= len).then_some(next)
    }

    /// `UIKeyInput.insertText:`.
    pub(crate) fn insert_text(&mut self, text: &str) -> Vec<KeyboardEdit> {
        if text.is_empty() {
            if let Some(mr) = self.marked.take() {
                self.text.replace_range(mr.clone(), "");
                self.selection = mr.start..mr.start;
                return vec![KeyboardEdit::Ime(Ime::Preedit(
                    String::new(),
                    None,
                    Vec::new(),
                ))];
            }
            return Vec::new();
        }

        if self.kind == DocKind::SecureField {
            if text == "\n" || text == "\r" {
                if self.single_line {
                    return vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))];
                }
                self.secure_nonempty = true;
                return vec![KeyboardEdit::Key(KeyEvent::from(Key::Text(
                    "\n".to_owned(),
                )))];
            }
            self.secure_nonempty = true;
            return vec![KeyboardEdit::Key(KeyEvent::from(Key::Text(
                text.to_owned(),
            )))];
        }

        if let Some(mr) = self.marked.take() {
            match self.kind {
                DocKind::PlainField => {
                    self.text.replace_range(mr.clone(), text);
                    let end = mr.start + text.len();
                    self.selection = end..end;
                }
                DocKind::AppEditor => {
                    self.text.clear();
                    self.selection = 0..0;
                }
                DocKind::SecureField => unreachable!(),
            }
            return vec![KeyboardEdit::Ime(Ime::Commit(text.to_owned()))];
        }

        if text == "\n" || text == "\r" {
            if self.single_line || self.kind == DocKind::AppEditor {
                return vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))];
            }
            let a = self.selection.start;
            self.text.replace_range(self.selection.clone(), "\n");
            self.selection = (a + 1)..(a + 1);
            return vec![KeyboardEdit::Key(KeyEvent::from(Key::Text(
                "\n".to_owned(),
            )))];
        }

        if text == "\t" {
            return vec![KeyboardEdit::Key(KeyEvent::from(Key::Tab))];
        }

        if self.kind == DocKind::PlainField {
            let a = self.selection.start;
            self.text.replace_range(self.selection.clone(), text);
            let end = a + text.len();
            self.selection = end..end;
        }
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Text(
            text.to_owned(),
        )))]
    }

    /// `UIKeyInput.deleteBackward`.
    pub(crate) fn delete_backward(&mut self) -> Vec<KeyboardEdit> {
        if self.kind == DocKind::SecureField {
            return vec![KeyboardEdit::Key(KeyEvent::from(Key::Backspace))];
        }

        if let Some(mut mr) = self.marked.take() {
            if self.selection.start < self.selection.end
                && self.selection.start >= mr.start
                && self.selection.end <= mr.end
            {
                let removed = self.selection.end - self.selection.start;
                self.text.replace_range(self.selection.clone(), "");
                let pos = self.selection.start;
                self.selection = pos..pos;
                mr.end -= removed;
            } else if self.selection.start > mr.start && self.selection.start <= mr.end {
                let from = prev_backspace_byte(&self.text, self.selection.start).max(mr.start);
                let removed = self.selection.start - from;
                self.text.replace_range(from..self.selection.start, "");
                self.selection = from..from;
                mr.end -= removed;
            } else {
                // Caret was at the start of marked text: cancel marked text and backspace before it.
                self.text.replace_range(mr.clone(), "");
                let pos = mr.start;
                self.selection = pos..pos;
                let mut edits = vec![KeyboardEdit::Ime(Ime::Preedit(
                    String::new(),
                    None,
                    Vec::new(),
                ))];
                if pos > 0 && self.kind == DocKind::PlainField {
                    let from = prev_backspace_byte(&self.text, pos);
                    self.text.replace_range(from..pos, "");
                    self.selection = from..from;
                }
                edits.push(KeyboardEdit::Key(KeyEvent::from(Key::Backspace)));
                return edits;
            }

            if mr.is_empty() {
                return vec![KeyboardEdit::Ime(Ime::Preedit(
                    String::new(),
                    None,
                    Vec::new(),
                ))];
            }
            let preedit = self.text[mr.clone()].to_owned();
            let cursor = (self.selection.start - mr.start, self.selection.end - mr.start);
            self.marked = Some(mr);
            return vec![KeyboardEdit::Ime(Ime::Preedit(
                preedit,
                Some(cursor),
                Vec::new(),
            ))];
        }

        if self.kind == DocKind::PlainField {
            if self.selection.start < self.selection.end {
                let a = self.selection.start;
                self.text.replace_range(self.selection.clone(), "");
                self.selection = a..a;
            } else if self.selection.start > 0 {
                let a = self.selection.start;
                let from = prev_backspace_byte(&self.text, a);
                self.text.replace_range(from..a, "");
                self.selection = from..from;
            }
        }
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Backspace))]
    }

    /// `UITextInput.setMarkedText:selectedRange:`.
    ///
    /// `selected_range_u16` is `(location, length)` in UTF-16 code units relative to `text`.
    pub(crate) fn set_marked_text(
        &mut self,
        text: &str,
        selected_range_u16: (usize, usize),
    ) -> Vec<KeyboardEdit> {
        if self.kind == DocKind::SecureField {
            return Vec::new();
        }

        let replace = match self.kind {
            DocKind::PlainField => self
                .marked
                .clone()
                .unwrap_or_else(|| self.selection.clone()),
            DocKind::AppEditor => self.marked.clone().unwrap_or(0..self.text.len()),
            DocKind::SecureField => unreachable!(),
        };

        self.text.replace_range(replace.clone(), text);
        if text.is_empty() {
            self.marked = None;
            self.selection = replace.start..replace.start;
            return vec![KeyboardEdit::Ime(Ime::Preedit(
                String::new(),
                None,
                Vec::new(),
            ))];
        }

        let m_start = replace.start;
        let m_end = m_start + text.len();
        self.marked = Some(m_start..m_end);

        let text_u16 = utf16_len(text);
        let loc = selected_range_u16.0.min(text_u16);
        let end = loc.saturating_add(selected_range_u16.1).min(text_u16);
        let sel_a = utf16_to_byte_floor(text, loc);
        let sel_b = utf16_to_byte_ceil(text, end).max(sel_a);
        self.selection = (m_start + sel_a)..(m_start + sel_b);

        vec![KeyboardEdit::Ime(Ime::Preedit(
            text.to_owned(),
            Some((sel_a, sel_b)),
            Vec::new(),
        ))]
    }

    /// `UITextInput.unmarkText`.
    pub(crate) fn unmark_text(&mut self) -> Vec<KeyboardEdit> {
        if self.kind == DocKind::SecureField {
            return Vec::new();
        }
        let Some(mr) = self.marked.take() else {
            return Vec::new();
        };
        match self.kind {
            DocKind::PlainField => {
                self.selection = mr.end..mr.end;
            }
            DocKind::AppEditor => {
                self.text.clear();
                self.selection = 0..0;
            }
            DocKind::SecureField => unreachable!(),
        }
        vec![KeyboardEdit::FinishComposition]
    }

    /// `UITextInput.replaceRange:withText:` (autocorrection, predictive bar, dictation revision).
    pub(crate) fn replace_range(
        &mut self,
        start_u16: usize,
        end_u16: usize,
        text: &str,
    ) -> Vec<KeyboardEdit> {
        let (s, e) = if start_u16 <= end_u16 {
            (start_u16, end_u16)
        } else {
            (end_u16, start_u16)
        };

        match self.kind {
            DocKind::SecureField => {
                if text.is_empty() {
                    if s < e {
                        vec![KeyboardEdit::Key(KeyEvent::from(Key::Backspace))]
                    } else {
                        Vec::new()
                    }
                } else {
                    self.insert_text(text)
                }
            }
            DocKind::AppEditor => {
                if self.marked.is_some() {
                    self.marked = None;
                    self.text.clear();
                    self.selection = 0..0;
                    if text.is_empty() {
                        vec![KeyboardEdit::Ime(Ime::Preedit(
                            String::new(),
                            None,
                            Vec::new(),
                        ))]
                    } else {
                        vec![KeyboardEdit::Ime(Ime::Commit(text.to_owned()))]
                    }
                } else if text.is_empty() {
                    Vec::new()
                } else {
                    self.insert_text(text)
                }
            }
            DocKind::PlainField => {
                let a = utf16_to_byte_floor(&self.text, s);
                let b = utf16_to_byte_ceil(&self.text, e).max(a);

                if let Some(mr) = self.marked.clone() {
                    if mr == (a..b) {
                        self.marked = None;
                        self.text.replace_range(a..b, text);
                        let end = a + text.len();
                        self.selection = end..end;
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
                    // Replacing a range outside/partially overlapping active marked text:
                    // finish composition first, then apply the replacement cleanly.
                    let mut edits = self.unmark_text();
                    edits.extend(self.replace_plain_unmarked(a, b, text));
                    return edits;
                }

                self.replace_plain_unmarked(a, b, text)
            }
        }
    }

    fn replace_plain_unmarked(&mut self, a: usize, b: usize, text: &str) -> Vec<KeyboardEdit> {
        if a == b && text.is_empty() {
            return Vec::new();
        }
        let old_sel = self.selection.clone();
        let field_range = (self.base_start + a)..(self.base_start + b);
        self.text.replace_range(a..b, text);
        let end = a + text.len();
        self.selection = end..end;

        if a < b && text.is_empty() {
            vec![
                KeyboardEdit::Ime(Ime::Select(field_range)),
                KeyboardEdit::Key(KeyEvent::from(Key::Backspace)),
            ]
        } else if a < b {
            vec![
                KeyboardEdit::Ime(Ime::Select(field_range)),
                KeyboardEdit::Ime(Ime::Commit(text.to_owned())),
            ]
        } else {
            let mut edits = Vec::with_capacity(2);
            if old_sel != (a..b) {
                edits.push(KeyboardEdit::Ime(Ime::Select(field_range)));
            }
            edits.push(KeyboardEdit::Key(KeyEvent::from(Key::Text(
                text.to_owned(),
            ))));
            edits
        }
    }

    /// `UITextInput.setSelectedTextRange:` (e.g. keyboard trackpad-mode cursor drag).
    pub(crate) fn set_selected_range(
        &mut self,
        start_u16: usize,
        end_u16: usize,
    ) -> Vec<KeyboardEdit> {
        if self.kind != DocKind::PlainField {
            return Vec::new();
        }
        let (s, e) = if start_u16 <= end_u16 {
            (start_u16, end_u16)
        } else {
            (end_u16, start_u16)
        };
        let a = utf16_to_byte_floor(&self.text, s);
        let b = utf16_to_byte_ceil(&self.text, e).max(a);

        if let Some(mr) = self.marked.clone() {
            if a >= mr.start && b <= mr.end {
                if self.selection == (a..b) {
                    return Vec::new();
                }
                self.selection = a..b;
                let preedit = self.text[mr.clone()].to_owned();
                return vec![KeyboardEdit::Ime(Ime::Preedit(
                    preedit,
                    Some((a - mr.start, b - mr.start)),
                    Vec::new(),
                ))];
            }
            let mut edits = self.unmark_text();
            self.selection = a..b;
            edits.push(KeyboardEdit::Ime(Ime::Select(
                (self.base_start + a)..(self.base_start + b),
            )));
            return edits;
        }

        if self.selection == (a..b) {
            return Vec::new();
        }
        self.selection = a..b;
        vec![KeyboardEdit::Ime(Ime::Select(
            (self.base_start + a)..(self.base_start + b),
        ))]
    }

    /// Reconciles this shadow copy with Rune's authoritative post-frame state.
    ///
    /// Returns `true` if the visible text, selection, or marked range changed externally and
    /// UIKit's `UITextInputDelegate` should be notified.
    pub(crate) fn reconcile(
        &mut self,
        single_line: bool,
        ime_text: Option<&ImeText>,
        preedit: Option<(&str, Option<(usize, usize)>)>,
        secure_nonempty: bool,
    ) -> bool {
        self.single_line = single_line;
        match self.kind {
            DocKind::SecureField => {
                self.text.clear();
                self.base_start = 0;
                self.selection = 0..0;
                self.marked = None;
                self.secure_nonempty = secure_nonempty;
                false
            }
            DocKind::AppEditor => match preedit {
                Some((comp_text, cursor)) if !comp_text.is_empty() => {
                    let (ca, cb) = cursor.unwrap_or((comp_text.len(), comp_text.len()));
                    let ca = clamp_char_boundary(comp_text, ca);
                    let cb = clamp_char_boundary(comp_text, cb).max(ca);
                    let next_marked = Some(0..comp_text.len());
                    let next_sel = ca..cb;
                    if self.text == comp_text
                        && self.marked == next_marked
                        && self.selection == next_sel
                    {
                        return false;
                    }
                    self.text.clear();
                    self.text.push_str(comp_text);
                    self.marked = next_marked;
                    self.selection = next_sel;
                    true
                }
                _ => {
                    if self.text.is_empty() && self.marked.is_none() && self.selection == (0..0) {
                        return false;
                    }
                    self.text.clear();
                    self.marked = None;
                    self.selection = 0..0;
                    true
                }
            },
            DocKind::PlainField => {
                if let Some((comp_text, cursor)) = preedit
                    && !comp_text.is_empty()
                {
                    let (ca, cb) = cursor.unwrap_or((comp_text.len(), comp_text.len()));
                    let ca = clamp_char_boundary(comp_text, ca);
                    let cb = clamp_char_boundary(comp_text, cb).max(ca);
                    if let Some(mr) = self.marked.clone() {
                        let expected_sel = (mr.start + ca)..(mr.start + cb);
                        if self.text.get(mr.clone()) == Some(comp_text)
                            && self.selection == expected_sel
                        {
                            return false;
                        }
                        self.text.replace_range(mr.clone(), comp_text);
                        let next_mr = mr.start..(mr.start + comp_text.len());
                        self.marked = Some(next_mr);
                        self.selection = expected_sel;
                        return true;
                    }
                    let a = self.selection.start;
                    self.text.replace_range(self.selection.clone(), comp_text);
                    self.marked = Some(a..(a + comp_text.len()));
                    self.selection = (a + ca)..(a + cb);
                    return true;
                }

                let Some(ime) = ime_text else {
                    return false;
                };
                let a = clamp_char_boundary(&ime.text, ime.selection.start);
                let b = clamp_char_boundary(&ime.text, ime.selection.end).max(a);
                let next_sel = a..b;
                if self.base_start == ime.start
                    && self.text == ime.text
                    && self.selection == next_sel
                    && self.marked.is_none()
                {
                    return false;
                }
                self.base_start = ime.start;
                self.text.clear();
                self.text.push_str(&ime.text);
                self.selection = next_sel;
                self.marked = None;
                true
            }
        }
    }
}