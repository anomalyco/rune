//! Span builders: styled ranges, rings and boxes, strikes and overlines, highlights, line fills
//! and the rich style.

use super::*;

impl El {
    /// Per-frame styled or coloured byte ranges (syntax highlights, mentions, inline styles)
    /// painted over a [`text`], [`rich`] or [`text_input`] element without mutating [`TextEdit`].
    /// On a [`text_input`], byte offsets are relative to `edit.text` and shift automatically
    /// across any active IME preedit.
    pub fn spans(mut self, spans: impl Into<Vec<Span>>) -> Self {
        let spans = spans.into();
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.decorations = SharedSpans::from_vec(spans); inp.decorations_with_preedit = false;
            self.sync_input_rich();
        } else if let Some(t) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            t.spans = SharedSpans::from_vec(crate::el::pills::with_pill_colors(&spans, &t.cold.pills));
        }
        self
    }
    /// Like [`El::spans`], sharing an already-flat `Rc<[Span]>` zero-copy on static text elements
    /// with no inline pills.
    pub fn spans_shared(mut self, spans: Rc<[Span]>) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.decorations = SharedSpans::from_shared(spans); inp.decorations_with_preedit = false;
            self.sync_input_rich();
        } else if let Some(t) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            if t.cold.pills.is_empty() && spans_already_flat(&spans) {
                t.spans = SharedSpans::from_shared(spans);
            } else {
                t.spans = SharedSpans::from_vec(crate::el::pills::with_pill_colors(&spans, &t.cold.pills));
            }
        }
        self
    }
    /// Alias for [`El::spans`]: per-frame syntax or highlight [`Span`]s painted over text
    /// (for example `SyntaxTheme::from_kit(&kit).spans(&highlights, code_offset)`).
    pub fn decorations(self, spans: impl Into<Vec<Span>>) -> Self {
        self.spans(spans)
    }
    /// Hide UTF-8 byte `ranges` of a [`text`](crate::text()), [`rich`], or [`text_input`]'s text
    /// without removing them from the authored string (replaces any earlier concealed ranges; pass
    /// an empty iterator to clear).
    ///
    /// Concealed bytes take no advance width and draw nothing, and take precedence over overlapping
    /// [`El::replace_range`] spans. Whole lines or a trailing `\n` may be concealed (for code
    /// folding or suppressing a phantom trailing blank line).
    ///
    /// - On [`text_input`]: caret motion and pointer hit-testing step over hidden ranges,
    ///   accessibility exposes only the visible text with mapped selection offsets, and copy, cut,
    ///   find, and undo operate on the full [`TextEdit::text`] (offsets shift across any active
    ///   IME preedit as [`El::spans`] do).
    /// - On static [`text`](crate::text()) / [`rich`]: follows [`El::text_case`] semantics —
    ///   copying, [`TextSelection::text`](crate::TextSelection::text), accessibility, and
    ///   [`ElementInfo::text`](crate::ElementInfo::text) keep the authored UTF-8 string (including
    ///   leading/trailing hidden bytes when selecting to the edge), input byte ranges
    ///   ([`Span`], [`Link`], [`TextHighlight`](crate::TextHighlight), etc.) remap onto displayed
    ///   bytes, and selection/hit-test byte ranges stay in displayed bytes.
    ///
    /// Ranges are clamped to UTF-8 char boundaries, sorted, and merged when overlapping or
    /// touching. Ignored on [`El::secure`] elements.
    #[inline]
    pub fn conceal(self, ranges: impl IntoIterator<Item = std::ops::Range<usize>>) -> Self {
        let mut iter = ranges.into_iter();
        self.conceal_inner(&mut iter)
    }

    fn conceal_inner(mut self, ranges: &mut dyn Iterator<Item = std::ops::Range<usize>>) -> Self {
        let ranges: Vec<std::ops::Range<usize>> = ranges.collect();
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            if !inp.edit.is_secure() {
                inp.edit.set_concealed(ranges);
                inp.concealed_override = Some(inp.edit.concealed().to_vec());
                if let Some(t) = &mut self.text {
                    t.sync_input_content(&mut inp.edit);
                }
                self.sync_input_pills();
                self.sync_input_rich();
            }
        } else if let Some(t) = &mut self.text
            && !t.redacted
        {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            let canon = crate::text::CaseSource::canonicalize_concealed(&t.content, ranges);
            if canon.is_empty() {
                if let Some(cold) = t.cold.get_mut_if_some()
                    && !cold.concealed.is_empty()
                {
                    cold.concealed.clear();
                    t.clear_shape();
                }
            } else {
                t.cold.concealed = canon;
                t.clear_shape();
            }
        }
        self
    }
    /// Draw literal `replacement` in place of authored UTF-8 byte `range` on a
    /// [`text`](crate::text()), [`rich`], or [`text_input`] without mutating the authored string
    /// (appending to any existing replacements; see [`El::replace_ranges`]).
    #[inline]
    pub fn replace_range(
        self,
        range: std::ops::Range<usize>,
        replacement: impl Into<String>,
    ) -> Self {
        self.replace_range_inner(range, replacement.into())
    }

    fn replace_range_inner(
        mut self,
        range: std::ops::Range<usize>,
        replacement: String,
    ) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            if !inp.edit.is_secure() {
                let mut list = inp.edit.replacements().to_vec();
                list.push((range, replacement));
                inp.edit.set_replacements(list);
                inp.replacements_override = Some(inp.edit.replacements().to_vec());
                if let Some(t) = &mut self.text {
                    t.sync_input_content(&mut inp.edit);
                }
                self.sync_input_pills();
                self.sync_input_rich();
            }
        } else if let Some(t) = &mut self.text
            && !t.redacted
        {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            let len = t.content.len();
            let s = t.content.floor_char_boundary(range.start.min(len));
            let e = t.content.floor_char_boundary(range.end.min(len));
            if s < e {
                let entry = (s as u32, e as u32, replacement);
                let reps = &mut t.cold.replacements;
                let in_order = reps.last().is_none_or(|prev| prev.1 <= entry.0);
                reps.push(entry);
                if !in_order {
                    crate::text::CaseSource::sort_dedup_replacements(reps);
                }
                t.clear_shape();
            }
        }
        self
    }
    /// Draw literal replacement strings in place of authored UTF-8 byte ranges on a
    /// [`text`](crate::text()), [`rich`], or [`text_input`] without mutating the authored string
    /// (replaces any earlier replacements; pass an empty iterator to clear).
    ///
    /// Each replacement is measured at its own width and drawn verbatim (even under
    /// [`El::text_case`] or [`El::text_case_range`]). Empty replacement strings behave as
    /// concealed ranges. Ranges are clamped to UTF-8 char boundaries, sorted stably by
    /// `(start, end)`, and overlapping later entries are skipped while touching non-overlapping
    /// entries stay distinct. Composes with [`El::conceal`] (which takes precedence on overlap)
    /// and [`El::spans`].
    ///
    /// - On [`text_input`]: replacements act as atomic units for caret stepping, hit-testing,
    ///   selection, Backspace/Delete, and accessibility, while copy, cut, find, and undo operate
    ///   on the original [`TextEdit::text`] (shifting across IME preedits).
    /// - On static [`text`](crate::text()) / [`rich`]: follows [`El::text_case`] semantics —
    ///   copying, [`TextSelection::text`](crate::TextSelection::text), accessibility, and
    ///   [`ElementInfo::text`](crate::ElementInfo::text) keep the authored UTF-8 string, input
    ///   byte ranges remap onto displayed bytes, and selection/hit-test byte ranges stay in
    ///   displayed bytes.
    ///
    /// Ignored on [`El::secure`] elements.
    #[inline]
    pub fn replace_ranges<S: Into<String>>(
        self,
        replacements: impl IntoIterator<Item = (std::ops::Range<usize>, S)>,
    ) -> Self {
        let mut iter = replacements.into_iter().map(|(r, s)| (r, s.into()));
        self.replace_ranges_inner(&mut iter)
    }

    fn replace_ranges_inner(
        mut self,
        replacements: &mut dyn Iterator<Item = (std::ops::Range<usize>, String)>,
    ) -> Self {
        let list: Vec<(std::ops::Range<usize>, String)> = replacements.collect();
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            if !inp.edit.is_secure() {
                inp.edit.set_replacements(list);
                inp.replacements_override = Some(inp.edit.replacements().to_vec());
                if let Some(t) = &mut self.text {
                    t.sync_input_content(&mut inp.edit);
                }
                self.sync_input_pills();
                self.sync_input_rich();
            }
        } else if let Some(t) = &mut self.text
            && !t.redacted
        {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            let canon = crate::text::CaseSource::canonicalize_replacements(&t.content, list);
            if canon.is_empty() {
                if let Some(cold) = t.cold.get_mut_if_some()
                    && !cold.replacements.is_empty()
                {
                    cold.replacements.clear();
                    t.clear_shape();
                }
            } else {
                t.cold.replacements = canon;
                t.clear_shape();
            }
        }
        self
    }
    /// An inset `color` border ring `width` points wide inside the rounded [`Span::bg`] of bytes
    /// `start..end`. Touching runs of the range on one line share one ring; wrapped lines each
    /// get their own. No background means no ring. Later overlapping rings win.
    /// Ranges refer to authored UTF-8 bytes and follow text case and truncation. For static
    /// text only: editable text does not rebase these ranges after edits. Rebuild ranges when
    /// replacing the content. During streaming reveal a ringed chip fades with its last word
    /// on each line; selection is painted over the chip and below the glyphs.
    pub fn span_ring(mut self, start: usize, end: usize, color: Color, width: f32) -> Self {
        if let Some(t) = &mut self.text && start < end && width > 0.0 && width.is_finite() {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            t.cold.rings.push((start as u32, end as u32, color, width));
        }
        self
    }
    /// The corner radius in points of this text's rounded [`Span::bg`] backgrounds (4 by
    /// default), as a stylesheet's `border-radius` on one kind of span: a diff's changed words
    /// at 3, say, while inline code keeps 4.
    pub fn span_radius(mut self, radius: f32) -> Self {
        if radius.is_finite() {
            let next = if radius > 0.0 { radius } else { 0.0 };
            if self
                .text
                .as_deref()
                .is_some_and(|t| t.cold.span_radius.to_bits() != next.to_bits())
                && let Some(t) = &mut self.text
            {
                t.cold.span_radius = next;
            }
        }
        self
    }
    /// Inset border rings `(start, end, color, width)` for multiple byte ranges (see [`El::span_ring`]).
    pub fn span_rings(mut self, rings: impl IntoIterator<Item = (usize, usize, Color, f32)>) -> Self {
        for (start, end, color, width) in rings {
            self = self.span_ring(start, end, color, width);
        }
        self
    }
    /// Draws bytes `range` of a [`text`](crate::text()), [`rich`], or [`text_input`] element
    /// inside a padded [`SpanBox`](crate::SpanBox) with its own layout-affecting horizontal
    /// padding, per-corner radii, and optional inset border.
    ///
    /// Unlike [`Span::bg`], `SpanBox` padding reserves horizontal room in the line so adjacent
    /// inline chips (such as a search filter's `from:` key and `ada` value) meet without
    /// overlapping, and distinct adjacent ranges are never merged. UTF-8 byte offsets, selection
    /// and copy remain unchanged. Ranges are authored UTF-8 bytes on char boundaries; empty,
    /// out-of-range, or overlapping ones are skipped. On a [`text_input`], byte offsets are
    /// relative to `edit.text`, map across display transforms and any active IME preedit, and are
    /// omitted while masked (use [`El::inline_code_box`] to style [`Mark::Code`](crate::Mark::Code)
    /// ranges directly without restating them).
    ///
    /// ```no_run
    /// # use rune::{Color, SpanBox, text};
    /// let chip = text("from:ada")
    ///     .span_box(0..5, SpanBox::new().bg(Color::WHITE.alpha(0.12)).pad_x(6.0, 4.0).corners([4.0, 0.0, 0.0, 4.0]))
    ///     .span_box(5..8, SpanBox::new().bg(Color::WHITE.alpha(0.22)).pad_x(4.0, 6.0).corners([0.0, 4.0, 4.0, 0.0]));
    /// ```
    pub fn span_box(self, range: std::ops::Range<usize>, style: crate::text::SpanBox) -> Self {
        self.span_boxes([(range, style)])
    }
    /// Padded [`SpanBox`](crate::SpanBox)es for multiple non-overlapping byte ranges (see [`El::span_box`]).
    #[inline]
    pub fn span_boxes(
        self,
        boxes: impl IntoIterator<Item = (std::ops::Range<usize>, crate::text::SpanBox)>,
    ) -> Self {
        let mut iter = boxes.into_iter();
        self.span_boxes_inner(&mut iter)
    }

    fn span_boxes_inner(
        mut self,
        boxes: &mut dyn Iterator<Item = (std::ops::Range<usize>, crate::text::SpanBox)>,
    ) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            if insert_valid_span_boxes(&inp.edit.text, &mut inp.decoration_span_boxes, boxes) {
                self.sync_input_rich();
            }
            return self;
        }
        let Some(t) = &mut self.text else { return self };
        crate::el::TextSpec::ensure_unsealed_isolates(t);
        for (r, style) in boxes {
            if !valid_span_box(&t.content, &r, style) { continue; }
            let (start, end) = (r.start as u32, r.end as u32);
            if let Some(at) = crate::el::pills::disjoint_insert_at(&t.cold.span_boxes, start, end, |b| (b.start, b.end)) {
                crate::el::pills::insert_at(&mut t.cold.span_boxes, at, crate::text::SpanBoxRun { start, end, style });
                t.clear_shape();
            }
        }
        self
    }
    /// A strikethrough line across bytes `start..end` in `color` (`None`: the span's or text's
    /// colour). Wrapped lines each get their own segment. On a [`text_input`], byte offsets are
    /// relative to `edit.text` and shift across any active IME preedit, as [`El::spans`] do.
    pub fn strike(self, start: usize, end: usize, color: Option<Color>) -> Self {
        self.strikes([(start, end, color)])
    }
    /// Strikethrough lines `(start, end, color)` for multiple byte ranges (see [`El::strike`]).
    #[inline]
    pub fn strikes(self, strikes: impl IntoIterator<Item = (usize, usize, Option<Color>)>) -> Self {
        let mut iter = strikes.into_iter();
        self.line_ranges(&mut iter, |i| &mut i.decoration_strikes, |r| &mut r.strikes)
    }

    /// Appends the non-empty `(start, end, color)` byte ranges to a [`text_input`]'s `input`
    /// list (re-syncing its rich layout when any were added) or a static text's `text` list.
    fn line_ranges(
        mut self,
        ranges: &mut dyn Iterator<Item = (usize, usize, Option<Color>)>,
        input: fn(&mut crate::el::InputSpec) -> &mut Vec<(u32, u32, Option<Color>)>,
        text: fn(&mut crate::el::TextRare) -> &mut Vec<(u32, u32, Option<Color>)>,
    ) -> Self {
        let ranges = ranges
            .filter(|&(s, e, _)| s < e)
            .map(|(s, e, c)| (s as u32, e as u32, c));
        if let Some(inp) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            let list = input(inp);
            let before = list.len();
            list.extend(ranges);
            if list.len() != before {
                self.sync_input_rich();
            }
        } else if let Some(t) = &mut self.text {
            ranges.for_each(|range| {
                crate::el::TextSpec::ensure_unsealed_isolates(t);
                text(&mut t.cold).push(range);
            });
        }
        self
    }
    /// An overline above bytes `start..end` in `color` (`None`: the span's or text's colour),
    /// matching CSS `text-decoration-line: overline` and ANSI SGR 53/55. Wrapped lines each get
    /// their own segment, and overlines coexist with [`Span::underline`] and [`El::strike`]. On
    /// a [`text_input`], byte offsets are relative to `edit.text` and shift across any active
    /// IME preedit, as [`El::spans`] and [`El::strike`] do.
    ///
    /// ```no_run
    /// # use rune::{Color, text};
    /// let el = text("OVER plain").overline(0, 4, Some(Color::WHITE));
    /// ```
    pub fn overline(self, start: usize, end: usize, color: Option<Color>) -> Self {
        self.overlines([(start, end, color)])
    }
    /// Overlines `(start, end, color)` for multiple byte ranges (see [`El::overline`]).
    pub fn overlines(self, overlines: impl IntoIterator<Item = (usize, usize, Option<Color>)>) -> Self {
        let mut iter = overlines.into_iter();
        self.line_ranges(
            &mut iter,
            |i| &mut i.decoration_overlines,
            |r| &mut r.overlines,
        )
    }
    /// A double underline beneath bytes `start..end` in `color` (`None`: the span's or text's
    /// colour), matching CSS `text-decoration: underline double`. Paints two parallel whole-pixel
    /// strokes positioned from the font's underline metrics without splitting glyph runs; wrapped
    /// lines each get their own pair. Ranges follow [`El::text_case`], [`El::isolate`] and
    /// elision, and clear when text is concealed on secure fields. On a [`text_input`], byte
    /// offsets are relative to `edit.text` and shift across any active IME preedit.
    pub fn double_underline(self, start: usize, end: usize, color: Option<Color>) -> Self {
        self.double_underlines([(start, end, color)])
    }
    /// Double underlines `(start, end, color)` for multiple byte ranges (see
    /// [`El::double_underline`]).
    pub fn double_underlines(self, underlines: impl IntoIterator<Item = (usize, usize, Option<Color>)>) -> Self {
        let mut iter = underlines.into_iter();
        self.line_ranges(
            &mut iter,
            |i| &mut i.decoration_double_underlines,
            |r| &mut r.double_underlines,
        )
    }
    /// A double strikethrough across bytes `start..end` in `color` (`None`: the span's or text's
    /// colour), matching CSS `text-decoration: line-through double`. Paints two parallel
    /// whole-pixel strokes centered on the font's strikethrough metric without splitting glyph
    /// runs; wrapped lines each get their own pair. HTML clipboard copy emits `<s>...</s>` while
    /// plain-text copy stays untouched. Ranges follow [`El::text_case`], [`El::isolate`] and
    /// elision, and clear when text is concealed on secure fields. On a [`text_input`], byte
    /// offsets are relative to `edit.text` and shift across any active IME preedit.
    pub fn double_strike(self, start: usize, end: usize, color: Option<Color>) -> Self {
        self.double_strikes([(start, end, color)])
    }
    /// Double strikethroughs `(start, end, color)` for multiple byte ranges (see
    /// [`El::double_strike`]).
    pub fn double_strikes(self, strikes: impl IntoIterator<Item = (usize, usize, Option<Color>)>) -> Self {
        let mut iter = strikes.into_iter();
        self.line_ranges(
            &mut iter,
            |i| &mut i.decoration_double_strikes,
            |r| &mut r.double_strikes,
        )
    }
    /// A paint-only styled line decoration ([`TextDecoration`](crate::TextDecoration): underline,
    /// overline, or strikethrough in solid, double, dotted, dashed, or wavy style, with optional
    /// custom thickness and CSS `text-underline-offset`-style vertical offset) over UTF-8 bytes of
    /// the text.
    ///
    /// Drawn from the shaped layout's glyph boxes without splitting runs or triggering Parley
    /// reshapes. Dotted, dashed, and wavy lines render in a single analytic SDF quad per visual
    /// line. Ranges follow [`El::text_case`], [`El::isolate`], and elision, clear on masked
    /// secure fields, and on a [`text_input`] shift automatically across active IME preedits.
    pub fn text_decoration(mut self, decoration: crate::text::TextDecoration) -> Self {
        if decoration.start >= decoration.end {
            return self;
        }
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.decoration_lines.push(decoration);
            self.sync_input_rich();
        } else if let Some(t) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            t.cold.text_decorations.push(decoration);
        }
        self
    }
    /// Paint-only styled line decorations ([`TextDecoration`](crate::TextDecoration)) over bytes
    /// of the text (see [`El::text_decoration`]).
    pub fn text_decorations(mut self, decorations: impl IntoIterator<Item = crate::text::TextDecoration>) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            let before = inp.decoration_lines.len();
            inp.decoration_lines.extend(decorations.into_iter().filter(|d| d.start < d.end));
            if inp.decoration_lines.len() != before {
                self.sync_input_rich();
            }
        } else if let Some(t) = &mut self.text {
            let mut iter = decorations.into_iter().filter(|d| d.start < d.end);
            if let Some(first) = iter.next() {
                crate::el::TextSpec::ensure_unsealed_isolates(t);
                let target = &mut t.cold.text_decorations;
                target.push(first);
                target.extend(iter);
            }
        }
        self
    }
    /// A [`TextHighlight`](crate::TextHighlight) over bytes of the text, or a collapsed caret
    /// marker ([`TextHighlight::caret`](crate::TextHighlight::caret)).
    ///
    /// Drawn from shaped glyph or cursor boxes without reshaping text or shifting line breaks.
    /// Paint-only by default; call [`TextHighlight::mark`](crate::TextHighlight::mark) to expose
    /// it to assistive technologies. On a [`text_input`], byte offsets are relative to `edit.text`
    /// and shift across concealed ranges and any active IME preedit.
    pub fn text_highlight(mut self, highlight: crate::text::TextHighlight) -> Self {
        if highlight.start >= highlight.end && !highlight.is_caret() {
            return self;
        }
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.highlights.push(highlight);
            self.sync_input_highlights();
        } else if let Some(t) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(t);
            t.cold.highlights.push(highlight);
        }
        self
    }
    /// [`TextHighlight`](crate::TextHighlight)s over bytes of the text (see [`El::text_highlight`]).
    pub fn text_highlights(mut self, highlights: impl IntoIterator<Item = crate::text::TextHighlight>) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            let before = inp.highlights.len();
            inp.highlights.extend(highlights.into_iter().filter(|h| h.start < h.end || h.is_caret()));
            if inp.highlights.len() != before {
                self.sync_input_highlights();
            }
        } else if let Some(t) = &mut self.text {
            let mut iter = highlights.into_iter().filter(|h| h.start < h.end || h.is_caret());
            if let Some(first) = iter.next() {
                crate::el::TextSpec::ensure_unsealed_isolates(t);
                let target = &mut t.cold.highlights;
                target.push(first);
                target.extend(iter);
            }
        }
        self
    }
    /// A display-only full-width line fill and/or left vertical bar ([`LineFill`]) painted under
    /// every visual line intersected by its UTF-8 byte range (see [`El::line_fills`]).
    pub fn line_fill(self, fill: LineFill) -> Self {
        self.line_fills([fill])
    }
    /// Display-only full-width line fills and left bars ([`LineFill`]) painted under text across
    /// the field's full width without mutating [`TextEdit`] or undo history (for fenced code
    /// blocks, block quotes, and similar plain-text decorations). Calling this more than once
    /// appends to earlier fills. On a [`text_input`], byte offsets are relative to `edit.text`
    /// and shift automatically across any active IME preedit, as [`El::decorations`] and
    /// [`El::strikes`] do.
    ///
    /// ```
    /// # use rune::{Color, LineFill, TextEdit, TextStyle, text_input};
    /// # struct App { edit: TextEdit }
    /// # let s = App { edit: TextEdit::default() };
    /// # let body = TextStyle::new(14.0, 400.0);
    /// # let (code_start, code_end, quote_start, quote_end) = (0, 0, 0, 0);
    /// # let (code_bg, quote_bar) = (Color::WHITE, Color::WHITE);
    /// # let _ =
    /// text_input(&s.edit, body)
    ///     .line_fills([LineFill::new(code_start, code_end).bg(code_bg)])
    ///     .line_fills([LineFill::new(quote_start, quote_end).left_bar(2.0, quote_bar)])
    /// # ;
    /// ```
    pub fn line_fills(mut self, fills: impl IntoIterator<Item = LineFill>) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            let before = inp.line_fills.len();
            inp.line_fills.extend(fills.into_iter().filter(LineFill::is_visible));
            if inp.line_fills.len() != before {
                self.sync_input_rich();
            }
        } else if let Some(t) = &mut self.text {
            for f in fills {
                if f.is_visible() {
                    crate::el::TextSpec::ensure_unsealed_isolates(t);
                    t.cold.line_fills.push(f);
                }
            }
        }
        self
    }
    /// Overrides the font family over UTF-8 byte `range` of a [`text`](crate::text()), [`rich`],
    /// or [`text_input`] element (accepts [`Family`](crate::Family),
    /// [`SpanFamily`](crate::SpanFamily), `&str`, or `String`).
    ///
    /// Named families not registered via `AppSpec::fonts` / `add_font` load lazily from the
    /// system on first use, just as [`Family::Named`](crate::Family::Named) on an element does.
    /// On [`text_input`] fields, byte offsets are relative to `edit.text`, shift across concealed
    /// ranges, replacements, and active IME preedit, and are cleared while masked (`.secure()`).
    pub fn span_family(self, range: std::ops::Range<usize>, family: impl Into<crate::text::SpanFamily>) -> Self {
        self.span_style(crate::text::SpanStyle::new(range.start, range.end).family(family))
    }
    /// Overrides the font family over multiple UTF-8 byte ranges (see [`El::span_family`]).
    pub fn span_families<F: Into<crate::text::SpanFamily>>(
        self,
        families: impl IntoIterator<Item = (std::ops::Range<usize>, F)>,
    ) -> Self {
        self.span_styles(families.into_iter().map(|(r, f)| crate::text::SpanStyle::new(r.start, r.end).family(f)))
    }
    /// Adds or overrides one OpenType feature `(tag, value)` (for example `(*b"tnum", 1)` or
    /// `(*b"smcp", 1)`) over UTF-8 byte `range` on top of the element's features. On
    /// [`text_input`] fields, offsets map over `edit.text` like [`El::span_family`].
    pub fn span_feature(self, range: std::ops::Range<usize>, tag: [u8; 4], value: u16) -> Self {
        self.span_style(crate::text::SpanStyle::new(range.start, range.end).feature(tag, value))
    }
    /// Adds or overrides OpenType `(tag, value)` features over UTF-8 byte `range` on top of the
    /// element's features. On [`text_input`] fields, offsets map over `edit.text` like
    /// [`El::span_family`].
    pub fn span_features(
        self,
        range: std::ops::Range<usize>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) -> Self {
        self.span_style(crate::text::SpanStyle::new(range.start, range.end).features(features))
    }
    /// Parses a CSS `font-feature-settings` string (for example `"'tnum' 1, 'smcp' 1"`) and layers
    /// its features over UTF-8 byte `range` on top of the element's features. On [`text_input`]
    /// fields, offsets map over `edit.text` like [`El::span_family`].
    pub fn span_features_css(self, range: std::ops::Range<usize>, css: &str) -> Self {
        self.span_style(crate::text::SpanStyle::new(range.start, range.end).features_css(css))
    }
    /// Shifts the inline baseline over UTF-8 byte `range` by `points` logical points (positive =
    /// raised superscript, negative = lowered subscript) within the same shaped paragraph run.
    ///
    /// Non-finite values are ignored. Uses CSS `line-height: 0` semantics so typical superscripts
    /// and subscripts do not inflate surrounding paragraph line spacing; pass a
    /// [`SpanStyle`](crate::SpanStyle) with
    /// [`expand_line_height(true)`](crate::SpanStyle::expand_line_height) to let the shifted
    /// range expand the line box. Ignored on [`text_input`].
    pub fn span_baseline_offset(self, range: std::ops::Range<usize>, points: f32) -> Self {
        self.span_style(crate::text::SpanStyle::new(range.start, range.end).baseline_offset(points))
    }
    /// Shifts the inline baseline over multiple UTF-8 byte ranges (see
    /// [`El::span_baseline_offset`]).
    pub fn span_baseline_offsets(
        self,
        offsets: impl IntoIterator<Item = (std::ops::Range<usize>, f32)>,
    ) -> Self {
        self.span_styles(offsets.into_iter().map(|(r, pt)| crate::text::SpanStyle::new(r.start, r.end).baseline_offset(pt)))
    }
    /// Overrides the [`LineHeightMode`](crate::LineHeightMode) over UTF-8 byte `range` on top of
    /// the element's paragraph mode (`El::line_height_mode`). Ignored on [`text_input`].
    pub fn span_line_height_mode(
        self,
        range: std::ops::Range<usize>,
        mode: crate::text::LineHeightMode,
    ) -> Self {
        self.span_style(crate::text::SpanStyle::new(range.start, range.end).line_height_mode(mode))
    }
    /// Overrides the content language (BCP 47 tag, such as `"ja"`, `"zh-Hant"`, or `"fr"`) over
    /// UTF-8 byte `range` of a [`text`](crate::text()), [`rich`], or [`text_input`] element.
    /// Empty or malformed tags are ignored.
    pub fn span_lang(self, range: std::ops::Range<usize>, tag: impl AsRef<str>) -> Self {
        self.span_style(crate::text::SpanStyle::new(range.start, range.end).lang(tag))
    }
    /// Overrides the content language over multiple UTF-8 byte ranges (see [`El::span_lang`]).
    pub fn span_langs<S: AsRef<str>>(
        self,
        langs: impl IntoIterator<Item = (std::ops::Range<usize>, S)>,
    ) -> Self {
        self.span_styles(langs.into_iter().map(|(r, t)| crate::text::SpanStyle::new(r.start, r.end).lang(t)))
    }
    /// Attaches a per-range [`SpanStyle`](crate::SpanStyle) (font family, OpenType features,
    /// letter spacing, inline baseline offset, and/or line-height mode) to a
    /// [`text`](crate::text()), [`rich`], or [`text_input`] element.
    ///
    /// On [`text_input`] fields, byte offsets are relative to `edit.text`, shift across concealed
    /// ranges, replacements, and active IME preedit, and are cleared while masked (`.secure()`);
    /// vertical line-box overrides (`baseline_offset`, `expand_line_height`, `line_height_mode`)
    /// stay static-text only and are ignored.
    pub fn span_style(self, style: crate::text::SpanStyle) -> Self {
        self.span_styles([style])
    }
    /// Attaches multiple per-range [`SpanStyle`](crate::SpanStyle) overrides (see
    /// [`El::span_style`]).
    #[inline]
    pub fn span_styles(self, styles: impl IntoIterator<Item = crate::text::SpanStyle>) -> Self {
        let mut iter = styles.into_iter();
        self.span_styles_inner(&mut iter)
    }

    fn span_styles_inner(
        mut self,
        styles: &mut dyn Iterator<Item = crate::text::SpanStyle>,
    ) -> Self {
        if let Some(inp) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            let len = inp.edit.text.len();
            let mut added = false;
            for s in styles {
                let start = (s.start() as usize).min(len);
                let end = (s.end() as usize).min(len);
                if start >= end
                    || !inp.edit.text.is_char_boundary(start)
                    || !inp.edit.text.is_char_boundary(end)
                {
                    continue;
                }
                if let Some(style) = s.with_range(start as u32, end as u32).for_text_input() {
                    inp.span_styles.push(style);
                    added = true;
                }
            }
            if added {
                self.sync_input_rich();
            }
            return self;
        }
        let Some(t) = &mut self.text else { return self };
        crate::el::TextSpec::ensure_unsealed_isolates(t);
        let len = t.content.len();
        let mut added = false;
        for s in styles {
            let start = (s.start() as usize).min(len);
            let end = (s.end() as usize).min(len);
            if !s.has_effect() || start >= end || !t.content.is_char_boundary(start) || !t.content.is_char_boundary(end) {
                continue;
            }
            t.cold.span_styles.push(s.with_range(start as u32, end as u32));
            added = true;
        }
        if added {
            t.clear_shape();
        }
        self
    }
    /// Layers OpenType `(tag, value)` features (for example `[(*b"tnum", 1), (*b"zero", 1)]`) onto
    /// this text element's `TextStyle::features`.
    pub fn font_features(mut self, features: impl IntoIterator<Item = ([u8; 4], u16)>) -> Self {
        let Some(t) = &mut self.text else { return self };
        let mut added = false;
        for (tag, value) in features {
            crate::text::push_feature(&mut t.cold.font_features, tag, value);
            added = true;
        }
        if added {
            t.clear_shape();
        }
        self
    }
    /// Set the visual palette for rich inline marks (`code`, `link`) and paragraph blocks
    /// (`quote`, `code block`, list markers) on a [`text_input`].
    pub fn rich_style(mut self, style: crate::edit::RichStyle) -> Self {
        crate::el::used::mark_edit();
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.rich_style = style;
            self.sync_input_rich();
        } else if let Some(t) = &mut self.text {
            let next = (style != crate::edit::RichStyle::default()).then_some(style);
            if t.cold.rich_style != next { t.cold.rich_style = next; }
        }
        self
    }
    fn update_code_block_style(mut self, f: impl FnOnce(crate::edit::CodeBlockStyle) -> crate::edit::CodeBlockStyle) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.code_block_style = f(inp.code_block_style);
            self.sync_input_rich();
        } else if let Some(t) = &mut self.text {
            let cur = t.cold.code_block_style;
            let next = f(cur);
            if cur != next {
                t.cold.code_block_style = next;
            }
        }
        self
    }
    /// Set the [`CodeBlockStyle`](crate::CodeBlockStyle) (gutter line numbers, inner padding,
    /// outer vertical spacing, and gutter colours) for [`Block::Code`](crate::Block::Code) runs
    /// inside a rich [`text_input`].
    pub fn code_block_style(self, style: crate::edit::CodeBlockStyle) -> Self {
        self.update_code_block_style(|_| style)
    }
    /// Show 1-based right-aligned monospace line numbers in a left gutter inside every
    /// [`Block::Code`](crate::Block::Code) run on a rich [`text_input`], shifting code text,
    /// caret, selection, and hit-testing cleanly past the gutter.
    pub fn code_line_numbers(self, on: bool) -> Self {
        self.update_code_block_style(|s| s.line_numbers(on))
    }
    /// Inner horizontal (`pad_x`) and vertical (`pad_y`) padding in points inside each
    /// [`Block::Code`](crate::Block::Code) background rectangle on a rich [`text_input`].
    pub fn code_padding(self, pad_x: f32, pad_y: f32) -> Self {
        self.update_code_block_style(|s| s.padding(pad_x, pad_y))
    }
    /// Outer vertical spacing (margin) in points above and below each contiguous
    /// [`Block::Code`](crate::Block::Code) block on a rich [`text_input`].
    pub fn code_spacing(self, margin_y: f32) -> Self {
        self.update_code_block_style(|s| s.spacing(margin_y))
    }
    /// Set the colour of [`Block::Code`](crate::Block::Code) gutter line numbers when
    /// [`El::code_line_numbers`] is enabled.
    pub fn code_line_number_color(self, color: Color) -> Self {
        self.update_code_block_style(|s| s.line_number_color(color))
    }
    /// Set the colour of the 1 pt vertical gutter divider between [`Block::Code`](crate::Block::Code)
    /// line numbers and code text. Pass [`Color::TRANSPARENT`] to hide the divider.
    pub fn code_gutter_divider(self, color: Color) -> Self {
        self.update_code_block_style(|s| s.gutter_divider(color))
    }
    /// Draw [`Mark::Code`](crate::Mark::Code) ranges inside a rich [`text_input`] with a padded
    /// [`SpanBox`](crate::SpanBox) instead of the default paint-only 2 pt background overhang.
    ///
    /// Horizontal padding reserves layout room so neighbouring text, wrapping, caret placement,
    /// selection, and hit-testing follow the box while the text stays editable. When `style` has
    /// no fill set, [`RichStyle::code_bg`](crate::RichStyle::code_bg) is used (pass
    /// `.bg(Color::TRANSPARENT)` for no fill). Explicit [`El::span_box`] ranges win on overlap.
    pub fn inline_code_box(mut self, style: crate::text::SpanBox) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut())
            && inp.inline_code_box != Some(style)
        {
            inp.inline_code_box = Some(style);
            self.sync_input_rich();
        }
        self
    }
}

#[inline]
fn valid_span_box(text: &str, r: &std::ops::Range<usize>, style: crate::text::SpanBox) -> bool {
    r.start < r.end && r.end <= text.len() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end) && style.has_effect()
}

fn insert_valid_span_boxes(
    text: &str,
    dst: &mut Vec<crate::text::SpanBoxRun>,
    boxes: &mut dyn Iterator<Item = (std::ops::Range<usize>, crate::text::SpanBox)>,
) -> bool {
    let mut added = false;
    for (r, style) in boxes {
        if !valid_span_box(text, &r, style) { continue; }
        let (start, end) = (r.start as u32, r.end as u32);
        if let Some(at) = crate::el::pills::disjoint_insert_at(dst, start, end, |b| (b.start, b.end)) {
            crate::el::pills::insert_at(dst, at, crate::text::SpanBoxRun { start, end, style });
            added = true;
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::SpanBox;

    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
    const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

    #[test]
    fn span_boxes_sorted_reverse_touching_and_first_writer_wins() {
        let a = SpanBox::new().bg(RED);
        let b = SpanBox::new().bg(GREEN);
        let c = SpanBox::new().bg(BLUE);

        let mut el = crate::el::text("0123456789")
            .span_box(0..3, a)
            .span_box(3..6, b)
            .span_box(6..9, c)
            .span_box(2..2, c)
            .span_box(0..99, c)
            .span_box(9..10, SpanBox::new());
        el.text.as_mut().unwrap().key_shape(1.0);
        let keyed = el.text.as_deref().unwrap().shape();
        assert!(keyed.is_some());

        let el = el.span_boxes([(0..3, c), (2..4, c), (4..5, c), (5..7, a), (1..8, a)]);
        let spec = el.text.as_deref().unwrap();
        let got: Vec<(u32, u32, SpanBox)> =
            spec.cold.span_boxes.iter().map(|r| (r.start, r.end, r.style)).collect();
        assert_eq!(got, [(0, 3, a), (3, 6, b), (6, 9, c)]);
        assert_eq!(spec.shape(), keyed);

        let rev = crate::el::text("0123456789").span_boxes([(6..9, c), (0..3, a), (3..6, b)]);
        let rev_got: Vec<(u32, u32, SpanBox)> =
            rev.text.as_deref().unwrap().cold.span_boxes.iter().map(|r| (r.start, r.end, r.style)).collect();
        assert_eq!(rev_got, [(0, 3, a), (3, 6, b), (6, 9, c)]);

        let bad = crate::el::text("abc").span_boxes([(1..1, a), (0..9, a), (0..2, SpanBox::new())]);
        assert!(bad.text.as_deref().unwrap().cold.get().is_none());
    }
}
