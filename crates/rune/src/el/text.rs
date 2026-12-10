//! Text builders: font, spans and decorations, input pills, wrapping and truncation, reveal,
//! links, placeholder and caret, selection, and edit callbacks.

use super::*;
use crate::el::layout::{el_cold_setters, el_setter_pairs};

mod pills;
pub use pills::InputPress;
#[cfg(test)]
mod pills_preedit_tests;
mod secret;
pub use secret::{secret_edit_access, secret_edit_access_opt, secret_input};
#[cfg(test)]
mod secret_tests;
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

fn apply_hanging_indent(t: &mut TextSpec, next: crate::text::HangingIndent) {
    if next.is_none() {
        if let Some(rare) = t
            .cold
            .get_mut_if_some()
            .and_then(|c| c.rare.get_mut_if_some())
        {
            rare.hanging_indent = next;
        }
    } else if t.cold.hanging_indent != next {
        t.cold.hanging_indent = next;
    }
}

impl El {
    /// This element's static text, when it has one: a text or rich element's [`TextSpec`], not a
    /// field's ([`El::pill`] and friends do nothing on a field, which styles its own pills).
    #[inline]
    pub(crate) fn static_text_mut(&mut self) -> Option<&mut crate::cold::SharedBox<TextSpec>> {
        if self.cold.input.is_some() {
            return None;
        }
        self.text.as_mut()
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
                if let Some(mut src) = t.take_source() {
                    text_spec::wipe_string(&mut src.text);
                }
            } else {
                t.content = content;
                t.clear_shape();
                t.clear_source();
            }
            t.spans.clear();
            if let Some(cold) = t.cold.get_mut_if_some() {
                cold.clear_content_ranges(redacted);
            }
        }
    }

    el_setter_pairs! {
        [fn(e)] font / set_font(s: TextStyle) => {
            if let Some(t) = &mut e.text {
                t.set_style(s);
            }
            if e.cold.input.is_some() {
                e.sync_input_rich();
            }
        };
        [fn(e)] color / set_color(c: Color) => {
            if let Some(t) = &mut e.text {
                t.color = c;
                t.set_inked(true);
            }
            if let Some(cold) = e.vis.cold.get_mut_if_some()
                && let Some((_, ic)) = &mut cold.icon
            {
                *ic = c;
                cold.icon_inked = true;
            }
            let has_input = if let Some(i) = e.cold.get_mut_if_some().and_then(|cold| cold.input.as_deref_mut()) {
                if !i.placeholder_inked { i.placeholder_color = c.alpha(0.4); }
                if !i.caret_inked { i.caret = c; }
                if !i.selection_inked { i.selection = c.alpha(0.2); }
                true
            } else {
                false
            };
            if has_input {
                e.sync_input_rich();
            }
        };
        [fn(e)] align / set_align(a: Align) => {
            if let Some(t) = &mut e.text {
                t.align = a;
            }
        };
        /// Vertically aligns a text element's or [`text_input`]'s laid-out lines
        /// inside its content box when the box is taller than the text, as CSS Box Alignment
        /// `align-content` does (`Align::Center` matches HTML `<input type="text">` vertical
        /// centring). Defaults to [`Align::Start`] (top of the content box).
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
        [fn(e)] align_y / set_align_y(a: Align) => {
            if let Some(t) = &mut e.text && t.cold.align_y != a {
                t.cold.align_y = a;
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
            if let Some(next) = crate::text::HangingIndent::points(points)
                && let Some(t) = &mut e.text
            {
                apply_hanging_indent(t, next);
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
            if let Some(t) = &mut e.text {
                apply_hanging_indent(t, crate::text::HangingIndent::chars(chars));
            }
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
                    if let Some(rare) = t.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                        rare.line_layouts.clear();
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
                    if let Some(rare) = t.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                        rare.line_height_mode = mode;
                    }
                } else {
                    t.cold.line_height_mode = mode;
                }
                t.clear_shape();
            }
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
                } else if let Some(rare) = t.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                    rare.text_stroke = None;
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
        /// Spread each wrapped line but the last to fill the width; the last line and unwrapped text
        /// keep [`El::align`].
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
        [text(t)] advance_in(run: &crate::text::Run, at: usize) =>
            t.cold.advance_in = Some((run.clone(), at));
    }

    /// Paint the latest text in this element's fixed layout box without rebuilding the view or
    /// reflowing siblings. `text("00:00")` reserves that placeholder's size; explicit
    /// `.size(w, h)` also works, and overflow is clipped.
    ///
    /// Plain single-line text (including [`El::truncate_fade`]) shapes one line directly.
    /// [`El::wrap`], [`El::truncate`] (and `truncate_middle` / `truncate_head`), and
    /// [`El::max_lines`] re-wrap or re-elide inside the existing box width. [`El::inline`] boxes
    /// stay in flow and reposition their child elements on every live update (a box placed at the
    /// end of a non-empty placeholder stays anchored at the end as length changes; any earlier
    /// offset stays at its authored byte clamped down to the nearest UTF-8 char boundary). Where
    /// plain string replacement cannot apply (a text editor, non-text element, [`El::spans`],
    /// [`El::reveal`], [`El::secure`], links, pills, or byte-indexed text decorations), the
    /// binding is ignored and the element keeps its authored text without panicking (emitting a
    /// once-per-site warning on stderr in debug builds unless `RUNE_PERF_WARN=0`).
    ///
    /// ```no_run
    /// # use rune::{LiveText, text};
    /// let caption = LiveText::new("Starting...");
    /// let el = text("Placeholder").size(160.0, 40.0).max_lines(2).live_text(&caption);
    /// caption.set("Live caption that wraps and elides inside the box");
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn live_text(self, value: &crate::LiveText) -> Self {
        self.bind_live_text(value, false)
    }

    /// Like [`El::live_text`], and each change whose measured size or first-line baseline differs
    /// re-measures this element in place: layout runs again without calling `view`, and any rects
    /// that move animate on their layout spring (as in an animated commit). Use
    /// [`LiveText::set_instant`](crate::LiveText::set_instant), [`El::instant_changes`], or
    /// Reduce Motion to land in one frame.
    ///
    /// Unwrapped updates whose measured width, height, and baseline are unchanged (such as
    /// tabular-digit ticks), and elements with definite pixel width and height outside a baseline
    /// row, stay on the zero-layout fast path. Wrapped text ([`El::wrap`], [`El::max_lines`])
    /// reflows its height and moves siblings automatically. Incompatible elements degrade with
    /// the same debug warning as [`El::live_text`].
    ///
    /// ```no_run
    /// # use rune::{LiveText, row, text};
    /// let status = LiveText::new("Idle");
    /// let pill = row().px(10.0).child(text("Idle").live_text_reflow(&status));
    /// status.set("Agent inspecting");
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn live_text_reflow(self, value: &crate::LiveText) -> Self {
        self.bind_live_text(value, true)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    fn bind_live_text(mut self, value: &crate::LiveText, reflow: bool) -> Self {
        if self.cold.input.is_none()
            && let Some(spec) = &mut self.text
        {
            spec.cold.live = Some(value.clone());
            spec.cold.live_reflow = reflow;
            #[cfg(debug_assertions)]
            {
                spec.cold.live_source = Some(std::panic::Location::caller());
            }
            return self;
        }
        #[cfg(debug_assertions)]
        {
            let reason = if self.cold.input.is_some() {
                "it is an editable text field"
            } else {
                "it is not a text element"
            };
            crate::tooling::perf_warn::live_text_ignored(
                Some(std::panic::Location::caller()),
                reason,
            );
        }
        self
    }

    /// Draw UTF-8 byte `range` of a static [`text`](crate::text()) or [`rich`] element in
    /// `case` without changing its authored string (matching CSS `text-transform` on an inline
    /// span).
    ///
    /// Overrides any whole-element [`El::text_case`] on `range`; when multiple per-range casing
    /// calls overlap, later calls win. Copying, [`TextSelection::text`](crate::TextSelection::text),
    /// accessibility, and [`ElementInfo::text`](crate::ElementInfo::text) preserve the authored
    /// UTF-8 text; [`Span`], [`Link`], [`TextHighlight`](crate::TextHighlight), and other
    /// authored byte ranges remap onto the displayed bytes; selection and hit-test byte offsets
    /// stay in displayed bytes (matching [`El::text_case`]). Out-of-bounds ends clamp to the
    /// text length; empty, inverted, or non-char-boundary ranges are skipped without allocating
    /// cold text state. Ignored on [`text_input`] and [`El::secure`] elements.
    pub fn text_case_range(self, range: std::ops::Range<usize>, case: crate::TextCase) -> Self {
        self.text_case_ranges([(range, case)])
    }

    /// Draw multiple UTF-8 byte ranges of a static [`text`](crate::text()) or [`rich`] element
    /// with per-range [`TextCase`](crate::TextCase) overrides (see [`El::text_case_range`]).
    pub fn text_case_ranges(
        mut self,
        ranges: impl IntoIterator<Item = (std::ops::Range<usize>, crate::TextCase)>,
    ) -> Self {
        if self.cold.input.is_some() {
            return self;
        }
        let Some(t) = &mut self.text else {
            return self;
        };
        if t.redacted {
            return self;
        }
        let len = t.content.len();
        let mut added = false;
        for (r, case) in ranges {
            let start = r.start.min(len);
            let end = r.end.min(len);
            if start >= end
                || !t.content.is_char_boundary(start)
                || !t.content.is_char_boundary(end)
            {
                continue;
            }
            t.cold.case_ranges.push((start as u32, end as u32, case));
            added = true;
        }
        if added {
            t.clear_shape();
        }
        self
    }

    /// Draws a CSS-style drop shadow behind each glyph, offset by `(dx, dy)` points with CSS
    /// blur radius `blur` (`blur = 2σ`, clamped to `0.0..=32.0`; `0.0` draws a crisp hard drop
    /// shadow). Repeated calls stack shadows in order. Non-finite parameters or transparent
    /// colours are ignored without allocating cold text state.
    #[inline]
    pub fn text_shadow(mut self, dx: f32, dy: f32, blur: f32, color: Color) -> Self {
        self.add_text_shadow(text_spec::TextShadow::new(dx, dy, blur, color));
        self
    }

    /// Appends multiple glyph drop shadows (see [`El::text_shadow`]).
    pub fn text_shadows(
        mut self,
        shadows: impl IntoIterator<Item = text_spec::TextShadow>,
    ) -> Self {
        for sh in shadows {
            self.add_text_shadow(sh);
        }
        self
    }

    /// Appends one glyph drop shadow in place (see [`El::text_shadow`]).
    #[inline]
    pub fn add_text_shadow(&mut self, shadow: text_spec::TextShadow) -> &mut Self {
        if shadow.x.is_finite()
            && shadow.y.is_finite()
            && shadow.blur.is_finite()
            && shadow.color.a > 0.0
            && let Some(t) = &mut self.text
        {
            let norm = |v: f32| if v == 0.0 { 0.0 } else { v };
            let sh = text_spec::TextShadow {
                x: norm(shadow.x),
                y: norm(shadow.y),
                blur: norm(shadow.blur.clamp(0.0, text_spec::MAX_TEXT_SHADOW_BLUR)),
                color: shadow.color,
            };
            t.cold.text_shadows.push(sh);
        }
        self
    }

    /// Removes all glyph drop shadows added via [`El::text_shadow`] or [`El::text_shadows`].
    #[inline]
    pub fn clear_text_shadows(&mut self) -> &mut Self {
        if let Some(t) = &mut self.text
            && let Some(rare) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
        {
            rare.text_shadows.clear();
        }
        self
    }

    /// Fills this text element's glyphs with a linear [`Gradient`](crate::Gradient) mapped across
    /// the element's text box, matching CSS `background: linear-gradient(...); background-clip:
    /// text; -webkit-text-fill-color: transparent`.
    ///
    /// The gradient spans all wrapped lines seamlessly while preserving kerning, text selection,
    /// inline spans, [`El::text_stroke`], [`El::text_shadow`], and [`El::opacity`]. Passing an
    /// empty gradient clears any existing text gradient without allocating cold text state on
    /// plain text.
    #[inline]
    pub fn text_gradient(mut self, gradient: crate::Gradient) -> Self {
        let next = (!gradient.is_empty()).then_some(gradient);
        self.set_text_gradient(next);
        self
    }

    /// [`El::text_gradient`] in place; pass `None` or an empty gradient to restore flat ink.
    #[inline]
    pub fn set_text_gradient(&mut self, gradient: Option<crate::Gradient>) -> &mut Self {
        if let Some(t) = &mut self.text {
            let next = gradient.filter(|g| !g.is_empty()).map(Box::new);
            if next.is_some() {
                if t.cold.text_gradient != next {
                    t.cold.text_gradient = next;
                }
            } else if let Some(rare) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
            {
                rare.text_gradient = None;
            }
        }
        self
    }

    /// A filled disc in a list's outside marker column. The column's inline end is where the
    /// item's text begins; its top is the top of the first line. Its width, and thus wrapping,
    /// is up to the caller. The disc's diameter and inset resolve from the primary font's
    /// metrics in whole device pixels during layout, also after a zoom or display change.
    pub fn outside_list_disc(mut self, font: TextStyle) -> Self {
        let (a, d) = crate::text::primary_extents(font).unwrap_or((0.8, 0.2));
        self.cold_mut().list_disc = Some([a * font.size, d.abs() * font.size, font.line_px()]);
        self.radius(999.0).a11y_hidden()
    }
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
