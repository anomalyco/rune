//! Wrapping, truncation and eliding, line clamps, reveal and single-line fields.

use super::*;

#[inline]
fn valid_no_wrap_range(text: &str, len: usize, r: std::ops::Range<usize>) -> Option<(u32, u32)> {
    let start = r.start.min(len);
    let end = r.end.min(len);
    (start < end && text.is_char_boundary(start) && text.is_char_boundary(end))
        .then_some((start as u32, end as u32))
}

fn for_each_valid_no_wrap_range(
    text: &str,
    ranges: impl IntoIterator<Item = std::ops::Range<usize>>,
    mut push: impl FnMut((u32, u32)),
) -> bool {
    let len = text.len().min(u32::MAX as usize);
    let mut added = false;
    for r in ranges {
        if let Some(range) = valid_no_wrap_range(text, len, r) {
            push(range);
            added = true;
        }
    }
    added
}

impl El {
    /// Wrap text at the element's width.
    ///
    /// Only affects text elements (`text(..)`, `rich(..)`, `text_input(..)`). To wrap flex
    /// container children onto new lines, use [`El::flex_wrap`]. In debug builds, calling this
    /// on a non-text element logs a once-per-call-site warning on stderr (silenced by
    /// `RUNE_PERF_WARN=0`).
    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn wrap(mut self) -> Self {
        if let Some(t) = &mut self.text {
            t.wrap = true;
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_wrap_ignored(".wrap()", std::panic::Location::caller());
        }
        self
    }

    /// [`El::wrap`] in place.
    ///
    /// Only affects text elements (`text(..)`, `rich(..)`, `text_input(..)`). To wrap flex
    /// container children onto new lines, use [`El::set_flex_wrap`]. In debug builds, calling
    /// this on a non-text element logs a once-per-call-site warning on stderr (silenced by
    /// `RUNE_PERF_WARN=0`).
    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn set_wrap(&mut self) -> &mut Self {
        if let Some(t) = &mut self.text {
            t.wrap = true;
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_wrap_ignored(
                ".set_wrap()",
                std::panic::Location::caller(),
            );
        }
        self
    }

    el_setter_pairs! {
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
        [fn(e)] nowrap / set_nowrap() => {
            if let Some(t) = &mut e.text {
                if t.truncate || t.truncate_fade { TextSpec::ensure_unsealed_isolates(t); }
                t.wrap = false;
                t.set_wrap_anywhere(false);
                if let Some(extra) = t.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.extra.get_mut_if_some()) && extra.wrap_trailing_spaces { extra.wrap_trailing_spaces = false; t.clear_shape(); }
            }
        };
        /// Sets the line-wrapping style for this element and its descendants
        /// ([`TextWrap::Greedy`](crate::text::TextWrap::Greedy),
        /// [`TextWrap::Pretty`](crate::text::TextWrap::Pretty), or
        /// [`TextWrap::Balance`](crate::text::TextWrap::Balance)), matching CSS `text-wrap-style`.
        ///
        /// Overrides the process-wide [`crate::text::set_pretty_wrap`] default and any ancestor's
        /// `text_wrap`. A descendant can override it again with `text_wrap` or opt out with
        /// [`El::wrap_greedy`]. `Balance` applies to short paragraphs (up to
        /// [`TextWrap::BALANCE_MAX_LINES`](crate::text::TextWrap::BALANCE_MAX_LINES) lines) and
        /// falls back to greedy wrapping on longer ones.
        [fn(e)] text_wrap / set_text_wrap(mode: crate::text::TextWrap) => {
            if let Some(t) = &mut e.text {
                t.set_text_wrap_mode(mode);
            }
            e.cold_mut().text_wrap = Some(mode);
        };
        /// One line, cut with "…" when wider than the element. Sets `flex-shrink: 1` and lowers an
        /// automatic `min-width` to `0` while preserving any explicit [`El::min_w`] and leaving
        /// `min-height` untouched (override an earlier explicit minimum with `.min_w(0.0)`). A
        /// [`text_input`] ignores it and the other truncations.
        [fn(e)] truncate /
        /// [`El::truncate`] in place. Sets `flex-shrink: 1` and lowers an automatic `min-width` to
        /// `0` while preserving any explicit [`El::min_w`] and leaving `min-height` untouched.
        set_truncate() => { e.set_elide(Elide::End); };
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
        [fn(e)] truncate_middle_with / set_truncate_middle_with(options: crate::text::MiddleTruncate) => {
            if e.cold.input.is_none() {
                e.set_one_line(|t| {
                    t.truncate = true;
                    t.set_elide(Elide::Middle);
                    t.truncate_fade = false;
                    set_middle_truncate_cold(t, options);
                });
            }
        };
        /// [`El::truncate_middle_with`] extended with [`MiddleTruncateOptions`](crate::text::MiddleTruncateOptions)
        /// (minimum length, minimum head guards, and separator/path awareness). Passing
        /// [`MiddleTruncateOptions::default()`](crate::text::MiddleTruncateOptions::default)
        /// matches [`El::truncate_middle`] without allocating cold text state.
        [fn(e)] truncate_middle_options / set_truncate_middle_options(options: crate::text::MiddleTruncateOptions) => {
            if e.cold.input.is_none() {
                e.set_one_line(|t| {
                    t.truncate = true;
                    t.set_elide(Elide::Middle);
                    t.truncate_fade = false;
                    set_middle_truncate_options_cold(t, options);
                });
            }
        };
    }

    el_cold_setters! {
        /// Break this text's lines greedily when the app wraps text prettily
        /// ([`crate::text::set_pretty_wrap`]): text that grows while it's read, such as a reply
        /// still streaming in, whose last lines would move as each word arrives.
        [text(t)] wrap_greedy() => t.set_text_wrap_mode(crate::text::TextWrap::Greedy);
        /// [`El::truncate`] keeping both ends: "…" replaces the middle, as AppKit's
        /// `NSLineBreakByTruncatingMiddle` does for paths and file names. Cuts fall between
        /// graphemes and refit when the element resizes; copying and the accessibility text keep
        /// the whole string. Preserves any explicit [`El::min_w`] and leaves `min-height` untouched.
        [el(e)] truncate_middle() => e.set_elide(Elide::Middle);
        /// [`El::truncate`] keeping the end: "…" replaces the start. Preserves any explicit
        /// [`El::min_w`] and leaves `min-height` untouched.
        [el(e)] truncate_head() => e.set_elide(Elide::Head);
        /// Streaming word reveal (see [`TextSpec::reveal`]). Zero settles pending fades and
        /// shows all current text. A negative duration opts out of tracking instead.
        [text(t)] reveal(word_fade: f32) => t.reveal = reveal_duration(word_fade);
        /// Selects what streaming reveal ([`Self::reveal`]) schedules fade starts for:
        /// whitespace-delimited words (default) or Unicode extended grapheme clusters
        /// ([`RevealUnit::Grapheme`](crate::RevealUnit::Grapheme)). Order-independent with
        /// [`Self::reveal`].
        [text(t)] reveal_unit(unit: crate::el::RevealUnit) => t.reveal_unit = unit;
        /// Streaming grapheme-cluster reveal: each non-whitespace Unicode extended grapheme cluster
        /// (UAX #29) that arrives after mount fades in over `grapheme_fade` seconds, keeping combining
        /// marks and joined emoji intact and accelerating through long bursts. Shorthand for
        /// `.reveal(grapheme_fade).reveal_unit(RevealUnit::Grapheme)`.
        [text(t)] reveal_graphemes(grapheme_fade: f32) => {
            t.reveal = reveal_duration(grapheme_fade);
            t.reveal_unit = crate::el::RevealUnit::Grapheme;
        };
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
        [input(i)] text_geometry(lines: impl Into<std::sync::Arc<[crate::el::TextGeometryLine]>>) =>
            i.geometry = Some(lines.into());
    }

    /// Wrap text at the element's width, breaking inside a word only when the word alone would
    /// overflow the line (`overflow-wrap: anywhere`) while breaking normal words at spaces, and
    /// lowering the text's min-content width. Does not change flex shrinking; use
    /// [`El::shrink`] to allow a flex row to narrow the element.
    ///
    /// Only affects text elements (`text(..)`, `rich(..)`, `text_input(..)`). To wrap flex
    /// container children onto new lines, use [`El::flex_wrap`]. In debug builds, calling this
    /// on a non-text element logs a once-per-call-site warning on stderr (silenced by
    /// `RUNE_PERF_WARN=0`).
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn wrap_anywhere(mut self) -> Self {
        if self.cold.input.as_ref().is_some_and(|i| i.single_line) {
            return self;
        }
        if let Some(t) = &mut self.text {
            t.wrap = true;
            t.set_wrap_anywhere(true);
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_wrap_ignored(
                ".wrap_anywhere()",
                std::panic::Location::caller(),
            );
        }
        self
    }

    /// Wrap text at the element's width and move overflowing trailing spaces, tabs, and
    /// ideographic spaces onto the next line instead of letting them hang past the right edge,
    /// matching CSS `white-space: break-spaces`.
    ///
    /// Preserved spaces remain non-hanging (they count toward line width and alignment), and a
    /// soft break opportunity exists after every preserved space, tab, or ideographic space so
    /// runs of spaces wrap cleanly with or without [`El::wrap_anywhere`]. Default is off, keeping
    /// trailing whitespace hanging with zero extra allocation. Ignored on [`El::single_line`]
    /// inputs and cleared by [`El::nowrap`], [`El::single_line`], and single-line truncation.
    ///
    /// Only affects text elements (`text(..)`, `rich(..)`, `text_input(..)`). In debug builds,
    /// calling this on a non-text element logs a once-per-call-site warning on stderr (silenced
    /// by `RUNE_PERF_WARN=0`).
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn wrap_trailing_spaces(mut self) -> Self {
        if self.cold.input.as_ref().is_some_and(|i| i.single_line) {
            return self;
        }
        if let Some(t) = &mut self.text {
            t.wrap = true;
            if !t.cold.wrap_trailing_spaces {
                t.cold.wrap_trailing_spaces = true;
                t.clear_shape();
            }
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_wrap_ignored(
                ".wrap_trailing_spaces()",
                std::panic::Location::caller(),
            );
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
    pub fn no_wrap_ranges(
        mut self,
        ranges: impl IntoIterator<Item = std::ops::Range<usize>>,
    ) -> Self {
        if let Some(inp) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            let dst = &mut inp.no_wrap_ranges;
            if for_each_valid_no_wrap_range(&inp.edit.text, ranges, |r| dst.push(r)) {
                merge_no_wrap_ranges(dst);
                self.sync_input_rich();
            }
            return self;
        }
        self.unseal_text_isolates();
        let Some(len) = self.text.as_deref().map(|t| t.content.len().min(u32::MAX as usize)) else {
            return self;
        };
        let mut iter = ranges.into_iter();
        let first = self
            .text
            .as_deref()
            .and_then(|t| iter.find_map(|r| valid_no_wrap_range(&t.content, len, r)));
        if let Some(first) = first
            && let Some(t) = &mut self.text
        {
            let t: &mut TextSpec = t;
            let content: &str = &t.content;
            let dst = &mut t.cold.no_wrap_ranges;
            dst.push(first);
            dst.extend(iter.filter_map(|r| valid_no_wrap_range(content, len, r)));
            merge_no_wrap_ranges(dst);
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
    pub fn text_columns_with(
        mut self,
        count: usize,
        gap: f32,
        policy: crate::text::ColumnPolicy,
    ) -> Self {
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

    #[inline]
    fn set_elide(&mut self, elide: Elide) {
        // A field's caret and selection index its own text, which a cut would break.
        if self.cold.input.is_some() {
            return;
        }
        self.set_one_line(|t| {
            t.truncate = true;
            t.set_elide(elide);
            t.truncate_fade = false;
            clear_middle_truncate_cold(t);
        });
    }

    /// One unwrapped line that shrinks with its parent; `cut` sets how an overflow is cut.
    #[inline]
    fn one_line(mut self, cut: impl FnOnce(&mut TextSpec)) -> Self {
        self.set_one_line(cut);
        self
    }

    #[inline]
    fn set_one_line(&mut self, cut: impl FnOnce(&mut TextSpec)) {
        if let Some(t) = self.text.as_mut() {
            TextSpec::ensure_unsealed_isolates(t);
            t.wrap = false;
            t.set_wrap_anywhere(false);
            if let Some(extra) = t.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.extra.get_mut_if_some()) && extra.wrap_trailing_spaces { extra.wrap_trailing_spaces = false; t.clear_shape(); }
            t.max_lines = 0;
            cut(t);
        }
        self.style.ensure_shrink_and_min_w_zero();
    }

    /// Wrapped text that stops after `lines` lines, "…" ending the last when more would follow,
    /// as CSS's `line-clamp`. Combine with [`El::elide_middle`] or [`El::elide_head`] in either
    /// order to keep the trailing text (for example a file extension) across multiple lines.
    /// The element measures at most `lines` lines tall. The cut falls between graphemes and
    /// refits when the element resizes; spans and links keep their looks across the visible parts,
    /// and copying and the accessibility text keep the whole string. 0 shows every line. A
    /// [`text_input`] ignores it; use [`auto_grow`] there.
    pub fn max_lines(mut self, lines: usize) -> Self {
        if self.cold.input.is_some() {
            return self;
        }
        if let Some(t) = &mut self.text {
            t.wrap = true;
            t.max_lines = lines.min(u32::MAX as usize) as u32;
            t.truncate = false;
            t.truncate_fade = false;
        }
        self
    }

    fn with_static_elide(mut self, elide: Elide, f: impl FnOnce(&mut TextSpec)) -> Self {
        if self.cold.input.is_none()
            && let Some(t) = &mut self.text
        {
            t.set_elide(elide);
            f(t);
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
    pub fn elide_middle(self) -> Self {
        self.with_static_elide(Elide::Middle, clear_middle_truncate_cold)
    }

    /// [`El::elide_middle`] with a configurable trailing grapheme count and custom ellipsis string
    /// ([`crate::text::MiddleTruncate`]), without changing wrapping or [`El::max_lines`].
    ///
    /// Combine with [`El::max_lines`] in either order (`.max_lines(2).elide_middle_with(opts)` or
    /// `.elide_middle_with(opts).max_lines(2)`). For single-line middle truncation, see
    /// [`El::truncate_middle_with`]. A [`text_input`] ignores it.
    pub fn elide_middle_with(self, options: crate::text::MiddleTruncate) -> Self {
        self.with_static_elide(Elide::Middle, |t| set_middle_truncate_cold(t, options))
    }

    /// [`El::elide_middle_with`] extended with [`MiddleTruncateOptions`](crate::text::MiddleTruncateOptions).
    pub fn elide_middle_options(self, options: crate::text::MiddleTruncateOptions) -> Self {
        self.with_static_elide(Elide::Middle, |t| set_middle_truncate_options_cold(t, options))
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
    pub fn elide_head(self) -> Self {
        self.with_static_elide(Elide::Head, clear_middle_truncate_cold)
    }

    /// Sets the ellipsis string drawn when [`El::truncate`], [`El::truncate_head`],
    /// [`El::truncate_middle`], [`El::elide_head`], [`El::elide_middle`], or [`El::max_lines`]
    /// cuts overflowing text, measured with the text's own style (default `"…"`).
    ///
    /// Copying, selection, and accessibility keep the full authored string. When combined with
    /// [`El::truncate_middle_with`] or [`El::elide_middle_with`], an explicit `El::ellipsis` takes
    /// precedence. When combined with [`El::ellipsis_el`], this string is drawn immediately before
    /// the element (by default `ellipsis_el` inserts no text ellipsis of its own). A
    /// [`text_input`] ignores it.
    pub fn ellipsis(mut self, marker: &str) -> Self {
        if self.cold.input.is_some() {
            return self;
        }
        if let Some(t) = &mut self.text {
            t.cold.ellipsis = Some(Box::from(marker));
        }
        self
    }

    /// Places an inline element (such as a pressable, keyed `"… Show more"` button) in the
    /// ellipsis slot when end truncation ([`El::truncate`] or [`El::max_lines`]) cuts overflowing
    /// text.
    ///
    /// The cut moves back until the remaining text on the last visible line plus `child` fit
    /// within the text's content width, and `child` is positioned immediately after the cut text
    /// on that line with full painting, hit testing, keyboard focus, and accessibility. When
    /// nothing is cut, `child` is hidden and takes no space or input. Copying, selection, and the
    /// paragraph's accessible text keep the full authored string.
    ///
    /// By default no text ellipsis is inserted alongside `child`; call [`El::ellipsis`] as well to
    /// draw a text marker (such as `"… "`) in the paragraph's own style right before `child`.
    /// Calling `ellipsis_el` again replaces the previous element. Ignored on a [`text_input`] or
    /// non-text element.
    pub fn ellipsis_el(mut self, child: El) -> Self {
        if self.cold.input.is_some() {
            return self;
        }
        let memo_len = self.memo_children().map_or(0, |m| m.children.len());
        let has_memo = self.cold.has_memo();
        let Some(t) = self.text.as_mut() else { return self };
        if let Some(prev) = t.cold.ellipsis_el
            && !has_memo
            && (prev as usize) < self.children.len()
        {
            self.children[prev as usize] = child;
            self.recompute_propagated_flags();
        } else {
            self.flags.propagate_from(child.flags);
            self.flags.set(crate::el::ElFlags::MEMO_EXTENDED, has_memo);
            let ord = memo_len + self.children.len();
            self.children.push(child);
            t.cold.ellipsis_el = Some(ord as u32);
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
        if self.cold.input.is_some() {
            return self;
        }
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

    /// Keep a text field to one line: long text scrolls sideways under the caret instead of
    /// wrapping. Fields are multi-line by default.
    ///
    /// On a [`text_input`], sets `flex-shrink: 1` when currently `0` (preserving any positive
    /// shrink factor; call `.shrink_by(0.0)` after `.single_line()` to disable shrinking) and
    /// lowers an automatic `min-width` to `0` so the field shrinks to fit a flex row and scrolls
    /// sideways instead of overflowing its parent, while preserving any explicit [`El::min_w`]
    /// and `min-height`. Has no effect on non-input elements.
    pub fn single_line(mut self) -> Self {
        let mut dropped = Vec::new();
        if let Some(i) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            i.single_line = true;
            i.edit.set_single_line(true);
            dropped.extend(i.line_widgets.drain(..).map(|w| w.child as usize));
            if let Some(t) = &mut self.text {
                t.wrap = false;
                t.set_wrap_anywhere(false);
                if let Some(extra) = t.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.extra.get_mut_if_some()) && extra.wrap_trailing_spaces { extra.wrap_trailing_spaces = false; t.clear_shape(); }
                if !t.cold.line_widgets.is_empty() {
                    t.cold.line_widgets.clear();
                    t.clear_shape();
                }
                if i.edit.is_masked() {
                    t.replace_content(i.edit.display().0.into());
                }
            }
            if self.style.flex_shrink() == 0.0 {
                self.style.set_flex_shrink(1.0);
            }
            if self.style.min_size().width.is_auto() {
                self.style.set_min_width(length(0.0));
            }
        }
        if !dropped.is_empty() {
            self.drop_widget_children(dropped);
        }
        self
    }
}

fn reveal_duration(seconds: f32) -> f32 {
    if seconds > 0.0 { seconds } else if seconds == 0.0 { 0.0 } else { -1.0 }
}

#[doc(hidden)] pub fn merge_no_wrap_ranges(list: &mut Vec<(u32, u32)>) {
    if list.len() > 1 {
        rune_core::sort::sort_u32_pairs(list);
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

#[inline]
fn clear_middle_truncate_cold(t: &mut TextSpec) {
    if t.cold.get().is_some_and(|c| c.middle_truncate.is_some() || c.middle_truncate_options.is_some()) {
        t.cold.middle_truncate = None;
        t.cold.middle_truncate_options = None;
    }
}

fn set_middle_truncate_cold(t: &mut TextSpec, options: crate::text::MiddleTruncate) {
    if options.is_default() {
        clear_middle_truncate_cold(t);
    } else {
        t.cold.middle_truncate = Some(options);
        t.cold.middle_truncate_options = None;
    }
}

fn set_middle_truncate_options_cold(t: &mut TextSpec, options: crate::text::MiddleTruncateOptions) {
    if options.is_default() {
        clear_middle_truncate_cold(t);
    } else if !options.has_extended_options() {
        set_middle_truncate_cold(t, options.base);
    } else {
        t.cold.middle_truncate = (!options.base.is_default()).then(|| options.base.clone());
        t.cold.middle_truncate_options = Some(Box::new(options));
    }
}
