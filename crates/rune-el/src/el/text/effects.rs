//! Live text binding, per-range casing, glyph shadows and gradients, and the list marker disc.

use super::*;

impl El {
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
            crate::el::TextSpec::ensure_unsealed_isolates(spec);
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
        crate::el::TextSpec::ensure_unsealed_isolates(t);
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

    /// Outlines glyphs in UTF-8 byte `range` by `width` points outside their contour in `color`,
    /// drawn behind glyph fills and overriding any whole-element [`El::text_stroke`] on `range`.
    ///
    /// When multiple per-range stroke calls overlap, later calls win. `width` is clamped to
    /// `0.0..=16.0` points. Passing a finite non-positive `width` or transparent `color`
    /// suppresses an earlier element-level or per-range stroke on `range` (and is a no-op without
    /// allocating cold text state when no stroke is set). Non-finite widths and empty, inverted,
    /// or non-char-boundary ranges are ignored.
    pub fn text_stroke_range(
        self,
        range: std::ops::Range<usize>,
        width: f32,
        color: Color,
    ) -> Self {
        self.text_stroke_ranges([(range, text_spec::TextStroke::new(width, color))])
    }

    /// Applies multiple per-range glyph outline strokes (see [`El::text_stroke_range`]).
    pub fn text_stroke_ranges(
        mut self,
        ranges: impl IntoIterator<Item = (std::ops::Range<usize>, text_spec::TextStroke)>,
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
        let len = t.content.len().min(u32::MAX as usize);
        for (r, stroke) in ranges {
            if !stroke.width.is_finite() {
                continue;
            }
            let start = r.start.min(len);
            let end = r.end.min(len);
            if start >= end
                || !t.content.is_char_boundary(start)
                || !t.content.is_char_boundary(end)
            {
                continue;
            }
            if stroke.width > 0.0 && stroke.color.a > 0.0 {
                let st = text_spec::TextStroke::new(
                    stroke.width.min(text_spec::MAX_TEXT_STROKE_WIDTH),
                    stroke.color,
                );
                t.cold.text_stroke_ranges.push((start as u32, end as u32, Some(st)));
            } else if t.cold.text_stroke.is_some() || !t.cold.text_stroke_ranges.is_empty() {
                t.cold.text_stroke_ranges.push((start as u32, end as u32, None));
            }
        }
        self
    }

    /// Draws a CSS-style drop shadow behind glyphs in UTF-8 byte `range`, overriding any
    /// whole-element [`El::text_shadow`] layers on `range`.
    ///
    /// When multiple per-range shadow calls overlap, later calls win. `blur` is clamped to
    /// `0.0..=32.0` points (`blur = 2σ`). Passing a transparent `color` (with finite offsets and
    /// blur) suppresses earlier element-level or per-range shadows on `range` (and is a no-op
    /// without allocating cold text state when no shadow is set). Non-finite parameters and empty,
    /// inverted, or non-char-boundary ranges are ignored.
    pub fn text_shadow_range(
        self,
        range: std::ops::Range<usize>,
        dx: f32,
        dy: f32,
        blur: f32,
        color: Color,
    ) -> Self {
        self.text_shadow_ranges([(range, text_spec::TextShadow::new(dx, dy, blur, color))])
    }

    /// Applies multiple per-range glyph drop shadows (see [`El::text_shadow_range`]).
    pub fn text_shadow_ranges(
        mut self,
        ranges: impl IntoIterator<Item = (std::ops::Range<usize>, text_spec::TextShadow)>,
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
        let len = t.content.len().min(u32::MAX as usize);
        let norm = |v: f32| if v == 0.0 { 0.0 } else { v };
        for (r, shadow) in ranges {
            if !shadow.x.is_finite() || !shadow.y.is_finite() || !shadow.blur.is_finite() {
                continue;
            }
            let start = r.start.min(len);
            let end = r.end.min(len);
            if start >= end
                || !t.content.is_char_boundary(start)
                || !t.content.is_char_boundary(end)
            {
                continue;
            }
            if shadow.color.a > 0.0 {
                let sh = text_spec::TextShadow {
                    x: norm(shadow.x),
                    y: norm(shadow.y),
                    blur: norm(shadow.blur.clamp(0.0, text_spec::MAX_TEXT_SHADOW_BLUR)),
                    color: shadow.color,
                };
                t.cold.text_shadow_ranges.push((start as u32, end as u32, Some(sh)));
            } else if !t.cold.text_shadows.is_empty() || !t.cold.text_shadow_ranges.is_empty() {
                t.cold.text_shadow_ranges.push((start as u32, end as u32, None));
            }
        }
        self
    }

    /// Removes all glyph drop shadows added via [`El::text_shadow`] or [`El::text_shadows`].
    #[inline]
    pub fn clear_text_shadows(&mut self) -> &mut Self {
        if let Some(t) = &mut self.text
            && let Some(extra) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                .and_then(|r| r.extra.get_mut_if_some())
        {
            extra.text_shadows.clear();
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
                // Latch before storing so Thin LTO strips gradient glyph shading when unused.
                crate::el::used::mark_text_gradient();
                if t.cold.text_gradient != next { t.cold.text_gradient = next; }
            } else if let Some(extra) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                .and_then(|r| r.extra.get_mut_if_some())
            {
                extra.text_gradient = None;
            }
        }
        self
    }

    /// Lays out this single-line, non-selectable text element along a [`TextPath`](crate::TextPath).
    ///
    /// Shapes text through Rune's own font resolution, fallback, spans, and
    /// [`TextStyle`](crate::TextStyle), placing each shaped cluster at its advance midpoint along
    /// the path, rotating glyphs to the path's forward tangent, clipping clusters whose midpoint
    /// falls outside `0..=path_length`, and exposing one accessibility text node without per-glyph
    /// offscreen layers. Ignored on non-text elements and editable text fields.
    #[inline]
    pub fn text_path(mut self, path: crate::el::TextPath) -> Self {
        self.set_text_path(Some(path));
        self
    }

    /// [`El::text_path`] in place; pass `None` to restore normal horizontal text layout.
    #[inline]
    pub fn set_text_path(&mut self, path: Option<crate::el::TextPath>) -> &mut Self {
        if self.cold.input.is_some() {
            return self;
        }
        if let Some(t) = &mut self.text {
            if let Some(path) = path {
                crate::el::TextSpec::ensure_unsealed_isolates(t);
                rune_core::render_used::mark_layer_isolation();
                t.selectable = false;
                t.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, false);
                let next = Some(Box::new(path));
                let changed = match (&t.cold.text_path, &next) {
                    (Some(a), Some(b)) => !a.eq_bits(b),
                    _ => true,
                };
                if changed {
                    t.cold.text_path = next;
                }
            } else if let Some(extra) = t
                .cold
                .get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                .and_then(|r| r.extra.get_mut_if_some())
            {
                extra.text_path = None;
            }
        }
        self
    }

    /// A filled disc in a list's outside marker column. The column's inline end is where the
    /// item's text begins; its top is the top of the first line. Its width, and thus wrapping,
    /// is up to the caller. The disc's diameter and inset resolve from the primary font's
    /// metrics in whole device pixels during layout, also after a zoom or display change.
    pub fn outside_list_disc(mut self, font: TextStyle) -> Self {
        let (a, d) = crate::hooks::primary_extents(font).unwrap_or((0.8, 0.2));
        self.cold_mut().list_disc = Some([a * font.size, d.abs() * font.size, font.line_px()]);
        self.radius(999.0).a11y_hidden()
    }
}
