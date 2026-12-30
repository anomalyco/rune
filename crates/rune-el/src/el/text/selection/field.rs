//! Text-field and caret builders: spellcheck, placeholder, caret, and edit and submit callbacks.

use super::*;

impl El {
    /// Mark this text field's misspelled words, as a browser's `spellcheck` does: the platform's
    /// checker (Windows' spell checking API, AppKit's `NSSpellChecker` on macOS, installed system
    /// Hunspell dictionaries on Linux or fetched Hunspell dictionaries on the web when the
    /// default-on `hunspell` feature is enabled) puts a red
    /// marker under each word the caret has left, and the field's menu offers its suggestions and
    /// Learn Spelling. Off by default; a secure field never checks.
    pub fn spellcheck(mut self, on: bool) -> Self {
        if on {
            crate::el::used::mark_edit();
        }
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.spellcheck = on;
        }
        self
    }
    /// Exclude UTF-8 byte ranges in this text field's `edit.text` from spellchecking (code spans,
    /// identifiers, fenced code lines, or mentions), matching HTML's `spellcheck="false"` on inline
    /// spans. Misspelled words overlapping any skipped range draw no red marker, offer no spelling
    /// suggestions or Learn Spelling in the field menu, and are not marked as spelling errors in the
    /// accessibility tree. Atomic [`Mark::Pill`](crate::Mark::Pill) chips are skipped by default.
    ///
    /// Out-of-bounds ends clamp to the text length; empty or non-char-boundary ranges are ignored.
    /// Overlapping or touching ranges merge, and repeated calls accumulate. Ignored on non-input
    /// elements and secure fields (which never spellcheck).
    ///
    /// ```
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// let edit = TextEdit::new("check wrnog m8i-8xlarge");
    /// let code = 12..edit.text.len();
    /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .spellcheck(true)
    ///     .spellcheck_skip([code]);
    /// ```
    pub fn spellcheck_skip(
        mut self,
        ranges: impl IntoIterator<Item = std::ops::Range<usize>>,
    ) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            let text = i.edit.text.as_str();
            let len = text.len().min(u32::MAX as usize);
            let mut added = false;
            for r in ranges {
                let start = r.start.min(len);
                let end = r.end.min(len);
                if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
                    i.spellcheck_skip.push((start as u32, end as u32));
                    added = true;
                }
            }
            if added && i.spellcheck_skip.len() > 1 {
                rune_core::sort::sort_u32_pairs(&mut i.spellcheck_skip);
                i.spellcheck_skip.dedup_by(|next, prev| {
                    if next.0 <= prev.1 {
                        prev.1 = prev.1.max(next.1);
                        true
                    } else {
                        false
                    }
                });
            }
        }
        self
    }
    /// Exclude a single UTF-8 byte range in this text field's `edit.text` from spellchecking (see
    /// [`El::spellcheck_skip`]).
    pub fn spellcheck_skip_range(self, range: std::ops::Range<usize>) -> Self {
        self.spellcheck_skip([range])
    }
    pub fn placeholder(mut self, s: impl Into<String>, c: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.placeholder = s.into();
            i.placeholder_color = c;
            i.placeholder_inked = true;
        }
        self
    }
    /// Lay this field's placeholder out in `style` rather than the field's own, as CSS's
    /// `::placeholder` can: a phone's field types at 16 pt (so iOS doesn't zoom to it) while its
    /// hint keeps the design's size.
    pub fn placeholder_font(mut self, style: TextStyle) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.placeholder_style = Some(style);
        }
        self
    }
    /// The insertion caret and selection highlight colours for a text field or
    /// [`El::caret_browsing`] selectable text. Without it, the caret follows the text colour
    /// ([`El::color`], else [`Cx::foreground`](crate::Cx::foreground), else white), matching CSS
    /// `caret-color: auto`, and a text field's selection uses that colour at 20%.
    /// Use [`El::caret_color`] or [`El::selection_color`] to set one without changing the other.
    pub fn caret(mut self, caret: Color, selection: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret = caret;
            i.selection = selection;
            i.caret_inked = true;
            i.selection_inked = true;
        }
        if let Some(t) = &mut self.text {
            t.cold.caret = Some(caret);
            t.cold.selection = selection;
        }
        self
    }
    /// The insertion caret colour for a text field or [`El::caret_browsing`] selectable text,
    /// without changing the selection highlight (matching CSS `caret-color`). Without it (or
    /// [`El::caret`]), the caret follows the text colour ([`El::color`], else
    /// [`Cx::foreground`](crate::Cx::foreground), else white).
    pub fn caret_color(mut self, color: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret = color;
            i.caret_inked = true;
        }
        if let Some(t) = &mut self.text {
            t.cold.caret = Some(color);
        }
        self
    }
    /// Whether the insertion caret blinks while this text field (or [`El::caret_browsing`]
    /// selectable text) is focused in an active window. On by default, following the system's
    /// blink rate (or 0.5 s on / 0.5 s off where the platform exposes none) and staying solid
    /// while typing, when the OS disables blinking, or after the idle timeout. Pass `false` for steady.
    pub fn caret_blink(mut self, on: bool) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret_blink = on;
        }
        if let Some(t) = &mut self.text {
            t.flags.set(crate::el::text_spec::TextFlags::NO_CARET_BLINK, !on);
        }
        self
    }
    /// Customizes the insertion caret's geometry (width, vertical inset, corner radius) and
    /// optional smooth opacity pulse for a text field or [`El::caret_browsing`] selectable text.
    ///
    /// [`CaretStyle::default()`](crate::CaretStyle::default) preserves Rune's built-in 1.5 pt
    /// sharp blinking caret without allocating extra text state. Non-finite and out-of-range
    /// values are clamped via [`CaretStyle::sanitized`](crate::CaretStyle::sanitized). When
    /// [`CaretStyle::pulse`](crate::CaretStyle::pulse) is `Some`, opacity eases smoothly with a
    /// cosine curve and resets to full opacity on typing or caret movement, staying solid under
    /// reduced motion, when the window is unfocused, when the OS disables caret blinking, when
    /// [`El::caret_blink`]`(false)` is set, or after the idle blink timeout (10 s on Linux, 60 s elsewhere).
    pub fn caret_style(mut self, style: crate::CaretStyle) -> Self {
        let normalized = style.sanitized();
        let stored = (!normalized.is_default()).then_some(normalized);
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret_style = stored;
        }
        if self.text.as_ref().is_some_and(|t| {
            stored.is_some() || t.cold.get().is_some_and(|c| c.caret_style.is_some())
        }) && let Some(t) = &mut self.text
        {
            t.cold.caret_style = stored;
        }
        self
    }
    /// Binds the field to a `TextEdit` in app state. `f` may capture (a row index, say); wrap
    /// a closure in [`edit_access`] so its returned borrow is tied to the state.
    pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> Self {
        crate::el::used::mark_edit();
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.access = Some(crate::el::handlers::zst_cache::cached_on_edit::<S, _>(f));
        }
        self
    }
    /// Binds the field to a `TextEdit` that may no longer exist when an event arrives (for example
    /// inside an `Option<Dialog>` closed earlier in the same turn, or a removed `Vec` row).
    /// Returning `None` drops the event and skips focus/selection sync for this field as if it
    /// were disabled, without needing a spare `TextEdit`. Wrap a capturing closure in
    /// [`edit_access_opt`] if Rust needs help tying the returned borrow to the state.
    pub fn on_edit_opt<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
    ) -> Self {
        crate::el::used::mark_edit();
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.access = Some(crate::el::handlers::zst_cache::cached_on_edit_opt::<S, _>(f));
        }
        self
    }
    /// Called when Return submits this text field. In a multi-line field (the default),
    /// Shift+Return and Option+Return insert a newline (as does plain Return inside a list, quote
    /// or code block), while plain Return in a paragraph calls `on_submit` — or presses the
    /// [`El::default_button`] when the field has none.
    pub fn on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation(); if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.submit = Some(crate::el::handlers::zst_cache::cached_on_submit::<S, _>(f));
        }
        self
    }
    /// Let dependent layout reflow when this input changes; the typed text remains immediate.
    pub fn animate_edit_layout(mut self) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) { i.animate_layout = true; }
        self
    }
}
