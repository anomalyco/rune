//! Text builders: font, spans and decorations, input pills, wrapping and truncation, reveal,
//! links, placeholder and caret, selection, and edit callbacks.

use super::*;
use crate::el::layout::{el_cold_setters, el_setter_pairs};

mod effects;
mod pills;
pub use pills::InputPress;
#[cfg(test)]
mod pills_preedit_tests;
mod secret;
pub use secret::{secret_edit_access, secret_edit_access_opt, secret_input};
mod selection;
pub use selection::edit_access_opt;
mod spans;
mod wrap;

/// A plain text element backed by a `'static` string slice with zero heap allocation regardless
/// of length.
#[inline]
pub fn text_static(content: &'static str) -> El {
    text_inner(TextStr::from_static(content))
}

/// A plain text element formatted directly from `format_args!` via [`TextStr::from_args`],
/// writing short labels inline on the stack with zero heap allocations and pooling exact buffers
/// up to 96 UTF-8 bytes.
#[inline]
pub fn text_fmt(args: std::fmt::Arguments<'_>) -> El {
    text_inner(TextStr::from_args(args))
}

/// Text with shared, reference-counted styled byte ranges; wraps at its width.
///
/// Already-flat `Rc<[Span]>` slices are stored zero-copy as [`SharedSpans::Shared`] and cloned in
/// O(1); overlapping or unsorted inputs are flattened so rendering matches [`rich`] identically.
#[inline]
pub fn rich_shared(content: impl IntoTextStr, spans: Rc<[Span]>) -> El {
    rich_shared_inner(content.into_text_str(), spans)
}

fn rich_shared_inner(content: TextStr, spans: Rc<[Span]>) -> El {
    let mut e = text_inner(content);
    if let Some(t) = &mut e.text {
        t.spans = if spans.is_empty() {
            SharedSpans::EMPTY
        } else if spans_already_flat(&spans) {
            SharedSpans::Shared(spans)
        } else {
            SharedSpans::from_vec(crate::text::flatten_spans(&spans))
        };
        t.wrap = true;
    }
    e
}

fn apply_hanging_indent(
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    next: crate::text::HangingIndent,
) {
    if text
        .as_deref()
        .is_some_and(|spec| spec.cold.hanging_indent != next)
        && let Some(t) = text.as_mut()
    {
        if next.is_none() {
            if let Some(extra) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                .and_then(|r| r.extra.get_mut_if_some())
            {
                extra.hanging_indent = next;
            }
        } else {
            t.cold.hanging_indent = next;
        }
    }
}

impl El {
    /// This element's static text, when it has one: a text or rich element's [`TextSpec`], not a
    /// field's ([`El::pill`] and friends do nothing on a field, which styles its own pills).
    #[inline]
    #[doc(hidden)] pub fn static_text_mut(&mut self) -> Option<&mut crate::cold::SharedBox<TextSpec>> {
        if self.cold.input.is_some() {
            return None;
        }
        let t = self.text.as_mut()?;
        TextSpec::ensure_unsealed_isolates(t);
        Some(t)
    }

    /// Text with shared, reference-counted styled byte ranges; wraps at its width.
    ///
    /// Already-flat `Rc<[Span]>` slices (such as cached syntax highlights) are stored zero-copy as
    /// [`SharedSpans::Shared`] and cloned in O(1); overlapping or unsorted inputs are flattened so
    /// rendering matches [`rich`] identically.
    #[inline]
    pub fn rich_shared(content: impl IntoTextStr, spans: Rc<[Span]>) -> El {
        rich_shared(content, spans)
    }

    /// Replaces the string of a [`text`] element, keeping its style, colour and every other
    /// setting: a styled text cloned as a template takes each use's words. Spans and other byte
    /// ranges of the old string are dropped. Does nothing to other elements or to a text input.
    #[inline]
    pub fn set_content(&mut self, content: impl IntoTextStr) -> &mut Self {
        if self.cold.input.is_none() && self.text.is_some() {
            self.set_content_inner(content.into_text_str());
        }
        self
    }

    fn set_content_inner(&mut self, content: TextStr) {
        if let Some(t) = &mut self.text {
            let redacted = t.redacted;
            if redacted {
                t.replace_content(content);
            } else {
                t.content = content;
                t.flags.set_sealed_isolates(false);
                t.clear_shape();
                t.clear_source();
            }
            t.spans.clear();
            if let Some(cold) = t.cold.get_mut_if_some() {
                cold.clear_content_ranges(redacted);
            }
        }
    }

    /// Align text horizontally inside text elements only (`text(..)`, `rich(..)`, `text_input(..)`; no effect on containers — use `items_*` / `justify_*`).
    ///
    /// Does not propagate to child elements. In debug builds, calling this on a non-text element
    /// logs a once-per-call-site warning on stderr (silenced by `RUNE_PERF_WARN=0`).
    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn align(mut self, a: Align) -> Self {
        if let Some(t) = &mut self.text {
            t.align = a;
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_align_ignored(
                ".align(..)",
                std::panic::Location::caller(),
            );
        }
        self
    }

    /// [`El::align`] in place.
    ///
    /// Only affects text elements (`text(..)`, `rich(..)`, `text_input(..)`) and does not
    /// propagate to child elements. In debug builds, calling this on a non-text element logs a
    /// once-per-call-site warning on stderr (silenced by `RUNE_PERF_WARN=0`).
    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn set_align(&mut self, a: Align) -> &mut Self {
        if let Some(t) = &mut self.text {
            t.align = a;
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_align_ignored(
                ".set_align(..)",
                std::panic::Location::caller(),
            );
        }
        self
    }

    /// Align text lines vertically inside a taller text element only (`text(..)`, `rich(..)`, `text_input(..)`; no effect on containers — use `items_*` / `justify_*`).
    ///
    /// Matches CSS Box Alignment `align-content` (`Align::Center` matches HTML `<input type="text">`
    /// vertical centring) and defaults to [`Align::Start`] (top of the content box). Does not
    /// propagate to child elements; in debug builds, calling this on a non-text element logs a
    /// once-per-call-site warning on stderr (silenced by `RUNE_PERF_WARN=0`).
    ///
    /// Moves glyphs, placeholder, selection highlight, caret, IME candidate area, inline links,
    /// pills, pointer hit-testing, [`Runtime::text_offset_at`](crate::Runtime::text_offset_at),
    /// [`Cx::caret`](crate::Cx::caret), [`Cx::field_selection_rects`](crate::Cx::field_selection_rects),
    /// and accessibility text-run bounds together. Auto-height fields and boxes no taller than the
    /// text receive zero vertical shift.
    ///
    /// ```no_run
    /// # use rune::{Align, TextEdit, TextStyle, text_input};
    /// let edit = TextEdit::new("Search");
    /// let field = text_input(&edit, TextStyle::new(14.0, 400.0).lh(20.0))
    ///     .single_line()
    ///     .h(56.0)
    ///     .px(12.0)
    ///     .align_y(Align::Center);
    /// ```
    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn align_y(mut self, a: Align) -> Self {
        if let Some(t) = &mut self.text {
            if t.cold.align_y != a {
                t.cold.align_y = a;
            }
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_align_ignored(
                ".align_y(..)",
                std::panic::Location::caller(),
            );
        }
        self
    }

    /// [`El::align_y`] in place.
    ///
    /// Only affects text elements (`text(..)`, `rich(..)`, `text_input(..)`) and does not
    /// propagate to child elements. In debug builds, calling this on a non-text element logs a
    /// once-per-call-site warning on stderr (silenced by `RUNE_PERF_WARN=0`).
    #[inline]
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn set_align_y(&mut self, a: Align) -> &mut Self {
        if let Some(t) = &mut self.text {
            if t.cold.align_y != a {
                t.cold.align_y = a;
            }
        } else {
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::text_align_ignored(
                ".set_align_y(..)",
                std::panic::Location::caller(),
            );
        }
        self
    }

    el_setter_pairs! {
        [fn(e)] font / set_font(s: TextStyle) => {
            if e.text.as_deref().is_some_and(|t| !t.style_ref.matches_ref(&s)) {
                if let Some(t) = &mut e.text {
                    t.set_style_changed(&s);
                }
                if e.cold.input.is_some() {
                    e.sync_input_rich();
                }
            }
        };
        [fn(e)] color / set_color(c: Color) => {
            let text_changed = e
                .text
                .as_deref()
                .is_some_and(|t| t.color != c || !t.inked());
            if text_changed && let Some(t) = e.text.as_deref_mut() {
                t.color = c;
                t.set_inked(true);
            }
            if e.vis.cold.0.get().is_some() || e.cold.0.is_some() {
                e.apply_color_cold(c, text_changed);
            }
        };
        /// Indents the first formatted line of a [`text`](crate::text()), [`rich`], or
        /// [`text_input`] element by `points` from its inline-start edge,
        /// matching CSS Text Module Level 3 `text-indent: <length>`.
        ///
        /// Positive values indent the first line inward; negative values pull it outward into leading
        /// padding (for example `.pl(48.0).text_indent(-48.0)` for a hanging indent). Mirrors to the
        /// right edge in right-to-left text. Subsequent wrapped lines and lines after explicit `\n`
        /// breaks stay unindented. Non-finite values are ignored.
        ///
        /// ```no_run
        /// # use rune::text;
        /// let msg = text("10:42 Ada: Wrapping message body aligned under the body column.")
        ///     .w(280.0)
        ///     .pl(48.0)
        ///     .wrap()
        ///     .text_indent(-48.0);
        /// ```
        [fn(e)] text_indent / set_text_indent(points: f32) => {
            if points.is_finite() && let Some(t) = &mut e.text {
                let points = if points == 0.0 { 0.0 } else { points };
                if t.cold.text_indent != points {
                    t.cold.text_indent = points;
                }
            }
        };
        /// Indents every wrapped continuation line of a [`text`](crate::text()), [`rich`], or
        /// [`text_input`] element by `points` from its inline-start edge while keeping line 0 and
        /// every line after an explicit `\n` flush at the start edge (matching CSS Text Module Level 3
        /// `text-indent: <length> hanging each-line`).
        ///
        /// Mirrors to the right edge in right-to-left text. Zero or negative values clear any hanging
        /// indent (including [`El::hanging_indent_chars`]) without allocating cold text state on plain
        /// text. Non-finite values are ignored.
        ///
        /// ```no_run
        /// # use rune::text;
        /// let logs = text("web    | GET /health 200 OK ...\napi    | POST /jobs 201 Created ...")
        ///     .w(320.0)
        ///     .wrap_anywhere()
        ///     .selectable(true)
        ///     .hanging_indent(64.0);
        /// ```
        [fn(e)] hanging_indent / set_hanging_indent(points: f32) => {
            if let Some(next) = crate::text::HangingIndent::points(points) {
                apply_hanging_indent(&mut e.text, next);
            }
        };
        /// Indents every wrapped continuation line of each paragraph by the shaped advance of that
        /// paragraph's first `chars` Unicode scalar values (for example a fixed-column log prefix such
        /// as `"web    | "`), while keeping line 0 and every line after an explicit `\n` flush at the
        /// inline-start edge.
        ///
        /// Mirrors to the right edge in right-to-left text and tracks the paragraph's own font, size,
        /// spans, and display scale. Passing `0` clears any hanging indent (including
        /// [`El::hanging_indent`]) without allocating cold text state on plain text.
        ///
        /// ```no_run
        /// # use rune::text;
        /// let logs = text("web    | GET /health 200 OK ...\napi    | POST /jobs 201 Created ...")
        ///     .w(320.0)
        ///     .wrap_anywhere()
        ///     .selectable(true)
        ///     .hanging_indent_chars(9);
        /// ```
        [fn(e)] hanging_indent_chars / set_hanging_indent_chars(chars: usize) => {
            apply_hanging_indent(&mut e.text, crate::text::HangingIndent::chars(chars));
        };
        /// Indents every wrapped continuation line of each paragraph to that paragraph's own
        /// leading whitespace (tabs expanded to their tab stops) plus `extra_cols` more columns,
        /// clamped to half the line width, while keeping line 0 and every line after an explicit
        /// `\n` flush at the inline-start edge. Suits wrapped source code: a continuation reads as
        /// part of its line instead of a new statement at column 0.
        ///
        /// The indent is layout only: the text, selection, copy and span byte offsets are unchanged.
        /// Replaces any [`El::hanging_indent`] or [`El::hanging_indent_chars`].
        ///
        /// ```no_run
        /// # use rune::text;
        /// let code = text("fn main() {\n    let x = compute(a, b, c);\n}")
        ///     .w(320.0)
        ///     .wrap_anywhere()
        ///     .by_line()
        ///     .hanging_indent_leading_whitespace(2);
        /// ```
        [fn(e)] hanging_indent_leading_whitespace / set_hanging_indent_leading_whitespace(extra_cols: u8) => {
            apply_hanging_indent(&mut e.text, crate::text::HangingIndent::LeadingWhitespace { extra_cols });
        };
        /// Attaches optional per-source-line horizontal layout overrides to a [`text`](crate::text()),
        /// [`rich`], or [`text_input`] element.
        ///
        /// Entries are indexed by zero-based `\n`-delimited source line; lines beyond `layouts.len()`
        /// use [`LineLayout::default()`](crate::LineLayout). Non-finite offsets are replaced with
        /// `0.0`, `-0.0` is canonicalised to `0.0`, and trailing default entries are trimmed so an
        /// empty or all-default slice allocates no cold state on plain text.
        ///
        /// On an editable [`text_input`], active IME preedit spanning or inserting newlines remaps
        /// committed line layouts onto display paragraphs without shifting geometry onto later
        /// untouched lines. Passing an empty `Vec` clears existing overrides.
        [fn(e)] line_layouts / set_line_layouts(layouts: Vec<crate::text::LineLayout>) => {
            let mut layouts = layouts;
            for ll in &mut layouts {
                *ll = ll.normalized();
            }
            let trimmed_len = crate::text::trim_line_layouts(&layouts).len();
            layouts.truncate(trimmed_len);
            if let Some(inp) = e.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
                if inp.line_layouts != layouts {
                    inp.line_layouts = layouts;
                    e.sync_input_rich();
                }
            } else if let Some(t) = &mut e.text {
                if layouts.is_empty() {
                    if !t.cold.line_layouts.is_empty()
                        && let Some(extra) = t
                            .cold
                            .get_mut_if_some()
                            .and_then(|c| c.rare.get_mut_if_some())
                            .and_then(|r| r.extra.get_mut_if_some())
                    {
                        extra.line_layouts.clear();
                    }
                } else if t.cold.line_layouts != layouts {
                    t.cold.line_layouts = layouts;
                }
            }
        };
        /// Sets the width of each monospace tab stop in space columns, matching CSS `tab-size`
        /// (default `4`, [`crate::text::DEFAULT_MONO_TAB_COLUMNS`]).
        ///
        /// Applies to text laid out in `Family::Mono` or `Family::SystemMono` and to inline
        /// `Span::mono` runs inside proportional text. Raw `\t` bytes stay intact in the authored
        /// string so UTF-8 byte offsets, [`TextHighlight`](crate::text::TextHighlight) ranges,
        /// cluster hit-testing, selection, copy, and accessibility all preserve the original `\t`.
        ///
        /// Passing the default (`4`) avoids allocating cold text state on plain text.
        [fn(e)] mono_tab_columns / set_mono_tab_columns(columns: std::num::NonZeroU8) => {
            if let Some(t) = &mut e.text && t.cold.mono_tab_columns != columns {
                if columns == crate::text::DEFAULT_MONO_TAB_COLUMNS {
                    if let Some(cold) = t.cold.get_mut_if_some() {
                        cold.mono_tab_columns = columns;
                    }
                } else {
                    t.cold.mono_tab_columns = columns;
                }
                t.clear_shape();
            }
        };
        /// Sets how Parley resolves line height and vertical run alignment for this text element
        /// (default [`LineHeightMode::Relative`](crate::text::LineHeightMode::Relative)).
        ///
        /// - `Relative`: paragraph uses `style.line_px()`, resized spans scale proportionally
        ///   (`style.line_px() / style.size`), and intrinsic height floors at `style.line_px()`.
        /// - `Absolute`: inline runs keep `LineHeight::Absolute(style.line_px())` without resized-span
        ///   proportional scaling, sharing the paragraph baseline.
        /// - `FontMetrics`: runs use `LineHeight::MetricsRelative(1.0)` (their own font metrics) and
        ///   non-empty layouts skip the `style.line_px()` minimum height floor.
        /// - `TopAligned`: pairs `LineHeight::Absolute(style.line_px())` with `VerticalAlign::TOP` so
        ///   mixed-size run boxes align flush to the line box's top edge.
        ///
        /// Passing the default (`Relative`) avoids allocating cold text state on plain text.
        [fn(e)] line_height_mode / set_line_height_mode(mode: crate::text::LineHeightMode) => {
            if let Some(t) = &mut e.text && t.cold.line_height_mode != mode {
                if mode == crate::text::LineHeightMode::Relative {
                    if let Some(extra) = t
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.extra.get_mut_if_some())
                    {
                        extra.line_height_mode = mode;
                    }
                } else {
                    t.cold.line_height_mode = mode;
                }
                t.clear_shape();
            }
        };
        /// Sets the word-breaking mode for this text element (default
        /// [`WordBreak::Normal`](crate::text::WordBreak::Normal)).
        ///
        /// [`WordBreak::KeepHangul`](crate::text::WordBreak::KeepHangul) keeps Hangul words (and
        /// particles after closing brackets, closing quotation marks, or Hanja) together
        /// without changing Chinese or Japanese line breaks. Passing `Normal` avoids allocating
        /// cold text state on plain text.
        [fn(e)] word_break / set_word_break(mode: crate::text::WordBreak) => {
            if let Some(t) = &mut e.text && t.cold.word_break != mode {
                if mode == crate::text::WordBreak::Normal {
                    if let Some(extra) = t
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.extra.get_mut_if_some())
                    {
                        extra.word_break = mode;
                    }
                } else {
                    t.cold.word_break = mode;
                }
                t.clear_shape();
            }
        };
        /// Trims the space above the first line and/or below the last line of this text element or
        /// [`text_input`] (default [`TextBoxTrim::None`](crate::text::TextBoxTrim::None)), matching
        /// CSS `text-box-trim`.
        ///
        /// Pair with [`El::text_box_edge`] to choose which font metrics define the trimmed edges
        /// (defaults to `Text` / `Text`, removing only half-leading). Measured height, baseline
        /// alignment (`items_baseline`), painting, and hit testing follow the trimmed box; glyphs
        /// extending past it (accents, descenders) stay unclipped. Passing `None` avoids allocating
        /// cold text state on plain text.
        [fn(e)] text_box_trim / set_text_box_trim(trim: crate::text::TextBoxTrim) => {
            if let Some(t) = &mut e.text && t.cold.text_box_trim != trim {
                if trim == crate::text::TextBoxTrim::None {
                    if let Some(extra) = t
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.extra.get_mut_if_some())
                    {
                        extra.text_box_trim = trim;
                    }
                } else {
                    t.cold.text_box_trim = trim;
                }
                t.clear_shape();
            }
        };
        /// Sets the over (top) and under (bottom) font-metric edges used when
        /// [`El::text_box_trim`] trims the first and/or last line, matching CSS `text-box-edge`.
        ///
        /// `over` chooses [`TextBoxOver::Text`](crate::text::TextBoxOver::Text) (ascent),
        /// [`Cap`](crate::text::TextBoxOver::Cap), [`Ex`](crate::text::TextBoxOver::Ex), or
        /// [`Content`](crate::text::TextBoxOver::Content) (tallest run/inline box); `under` chooses
        /// [`TextBoxUnder::Text`](crate::text::TextBoxUnder::Text),
        /// [`Alphabetic`](crate::text::TextBoxUnder::Alphabetic), or
        /// [`Content`](crate::text::TextBoxUnder::Content). `(Text, Text)` avoids cold allocation.
        [fn(e)] text_box_edge / set_text_box_edge(over: crate::text::TextBoxOver, under: crate::text::TextBoxUnder) => {
            let edge = crate::text::TextBoxEdge::new(over, under);
            if let Some(t) = &mut e.text && t.cold.text_box_edge != edge {
                if edge == crate::text::TextBoxEdge::TEXT {
                    if let Some(extra) = t
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.extra.get_mut_if_some())
                    {
                        extra.text_box_edge = edge;
                    }
                } else {
                    t.cold.text_box_edge = edge;
                }
                t.clear_shape();
            }
        };
        /// Adds `points` logical points of spacing to each word separator in this text element
        /// (default `0.0`), matching CSS `word-spacing`.
        ///
        /// Non-finite values (`NaN`, `±inf`) are treated as `0.0`, and `-0.0` is normalized to
        /// `0.0`. Passing `0.0` avoids allocating cold text state on plain text. Override an
        /// inline range with [`SpanStyle::word_spacing`](crate::SpanStyle::word_spacing).
        [fn(e)] word_spacing / set_word_spacing(points: f32) => {
            let v = if points.is_finite() && points != 0.0 { points } else { 0.0 };
            if let Some(t) = &mut e.text && t.cold.word_spacing.to_bits() != v.to_bits() {
                if v == 0.0 {
                    if let Some(extra) = t
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.extra.get_mut_if_some())
                    {
                        extra.word_spacing = 0.0;
                    }
                } else {
                    t.cold.word_spacing = v;
                }
                t.clear_shape();
            }
        };
        /// Sets the requested font width (stretch) for face matching and the variable `wdth` axis
        /// on this text element (default [`FontWidth::NORMAL`](crate::text::FontWidth::NORMAL)),
        /// matching CSS `font-stretch` / `font-width`.
        ///
        /// Non-finite or non-positive widths reset to `FontWidth::NORMAL`; valid ratios are
        /// clamped to `0.01..=100.0`. Passing `FontWidth::NORMAL` avoids allocating cold text
        /// state on plain text. Override an inline range with
        /// [`SpanStyle::font_width`](crate::SpanStyle::font_width).
        [fn(e)] font_width / set_font_width(width: crate::text::FontWidth) => {
            let w = width.sanitized();
            if let Some(t) = &mut e.text && t.cold.font_width.ratio().to_bits() != w.ratio().to_bits() {
                if w == crate::text::FontWidth::NORMAL {
                    if let Some(extra) = t
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.extra.get_mut_if_some())
                    {
                        extra.font_width = w;
                    }
                } else {
                    t.cold.font_width = w;
                }
                t.clear_shape();
            }
        };
        /// Controls whether Rune synthesizes faux bold (`weight`) or faux oblique (`style`) when a
        /// font family has no matching face, inherited by descendants (matching CSS
        /// `font-synthesis`).
        ///
        /// Both default to `true`. Real variable-font axes (`wght`, `ital`, `slnt`, `wdth`) are
        /// unaffected. Setting `(true, true)` on a descendant re-enables synthesis beneath an
        /// ancestor that disabled it.
        [fn(e)] font_synthesis / set_font_synthesis(weight: bool, style: bool) => {
            e.cold_mut().font_synthesis = Some(crate::text::FontSynthesis::new(weight, style));
        };
        /// Opts `text` and `rich` elements in this element or subtree into paint-only vertical
        /// baseline calibration (default `false`), inherited by descendants.
        ///
        /// Each shaped run is shifted at paint time so its font face and script's fixed reference
        /// glyphs (such as `H` for Latin or `国`/`國`/`永`/`中` for Han, including fallback fonts)
        /// centre optically on the line box midpoint. Layout, measured size, `items_baseline`, and
        /// editable `text_input` fields are unchanged, so labels stay steady as their text changes.
        /// Line decorations follow one shared per-line shift to stay continuous across mixed-script
        /// runs. Pass `false` on a descendant to opt out beneath an ancestor that enabled it.
        [fn(e)] calibrate_baseline / set_calibrate_baseline(on: bool) => {
            e.cold_mut().calibrate_baseline = Some(on);
        };
        /// Outlines each glyph by `width` points outside its contour in `color`, drawn behind the
        /// glyph fills (matching CSS `paint-order: stroke fill`) so neighbouring glyphs never cover
        /// each other's fills and thin strokes stay crisp.
        ///
        /// `width` is clamped to `0.0..=16.0` points; non-finite, non-positive, or transparent
        /// values clear any existing stroke without allocating cold text state on plain text.
        [fn(e)] text_stroke / set_text_stroke(width: f32, color: Color) => {
            if let Some(t) = &mut e.text {
                if width.is_finite() && width > 0.0 && color.a > 0.0 {
                    let next = Some(text_spec::TextStroke::new(
                        width.min(text_spec::MAX_TEXT_STROKE_WIDTH),
                        color,
                    ));
                    if t.cold.text_stroke != next {
                        t.cold.text_stroke = next;
                    }
                } else if t.cold.text_stroke.is_some()
                    && let Some(extra) = t
                        .cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.extra.get_mut_if_some())
                {
                    extra.text_stroke = None;
                }
            }
        };
    }

    el_cold_setters! {
        /// Keeps this text's height its lines' own, unrounded (22.4 points for a line at a 22.4
        /// line height, 24.375 device pixels for a 19.5 point line at 1.25x), as a browser lays out
        /// a paragraph: a stack of texts lands where a web page's does rather than gaining up to a
        /// pixel per text. Every text does this unless it asks for [`El::rounded_lines`].
        [text(t)] exact_lines() => t.exact_lines = true;
        /// Rounds this text's height up to whole device pixels instead of keeping its lines' own
        /// ([`El::exact_lines`]), as Rune laid out every text before: a box sized by one text keeps
        /// its edges on the pixel grid at any scale.
        [text(t)] rounded_lines() => t.exact_lines = false;
        /// Draw this text in capitals or lower case without changing its string, like SwiftUI's
        /// `textCase`: `text("Text channels").text_case(TextCase::Uppercase)` draws "TEXT CHANNELS".
        /// The dev tree, tools and link labels keep the authored text, and [`Span`] and [`Link`]
        /// ranges stay byte ranges of it. Casing follows `str::to_uppercase`, so "ß" draws "SS".
        /// Text fields draw what is typed and ignore it.
        [text(t)] text_case(case: crate::TextCase) => t.set_case(Some(case));
        /// Spread each wrapped text line except the last to fill the width (text elements only; for flex containers use [`El::justify_center`] / `justify_*`).
        ///
        /// The last line and unwrapped text keep [`El::align`].
        [text(t)] justify() => t.justify = true;
        /// [`El::justify`] with every line break of a paragraph chosen together, as TeX sets
        /// paragraphs (Knuth and Plass's total fit), and spaces that shrink as well as stretch, so
        /// lines read evenly instead of one loose line after a tight one. Each paragraph's last
        /// line keeps natural spacing. Inline boxes stay with the word they touch, and spaces in
        /// [`El::no_wrap_range`]s never break but stretch with their line.
        ///
        /// Proportional, left-to-right text only: monospace, right-to-left, tabbed or block-indented
        /// text keeps greedy justified lines.
        [text(t)] justify_total_fit() => {
            t.justify = true;
            t.flags.set(crate::el::text_spec::TextFlags::TOTAL_FIT, true);
        };
        /// Measure this text as the grapheme at byte `at` of `run`, shaped as one line in the same
        /// style, instead of on its own rounded up to a device pixel. Neighbouring cells of one run
        /// then sit at its fractional, kerned advances and together take its width, and each draws
        /// the run's own glyphs for its grapheme (contextual forms included).
        [text(t)] advance_in(run: &crate::text::Run, at: usize) => {
            TextSpec::ensure_unsealed_isolates(t);
            t.cold.advance_in = Some((run.clone(), at));
        };
    }

    #[cold]
    #[inline(never)]
    fn apply_color_cold(&mut self, c: Color, text_changed: bool) {
        let (update_icon, update_grid) = match self.vis.cold.get() {
            Some(cold) => (
                cold.icon
                    .as_ref()
                    .is_some_and(|(_, ic)| *ic != c || !cold.icon_inked),
                cold.rare
                    .get()
                    .is_some_and(|r| r.grid.is_some() && r.grid_color != Some(c)),
            ),
            None => (false, false),
        };
        if (update_icon || update_grid)
            && let Some(cold) = self.vis.cold.get_mut_if_some()
        {
            if update_icon && let Some((_, ic)) = &mut cold.icon {
                *ic = c;
                cold.icon_inked = true;
            }
            if update_grid && let Some(rare) = cold.rare.get_mut_if_some() {
                rare.grid_color = Some(c);
            }
        }
        if let Some(input_changed) = self.cold.input.as_deref().map(|i| {
            (!i.placeholder_inked && i.placeholder_color != c.alpha(0.4))
                || (!i.caret_inked && i.caret != c)
                || (!i.selection_inked && i.selection != c.alpha(0.2))
        }) {
            if input_changed
                && let Some(i) = self
                    .cold
                    .get_mut_if_some()
                    .and_then(|cold| cold.input.as_deref_mut())
            {
                if !i.placeholder_inked {
                    i.placeholder_color = c.alpha(0.4);
                }
                if !i.caret_inked {
                    i.caret = c;
                }
                if !i.selection_inked {
                    i.selection = c.alpha(0.2);
                }
            }
            if text_changed {
                self.sync_input_rich();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold::{Cold, SharedBox};
    use crate::edit::CodeBlockStyle;
    use crate::text::{HangingIndent, LineHeightMode, LineLayout, SPAN_RADIUS};

    #[test]
    fn default_text_setters_skip_allocations_and_cow_and_clear_when_set() {
        let base = text("hello world").uncopied(0..1);
        let base_spec = base.text.as_deref().unwrap();
        assert!(!base_spec.cold.rare.is_empty());
        assert!(base_spec.cold.rare.extra.is_empty());

        let unchanged = base
            .clone()
            .hanging_indent(0.0)
            .hanging_indent(-0.0)
            .hanging_indent(-4.0)
            .hanging_indent(f32::NAN)
            .hanging_indent(f32::INFINITY)
            .hanging_indent_chars(0)
            .line_layouts(Vec::new())
            .line_layouts(vec![
                LineLayout::default(),
                LineLayout { first_line_x: -0.0, wrap_x: f32::NAN, nowrap: false },
            ])
            .line_height_mode(LineHeightMode::Relative)
            .text_stroke(0.0, Color::WHITE)
            .text_stroke(-0.0, Color::WHITE)
            .text_stroke(-2.0, Color::WHITE)
            .text_stroke(f32::NAN, Color::WHITE)
            .text_stroke(2.0, Color::TRANSPARENT)
            .code_block_style(CodeBlockStyle::DEFAULT)
            .code_line_numbers(false)
            .code_spacing(0.0)
            .copy_breaks(1, 1)
            .selection_color(DEFAULT_SELECTION)
            .span_radius(SPAN_RADIUS)
            .no_wrap_ranges(std::iter::empty())
            .no_wrap_ranges([2..2, 99..120])
            .no_wrap_range(0..0);
        let unchanged_spec = unchanged.text.as_deref().unwrap();
        assert!(unchanged_spec.cold.rare.extra.is_empty());
        assert!(SharedBox::ptr_eq(base.text.as_ref().unwrap(), unchanged.text.as_ref().unwrap()));
        assert!(Cold::ptr_eq(&base_spec.cold, &unchanged_spec.cold));
        assert!(Cold::ptr_eq(&base_spec.cold.rare, &unchanged_spec.cold.rare));

        let plain = text("hello world");
        let plain_unchanged = plain
            .clone()
            .copy_breaks(1, 1)
            .selection_color(DEFAULT_SELECTION)
            .span_radius(SPAN_RADIUS)
            .code_block_style(CodeBlockStyle::DEFAULT)
            .code_line_numbers(false)
            .code_spacing(0.0)
            .no_wrap_ranges(std::iter::empty())
            .no_wrap_ranges([3..3, 50..60])
            .no_wrap_range(0..0);
        assert!(plain_unchanged.text.as_deref().unwrap().cold.is_empty());
        assert!(SharedBox::ptr_eq(plain.text.as_ref().unwrap(), plain_unchanged.text.as_ref().unwrap()));

        let el = text("hello world").uncopied(0..1).hanging_indent(12.0);
        assert_eq!(el.text.as_deref().unwrap().cold.hanging_indent, HangingIndent::Points(12.0));
        let el = el.hanging_indent(f32::NAN);
        assert_eq!(el.text.as_deref().unwrap().cold.hanging_indent, HangingIndent::Points(12.0));
        let el = el.hanging_indent(0.0);
        assert_eq!(el.text.as_deref().unwrap().cold.hanging_indent, HangingIndent::None);
        let el = el.hanging_indent_chars(4);
        assert_eq!(el.text.as_deref().unwrap().cold.hanging_indent, HangingIndent::Chars(4));
        let el = el.hanging_indent_chars(0);
        assert_eq!(el.text.as_deref().unwrap().cold.hanging_indent, HangingIndent::None);
        let el = el.hanging_indent(8.0).hanging_indent(-0.0);
        assert_eq!(el.text.as_deref().unwrap().cold.hanging_indent, HangingIndent::None);

        let el = el.line_layouts(vec![LineLayout { first_line_x: 10.0, wrap_x: 0.0, nowrap: false }]);
        assert_eq!(el.text.as_deref().unwrap().cold.line_layouts.len(), 1);
        let el = el.line_layouts(Vec::new());
        assert!(el.text.as_deref().unwrap().cold.line_layouts.is_empty());

        let el = el.line_height_mode(LineHeightMode::Absolute);
        assert_eq!(el.text.as_deref().unwrap().cold.line_height_mode, LineHeightMode::Absolute);
        let el = el.line_height_mode(LineHeightMode::Relative);
        assert_eq!(el.text.as_deref().unwrap().cold.line_height_mode, LineHeightMode::Relative);

        let el = el.text_stroke(2.0, Color::WHITE);
        assert!(el.text.as_deref().unwrap().cold.text_stroke.is_some());
        let el = el.text_stroke(0.0, Color::WHITE);
        assert!(el.text.as_deref().unwrap().cold.text_stroke.is_none());
        let el = el.text_stroke(2.0, Color::WHITE).text_stroke(2.0, Color::TRANSPARENT);
        assert!(el.text.as_deref().unwrap().cold.text_stroke.is_none());

        let el = el.code_line_numbers(true);
        assert_ne!(el.text.as_deref().unwrap().cold.code_block_style, CodeBlockStyle::DEFAULT);
        let el = el.code_line_numbers(false);
        assert_eq!(el.text.as_deref().unwrap().cold.code_block_style, CodeBlockStyle::DEFAULT);

        let el = el.copy_breaks(2, 2);
        assert_eq!(el.text.as_deref().unwrap().cold.copy_breaks, [2, 2]);
        let el = el.copy_breaks(1, 1);
        assert_eq!(el.text.as_deref().unwrap().cold.copy_breaks, [1, 1]);

        let el = el.selection_color(Color::BLACK);
        assert_eq!(el.text.as_deref().unwrap().cold.selection, Color::BLACK);
        let el = el.selection_color(DEFAULT_SELECTION);
        assert_eq!(el.text.as_deref().unwrap().cold.selection, DEFAULT_SELECTION);

        let el = el.span_radius(2.0);
        assert_eq!(el.text.as_deref().unwrap().cold.span_radius.to_bits(), 2.0_f32.to_bits());
        let el = el.span_radius(-0.0);
        assert_eq!(el.text.as_deref().unwrap().cold.span_radius.to_bits(), 0.0_f32.to_bits());
        let el = el.span_radius(SPAN_RADIUS);
        assert_eq!(el.text.as_deref().unwrap().cold.span_radius.to_bits(), SPAN_RADIUS.to_bits());

        let wrapped = text("hello world").no_wrap_ranges([1..1, 0..3, 2..5, 9..11]);
        let wrapped_spec = wrapped.text.as_deref().unwrap();
        assert_eq!(wrapped_spec.cold.no_wrap_ranges, [(0, 5), (9, 11)]);
        assert!(wrapped_spec.cold.rare.extra.is_empty());

        let list = col().virtual_selection_skip_eager(false);
        assert!(list.cold.is_empty());
        let list = list.virtual_selection_skip_eager(true);
        assert!(list.cold.virtual_selection_skip_eager);
        let list = list.virtual_selection_skip_eager(false);
        assert!(!list.cold.virtual_selection_skip_eager);
    }
}
