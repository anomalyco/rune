//! Copy and accessibility exclusions: uncopied ranges and accessibility replacements.

use super::*;

impl El {
    /// Bytes of [`El::selectable`] text that draw but aren't copied, such as the spacing
    /// characters Markdown pads inline code with. A double-click's word stops at them.
    pub fn uncopied(mut self, range: std::ops::Range<usize>) -> Self {
        if let Some(t) = &mut self.text && range.start < range.end {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            let at = t.cold.uncopied.partition_point(|r| (r.0 as usize) < range.start);
            t.cold.uncopied.insert(at, (range.start as u32, range.end as u32));
        }
        self
    }
    /// Overrides what counts as a word when double-clicking or word-dragging in
    /// [`El::selectable`] text.
    ///
    /// Called with `(content, at)` where `at` is a UTF-8 character boundary in `content`
    /// (stepped back from the end of `content` or a trailing line break, matching the built-in
    /// word rule). Returning `Some(range)` selects `range` (clamped to `content.len()` and
    /// widened to UTF-8 character boundaries; empty or inverted ranges fall back). Returning
    /// `None` falls back to Rune's built-in Unicode word boundary rule. Triple-click and
    /// non-text elements are unchanged.
    pub fn word_at(
        mut self,
        f: impl Fn(&str, usize) -> Option<std::ops::Range<usize>> + 'static,
    ) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.word_at = Some(std::rc::Rc::new(f));
        }
        self
    }
    /// Excludes authored UTF-8 byte `range` of a static [`text`](crate::text()), [`rich`], or
    /// [`positioned_text`](crate::positioned_text) element from assistive technology
    /// (`Role::TextRun` values and spoken text) while keeping its visual layout, selection,
    /// double-click word boundaries, and clipboard copy behavior unchanged.
    ///
    /// Equivalent to `self.a11y_replace(range, "")`. Useful for inline hidden spoilers (drawn
    /// with transparent ink so revealing does not reflow lines) whose element or inline
    /// [`Link`](crate::Link) already provides the accessible label.
    ///
    /// Ignored on [`El::secure`] elements, text fields, and non-text elements. Empty or
    /// out-of-bounds ranges are ignored without allocating.
    pub fn a11y_exclude(self, range: std::ops::Range<usize>) -> Self {
        self.a11y_replace(range, "")
    }
    /// Replaces authored UTF-8 byte `range` of a static [`text`](crate::text()), [`rich`], or
    /// [`positioned_text`](crate::positioned_text) element with `label` for assistive technology
    /// (`Role::TextRun` values and spoken text) while keeping its visual layout, selection,
    /// double-click word boundaries, and clipboard copy behavior unchanged (appending to any
    /// earlier entries; see [`El::a11y_exclude`]).
    ///
    /// An empty `label` excludes `range` without inserting replacement text. When a replaced
    /// range wraps across multiple visual lines or BiDi runs, `label` is emitted once on the
    /// first run intersecting the range and the remaining covered bytes are omitted. Replaced
    /// and excluded ranges take precedence over overlapping `InlineImage::label` replacements
    /// and [`El::uncopied`] marks so inner text never leaks.
    ///
    /// Ranges are widened to UTF-8 character boundaries (`floor_char_boundary` start,
    /// `ceil_char_boundary` end), sorted stably by `(start, end)`, and trimmed on overlap so
    /// every covered byte stays hidden; touching non-empty labels remain distinct. Ignored on
    /// [`El::secure`] elements, text fields, and non-text elements.
    ///
    /// ```
    /// # use rune::{Color, Span, rich};
    /// let _ = rich("See secret now", vec![Span::new(4, 10).color(Color::TRANSPARENT)])
    ///     .selectable(true)
    ///     .a11y_replace(4..10, "Hidden spoiler");
    /// ```
    #[inline]
    pub fn a11y_replace(self, range: std::ops::Range<usize>, label: impl Into<String>) -> Self {
        if self.cold.get().is_some_and(|c| c.input.is_some())
            || range.start >= range.end
            || self.text.as_ref().is_none_or(|t| t.redacted)
        {
            return self;
        }
        self.a11y_replace_inner(range, label.into())
    }

    fn a11y_replace_inner(mut self, range: std::ops::Range<usize>, label: String) -> Self {
        if let Some(t) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            let content = t.content_str();
            let len = content.len();
            if range.start >= len {
                return self;
            }
            let s = content.floor_char_boundary(range.start) as u32;
            let e = content.ceil_char_boundary(range.end.min(len)) as u32;
            if s < e {
                let reps = &mut t.cold.a11y_replacements;
                if let Some(prev) = reps.last_mut()
                    && prev.1 == s
                    && prev.2.is_empty()
                    && label.is_empty()
                {
                    prev.1 = e;
                } else {
                    let in_order = reps.last().is_none_or(|prev| prev.1 <= s);
                    reps.push((s, e, label));
                    if !in_order {
                        crate::el::sort_dedup_a11y_replacements(reps);
                    }
                }
            }
        }
        self
    }
}
