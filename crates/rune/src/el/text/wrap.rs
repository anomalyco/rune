//! Wrapping, truncation and eliding, line clamps, reveal and single-line fields.

use super::*;

impl El {
    /// Wrap text at the element's width.
    #[inline]
    pub fn wrap(mut self) -> Self {
        self.set_wrap();
        self
    }
    /// [`El::wrap`] in place.
    #[inline]
    pub fn set_wrap(&mut self) -> &mut Self {
        if let Some(t) = &mut self.text {
            t.wrap = true;
        }
        self
    }
    /// Keep text unwrapped so lines break only at explicit newlines (`\n`), matching HTML's
    /// `<textarea wrap="off">` and CSS's `white-space: pre`.
    ///
    /// On a multi-line [`text_input`], this clears wrapping without enabling [`El::single_line`]:
    /// the field keeps newlines, Up/Down navigation and multi-line editing while measuring the
    /// natural width of its longest line. Place it inside an [`El::scroll_x`] or [`El::scroll_xy`]
    /// viewport so long lines scroll sideways and keep the caret in view.
    ///
    /// ```no_run
    /// # use rune::{TextEdit, TextStyle, col, text_input};
    /// let code = TextEdit::new("let long_line = 1;\nlet next = 2;");
    /// let editor = col().size(320.0, 160.0).scroll_xy()
    ///     .child(text_input(&code, TextStyle::new(13.0, 400.0).mono()).nowrap());
    /// ```
    #[inline]
    pub fn nowrap(mut self) -> Self {
        self.set_nowrap();
        self
    }
    /// [`El::nowrap`] in place.
    #[inline]
    pub fn set_nowrap(&mut self) -> &mut Self {
        if let Some(t) = &mut self.text {
            t.wrap = false;
            t.set_wrap_anywhere(false);
        }
        self
    }
    /// Wrap text at the element's width, breaking inside a word only when the word alone would
    /// overflow the line (`overflow-wrap: anywhere`) while breaking normal words at spaces, and
    /// lowering the text's min-content width. Does not change flex shrinking; use
    /// [`El::shrink`] to allow a flex row to narrow the element.
    pub fn wrap_anywhere(mut self) -> Self {
        if self.cold.input.as_ref().is_some_and(|i| i.single_line) {
            return self;
        }
        if let Some(t) = &mut self.text {
            t.wrap = true;
            t.set_wrap_anywhere(true);
        }
        self
    }
    /// Break this text's lines greedily when the app wraps text prettily
    /// ([`crate::text::set_pretty_wrap`]): text that grows while it's read, such as a reply
    /// still streaming in, whose last lines would move as each word arrives.
    pub fn wrap_greedy(mut self) -> Self {
        if let Some(t) = &mut self.text {
            t.flags.set(crate::el::text_spec::TextFlags::GREEDY, true);
        }
        self
    }
    /// Prevent soft line breaks strictly inside UTF-8 byte `range` of a wrapped [`text`],
    /// [`rich`], or [`text_input`] element, matching CSS `white-space: nowrap` on an inline span
    /// without mutating the string (unlike inserting U+00A0 non-breaking spaces, copied text and
    /// the accessible value stay byte-for-byte identical to the authored string).
    ///
    /// Soft breaks before `range.start` and after `range.end` remain active, explicit `\n` hard
    /// breaks inside `range` still break, and a range wider than the container overflows cleanly.
    /// Out-of-bounds ends clamp to the text length; empty or non-char-boundary ranges are skipped.
    /// Overlapping ranges merge while touching adjacent ranges stay separate so a break at their
    /// shared boundary remains allowed. On a [`text_input`], byte offsets are relative to
    /// `edit.text` and map automatically across concealed ranges, replacements, and active IME
    /// preedit, as [`El::spans`] do.
    ///
    /// ```
    /// # use rune::{El, text};
    /// let s = "A long paragraph (Edit description)";
    /// let suffix = s.find("(Edit").unwrap()..s.len();
    /// let el: El = text(s).wrap().no_wrap_range(suffix);
    /// assert!(el.wraps());
    /// ```
    pub fn no_wrap_range(self, range: std::ops::Range<usize>) -> Self {
        self.no_wrap_ranges([range])
    }
    /// Prevent soft line breaks strictly inside each UTF-8 byte range in `ranges` (see
    /// [`El::no_wrap_range`]).
    pub fn no_wrap_ranges(mut self, ranges: impl IntoIterator<Item = std::ops::Range<usize>>) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            let text = &inp.edit.text;
            let len = text.len().min(u32::MAX as usize);
            let mut added = false;
            for r in ranges {
                let start = r.start.min(len);
                let end = r.end.min(len);
                if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                    continue;
                }
                inp.no_wrap_ranges.push((start as u32, end as u32));
                added = true;
            }
            if added {
                merge_no_wrap_ranges(&mut inp.no_wrap_ranges);
                self.sync_input_rich();
            }
            return self;
        }
        let Some(t) = &mut self.text else { return self };
        let len = t.content.len().min(u32::MAX as usize);
        let mut added = false;
        for r in ranges {
            let start = r.start.min(len);
            let end = r.end.min(len);
            if start >= end || !t.content.is_char_boundary(start) || !t.content.is_char_boundary(end) {
                continue;
            }
            t.cold.no_wrap_ranges.push((start as u32, end as u32));
            added = true;
        }
        if added {
            merge_no_wrap_ranges(&mut t.cold.no_wrap_ranges);
            t.clear_shape();
        }
        self
    }
    /// Flow wrapped text across `count` side-by-side columns separated by `gap` logical points,
    /// using height-balanced breaking ([`ColumnPolicy::Balanced`](crate::text::ColumnPolicy::Balanced),
    /// matching CSS `column-count` + `column-gap` with default `column-fill: balance`).
    ///
    /// Keeps one logical text element: a single accessibility text node holding the full authored
    /// string, continuous drag selection across columns, clipboard copy without synthetic `\t`
    /// separators, and inline links/highlights spanning column breaks without hit-testing the
    /// empty gutter. Passing `count <= 1` restores single-column flow without allocating cold
    /// state on plain text. Non-finite or negative `gap` clamps to `0.0`. Ignored on [`text_input`]
    /// fields.
    ///
    /// ```
    /// # use rune::{El, text};
    /// let el: El = text("First column flows smoothly into the second column.")
    ///     .w(360.0)
    ///     .text_columns(2, 20.0);
    /// assert!(el.wraps());
    /// ```
    pub fn text_columns(mut self, count: usize, gap: f32) -> Self {
        self.set_text_columns(crate::text::TextColumns::new(count, gap));
        self
    }
    /// [`El::text_columns`] with an explicit column breaking
    /// [`ColumnPolicy`](crate::text::ColumnPolicy) (`Balanced` or `Sequential`).
    ///
    /// With [`ColumnPolicy::Sequential`](crate::text::ColumnPolicy::Sequential), each column fills
    /// to the element's constrained height (`El::h` / `El::max_h`) before overflowing into the
    /// next column; lines past the final column stay in that column. Without a height constraint,
    /// all lines stay in the first column.
    pub fn text_columns_with(mut self, count: usize, gap: f32, policy: crate::text::ColumnPolicy) -> Self {
        self.set_text_columns(crate::text::TextColumns::new(count, gap).policy(policy));
        self
    }
    /// Sets or clears multi-column text flow in place (see [`El::text_columns`]).
    pub fn set_text_columns(&mut self, columns: crate::text::TextColumns) -> &mut Self {
        if self.cold.input.is_some() {
            return self;
        }
        if let Some(t) = &mut self.text {
            if columns.is_active() {
                t.wrap = true;
                t.truncate = false;
                t.truncate_fade = false;
                t.cold.text_columns = columns;
            } else if t.cold.get().is_some_and(|c| c.text_columns.is_active()) {
                t.cold.text_columns = crate::text::TextColumns::SINGLE;
            }
        }
        self
    }
    /// Whether this is text that wraps (`.wrap()`), for containers that let such text shrink
    /// to their width.
    pub fn wraps(&self) -> bool {
        self.text.as_ref().is_some_and(|t| t.wrap)
    }
    /// One line, cut with "…" when wider than the element. Sets `flex-shrink: 1` and lowers an
    /// automatic `min-width` to `0` while preserving any explicit [`El::min_w`] and leaving
    /// `min-height` untouched (override an earlier explicit minimum with `.min_w(0.0)`). A
    /// [`text_input`] ignores it and the other truncations.
    #[inline]
    pub fn truncate(mut self) -> Self {
        self.set_truncate();
        self
    }
    /// [`El::truncate`] in place. Sets `flex-shrink: 1` and lowers an automatic `min-width` to
    /// `0` while preserving any explicit [`El::min_w`] and leaving `min-height` untouched.
    #[inline]
    pub fn set_truncate(&mut self) -> &mut Self {
        self.set_elide(Elide::End);
        self
    }
    /// [`El::truncate`] keeping both ends: "…" replaces the middle, as AppKit's
    /// `NSLineBreakByTruncatingMiddle` does for paths and file names. Cuts fall between
    /// graphemes and refit when the element resizes; copying and the accessibility text keep
    /// the whole string. Preserves any explicit [`El::min_w`] and leaves `min-height` untouched.
    pub fn truncate_middle(mut self) -> Self {
        self.set_elide(Elide::Middle);
        self
    }
    /// [`El::truncate_middle`] with a configurable trailing grapheme count and custom ellipsis
    /// string ([`crate::text::MiddleTruncate`]).
    ///
    /// When `options.tail_graphemes` is `Some(n)`, the last `n` extended grapheme clusters stay
    /// intact whenever `ellipsis + tail` fits in the box, shrinking only the prefix; when the box
    /// is narrower than `ellipsis + tail` (or `n` is at least the string's grapheme count, or
    /// `0`), truncation falls back to standard end truncation with the same ellipsis. Copying,
    /// selection, and accessibility keep the full original string. Passing
    /// [`MiddleTruncate::default()`](crate::text::MiddleTruncate::default) matches
    /// [`El::truncate_middle`] without allocating cold text state. Preserves any explicit
    /// [`El::min_w`] and leaves `min-height` untouched. A [`text_input`] ignores it.
    pub fn truncate_middle_with(mut self, options: crate::text::MiddleTruncate) -> Self {
        self.set_truncate_middle_with(options);
        self
    }
    /// [`El::truncate_middle_with`] in place.
    pub fn set_truncate_middle_with(&mut self, options: crate::text::MiddleTruncate) -> &mut Self {
        if self.cold.input.is_some() { return self; }
        self.set_one_line(|t| {
            t.truncate = true;
            t.set_elide(Elide::Middle);
            t.truncate_fade = false;
            set_middle_truncate_cold(t, options);
        });
        self
    }
    /// [`El::truncate`] keeping the end: "…" replaces the start. Preserves any explicit
    /// [`El::min_w`] and leaves `min-height` untouched.
    pub fn truncate_head(mut self) -> Self {
        self.set_elide(Elide::Head);
        self
    }
    fn set_elide(&mut self, elide: Elide) {
        // A field's caret and selection index its own text, which a cut would break.
        if self.cold.input.is_some() { return; }
        self.set_one_line(|t| {
            t.truncate = true;
            t.set_elide(elide);
            t.truncate_fade = false;
            clear_middle_truncate_cold(t);
        });
    }
    /// One unwrapped line that shrinks with its parent; `cut` sets how an overflow is cut.
    fn one_line(mut self, cut: impl FnOnce(&mut TextSpec)) -> Self {
        self.set_one_line(cut);
        self
    }
    fn set_one_line(&mut self, cut: impl FnOnce(&mut TextSpec)) {
        if let Some(t) = &mut self.text {
            t.wrap = false;
            t.set_wrap_anywhere(false);
            t.max_lines = 0;
            cut(t);
        }
        if self.style.flex_shrink() == 0.0 {
            self.style.set_flex_shrink(1.0);
        }
        if self.style.min_size().width.is_auto() {
            self.style.set_min_width(length(0.0));
        }
    }
    /// Wrapped text that stops after `lines` lines, "…" ending the last when more would follow,
    /// as CSS's `line-clamp`. Combine with [`El::elide_middle`] or [`El::elide_head`] in either
    /// order to keep the trailing text (for example a file extension) across multiple lines.
    /// The element measures at most `lines` lines tall. The cut falls between graphemes and
    /// refits when the element resizes; spans and links keep their looks across the visible parts,
    /// and copying and the accessibility text keep the whole string. 0 shows every line. A
    /// [`text_input`] ignores it; use [`auto_grow`] there.
    pub fn max_lines(mut self, lines: usize) -> Self {
        if self.cold.input.is_some() { return self; }
        if let Some(t) = &mut self.text {
            t.wrap = true;
            t.max_lines = lines.min(u32::MAX as usize) as u32;
            t.truncate = false;
            t.truncate_fade = false;
        }
        self
    }
    /// Put the ellipsis in the middle ("…" replaces the middle, keeping both ends) without
    /// changing wrapping or [`El::max_lines`], matching AppKit's `NSLineBreakByTruncatingMiddle`
    /// with `maximumNumberOfLines` and Pango's `PANGO_ELLIPSIZE_MIDDLE`.
    ///
    /// Combine with [`El::max_lines`] in either order (`.max_lines(2).elide_middle()` or
    /// `.elide_middle().max_lines(2)`). For single-line middle truncation, see
    /// [`El::truncate_middle`]. A [`text_input`] ignores it.
    ///
    /// ```no_run
    /// # use rune::text;
    /// let label = text("Quarterly report final revised version two of the budget.xlsx")
    ///     .w(120.0)
    ///     .max_lines(2)
    ///     .elide_middle();
    /// ```
    pub fn elide_middle(mut self) -> Self {
        if self.cold.input.is_some() { return self; }
        if let Some(t) = &mut self.text {
            t.set_elide(Elide::Middle);
            clear_middle_truncate_cold(t);
        }
        self
    }
    /// [`El::elide_middle`] with a configurable trailing grapheme count and custom ellipsis string
    /// ([`crate::text::MiddleTruncate`]), without changing wrapping or [`El::max_lines`].
    ///
    /// Combine with [`El::max_lines`] in either order (`.max_lines(2).elide_middle_with(opts)` or
    /// `.elide_middle_with(opts).max_lines(2)`). For single-line middle truncation, see
    /// [`El::truncate_middle_with`]. A [`text_input`] ignores it.
    pub fn elide_middle_with(mut self, options: crate::text::MiddleTruncate) -> Self {
        if self.cold.input.is_some() { return self; }
        if let Some(t) = &mut self.text {
            t.set_elide(Elide::Middle);
            set_middle_truncate_cold(t, options);
        }
        self
    }
    /// Put the ellipsis at the start ("…" replaces the head, keeping the end) without changing
    /// wrapping or [`El::max_lines`], matching AppKit's `NSLineBreakByTruncatingHead` with
    /// `maximumNumberOfLines` and Pango's `PANGO_ELLIPSIZE_START`.
    ///
    /// Combine with [`El::max_lines`] in either order (`.max_lines(2).elide_head()` or
    /// `.elide_head().max_lines(2)`). For single-line head truncation, see [`El::truncate_head`].
    /// A [`text_input`] ignores it.
    ///
    /// ```no_run
    /// # use rune::text;
    /// let path = text("~/Projects/rune/crates/rune-kit/src/components/appearance_panel.rs")
    ///     .w(140.0)
    ///     .max_lines(2)
    ///     .elide_head();
    /// ```
    pub fn elide_head(mut self) -> Self {
        if self.cold.input.is_some() { return self; }
        if let Some(t) = &mut self.text {
            t.set_elide(Elide::Head);
            clear_middle_truncate_cold(t);
        }
        self
    }
    /// One line, clipped horizontally with a 1.5 em trailing fade only when it overflows. No
    /// ellipsis. Sets `flex-shrink: 1` and lowers an automatic `min-width` to `0` while preserving
    /// any explicit [`El::min_w`] and leaving `min-height` untouched. A [`text_input`] ignores it.
    pub fn truncate_fade(self) -> Self {
        self.truncate_fade_width(TRUNCATE_FADE_EM)
    }
    /// [`El::truncate_fade`] with a fade `em` ems wide. Preserves any explicit [`El::min_w`] and
    /// leaves `min-height` untouched. A [`text_input`] ignores it.
    pub fn truncate_fade_width(self, em: f32) -> Self {
        if self.cold.input.is_some() { return self; }
        self.one_line(|t| {
            t.truncate = false;
            t.truncate_fade = true;
            // The usual width is the cold block's own: only another one writes (and allocates) it.
            let em = em.max(0.0);
            if t.cold.fade_em != em {
                t.cold.fade_em = em;
            }
        })
    }
    /// Streaming word reveal (see [`TextSpec::reveal`]).
    pub fn reveal(mut self, word_fade: f32) -> Self {
        if let Some(t) = &mut self.text {
            t.reveal = word_fade.max(0.0);
        }
        self
    }
    /// Selects what streaming reveal ([`Self::reveal`]) schedules fade starts for:
    /// whitespace-delimited words (default) or Unicode extended grapheme clusters
    /// ([`RevealUnit::Grapheme`](crate::RevealUnit::Grapheme)). Order-independent with
    /// [`Self::reveal`].
    pub fn reveal_unit(mut self, unit: crate::el::RevealUnit) -> Self {
        if let Some(t) = &mut self.text {
            t.reveal_unit = unit;
        }
        self
    }
    /// Streaming grapheme-cluster reveal: each non-whitespace Unicode extended grapheme cluster
    /// (UAX #29) that arrives after mount fades in over `grapheme_fade` seconds, keeping combining
    /// marks and joined emoji intact and accelerating through long bursts. Shorthand for
    /// `.reveal(grapheme_fade).reveal_unit(RevealUnit::Grapheme)`.
    pub fn reveal_graphemes(mut self, grapheme_fade: f32) -> Self {
        if let Some(t) = &mut self.text {
            t.reveal = grapheme_fade.max(0.0);
            t.reveal_unit = crate::el::RevealUnit::Grapheme;
        }
        self
    }
    /// A field whose text the app lays out and draws itself (its own font, wrapping or zoom, the
    /// field's own text and caret made clear): `lines` say where its characters are, and the input
    /// method's candidate window, the caret screen readers report and their per-character boxes
    /// follow them rather than the field's own layout. Give them again when the text or its layout
    /// changes, for the field's shown text (with a composition, as the composition shows).
    ///
    /// ```
    /// # use rune::{TextEdit, TextGeometryLine, TextStyle, text_input};
    /// let edit = TextEdit::new("Hi".to_string());
    /// let line = TextGeometryLine { range: 0..2, rect: [4.0, 2.0, 20.0, 16.0], carets: vec![4.0, 13.0, 18.0] };
    /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0)).text_geometry(vec![line]);
    /// ```
    pub fn text_geometry(mut self, lines: impl Into<std::sync::Arc<[crate::el::TextGeometryLine]>>) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.geometry = Some(lines.into());
        }
        self
    }
    /// Keep a text field to one line: long text scrolls sideways under the caret instead of
    /// wrapping. Fields are multi-line by default.
    pub fn single_line(mut self) -> Self {
        let mut dropped = Vec::new();
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.single_line = true;
            i.edit.set_single_line(true);
            dropped.extend(i.line_widgets.drain(..).map(|w| w.child as usize));
            if let Some(t) = &mut self.text {
                t.wrap = false;
                t.set_wrap_anywhere(false);
                if !t.cold.line_widgets.is_empty() {
                    t.cold.line_widgets.clear();
                    t.clear_shape();
                }
                if i.edit.is_masked() {
                    t.replace_content(i.edit.display().0);
                }
            }
        }
        if !dropped.is_empty() {
            self.drop_widget_children(dropped);
        }
        self
    }
}

pub(in crate::el::text) fn merge_no_wrap_ranges(list: &mut Vec<(u32, u32)>) {
    if list.len() > 1 {
        list.sort_unstable();
        list.dedup_by(|next, prev| {
            if next.0 < prev.1 {
                prev.1 = prev.1.max(next.1);
                true
            } else {
                false
            }
        });
    }
}

fn clear_middle_truncate_cold(t: &mut TextSpec) {
    if t.cold.get().is_some_and(|c| c.middle_truncate.is_some()) {
        t.cold.middle_truncate = None;
    }
}

fn set_middle_truncate_cold(t: &mut TextSpec, options: crate::text::MiddleTruncate) {
    if options.is_default() {
        clear_middle_truncate_cold(t);
    } else {
        t.cold.middle_truncate = Some(options);
    }
}
