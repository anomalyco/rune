//! `El::dir_by_paragraph`: each paragraph of a text in the direction of its own words, as CSS's
//! `unicode-bidi: plaintext` lays a block's paragraphs out.
use super::*;
use rune_text_types::paragraph_ranges as paragraphs;

impl El {
    /// Lays out each newline-ended line as its own `Layout`, reusing
    /// unchanged lines across commits (shaping only changed lines; per-commit keying reuses
    /// unchanged prefix and suffix keys even when layout spans are present, and long
    /// plain/colour-only ASCII interiors in a
    /// start-aligned, LTR, fixed-pitch monospace face wait as runs even when other lines carry
    /// layout spans; if the monospace slot resolves to a proportional fallback—such as on a host
    /// with no monospace font installed and none bundled—lines shape eagerly instead) while staying
    /// one selectable text element in its own direction.
    ///
    /// Works on both wrapped and unwrapped (`El::nowrap`) multi-line text. Silently falls back to a
    /// single layout when the text is truncated or line-clamped, is live (`El::live` /
    /// `El::advance_in`), is redacted, is multi-column, is a single-line input, or is a shared-run
    /// cell (multi-line inputs already lay out by paragraph); a text flight landing on a `by_line`
    /// node is dropped so the text appears in place without flying.
    pub fn by_line(mut self) -> El {
        if let Some(t) = self.text.as_mut() {
            t.by_line = true;
        }
        self
    }

    /// Overrides viewport-bounded background shaping and off-screen paragraph eviction for a
    /// clipped multi-line [`text_input`].
    ///
    /// Defaults to `None`, which automatically enables viewport-bounded shaping (one viewport
    /// margin) and continuous off-screen eviction once the displayed text reaches 64 KiB, keeping
    /// the caret, all selections, active IME composition, and text highlights pinned. Pass `true`
    /// to enable it on smaller inputs, or `false` to drain and retain the entire document.
    pub fn viewport_text_fill(mut self, enabled: impl Into<Option<bool>>) -> El {
        if let Some(inp) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            inp.viewport_text_fill = enabled.into();
        }
        self
    }

    /// Lays each paragraph of this text (a line a newline ends) out in the direction of its own
    /// first strong character, as CSS's `unicode-bidi: plaintext` does: right to left when that's
    /// Arabic or Hebrew, else left to right, left to right too when it has none, whatever
    /// direction the element itself lays out in. Each paragraph's lines start at its own start
    /// edge. The element's box, padding and place stay where its direction puts them.
    ///
    /// Call it last, after the text's spans, links, pills, highlights and copy settings. A text
    /// whose paragraphs all take one direction stays one text. One whose paragraphs differ
    /// becomes a column of one text per paragraph, which a selection crosses as one inside a
    /// [`El::selection_group`] and copies joined by newlines. A multi-line text field stays one
    /// field and lays each paragraph out in its own direction as it's edited, its mention pills
    /// isolated (`@src/app.ts` stays left to right on an Arabic line), as a `contenteditable`
    /// with `unicode-bidi: plaintext` does; its own direction (`El::dir(Direction::Auto)`)
    /// comes from its text outside its pills, and left to right while it's empty, its
    /// placeholder laid out in the placeholder's own. A secure, live, truncated or
    /// line-clamped text, or a one-line field, stays one text in its first paragraph's direction.
    pub fn dir_by_paragraph(mut self) -> El {
        let Some(t) = self.text.as_mut() else { return self };
        let next = step_text_dir(t.dir(), TextDirEvent::ByParagraph);
        t.set_dir(next);
        t.clear_shape();
        if self.cold.input.is_some() {
            return self;
        }
        // Each paragraph's direction skips its isolates, and its piece takes their marks.
        t.apply_isolates();
        let paragraphs = paragraphs(&t.content);
        // A paragraph with no strong character reads the way the one before it does, and the
        // first ones the way the element does (None here, as it isn't flattened yet).
        let mut dirs: Vec<(Option<Direction>, bool)> = Vec::with_capacity(paragraphs.len());
        let mut last_dir = None;
        for &(a, b) in &paragraphs {
            let own = Direction::of(&t.content[a..b]);
            last_dir = own.or(last_dir);
            dirs.push((last_dir, own.is_none()));
        }
        let projection_crosses_paragraph = t.cold.get().is_some_and(|c| {
            let inside_one = |s: u32, e: u32| {
                let (s, e) = (s as usize, e as usize);
                paragraphs.iter().any(|&(a, b)| a <= s && e <= b)
            };
            c.concealed.iter().any(|&(s, e)| !inside_one(s, e))
                || c.replacements.iter().any(|(s, e, _)| !inside_one(*s, *e))
                || c.a11y_replacements.iter().any(|(s, e, _)| !inside_one(*s, *e))
        });
        let whole = t.redacted || t.cold.live.is_some() || t.cold.advance_in.is_some() || t.cold.text_path.is_some() || !t.cold.inline_boxes.is_empty() || t.cold.trailing_last_line.is_some() || t.truncate || t.truncate_fade || t.max_lines > 0 || projection_crosses_paragraph;
        if whole || dirs.iter().all(|&(d, _)| d == dirs[0].0) {
            return self;
        }
        let Some(t) = self.text.take() else { return self };
        let cursor = self.handlers.cursor;
        // The I-beam `El::selectable` gave stays its own on every piece, so an
        // `El::selection_enabled(false)` subtree still takes it back; the column, which keeps no
        // text, drops it.
        let given = t.flags.has(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR);
        let a11y_disabled = self.cold.a11y.disabled;
        let focus_disabled = self.cold.focus.disabled;
        let focus_opt_out = self.cold.focus.opt_out;
        let last = paragraphs.len() - 1;
        use std::fmt::Write as _;
        let mut pieces: Vec<El> = Vec::with_capacity(paragraphs.len() + self.children.len());
        for (k, &range) in paragraphs.iter().enumerate() {
            let mut key = String::with_capacity(8);
            write!(&mut key, "p{k}").ok();
            let mut e = text(String::new()).key(key);
            // A line of digits or punctuation under an Arabic one reads right to left with it.
            if let (Some(d), true) = dirs[k] {
                e = e.dir(d);
            }
            let links = paragraph(&t, k, range, k == last, &mut e);
            if let Some(c) = cursor { e = e.cursor(c); }
            if given && let Some(pt) = &mut e.text { pt.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, true); }
            if a11y_disabled { e.cold_mut().a11y.disabled = true; }
            if focus_disabled || focus_opt_out {
                let f = &mut *e.cold_mut().focus;
                f.disabled = focus_disabled;
                f.opt_out = true;
            } else if links {
                e.cold_mut().focus.enabled = true;
            }
            pieces.push(e);
        }
        // The links' Tab stops went with them.
        if !t.cold.links.is_empty() && let Some(c) = self.cold.get_mut_if_some() { c.focus.enabled = false; }
        if self.role == RoleTag::TEXT { self.role = RoleTag::GROUP; }
        self.style.set_flex_direction(FlexDirection::Column);
        pieces.append(&mut self.children);
        self.children = pieces;
        self
    }
}

/// Fills `e` with paragraph `k` of `t`, bytes `a..b`: its words and the spans, links, pills,
/// highlights and marks over them, copying with a newline either side but where `t` began or
/// ended. Whether it has links.
fn paragraph(t: &TextSpec, k: usize, (a, b): (usize, usize), last: bool, e: &mut El) -> bool {
    let (a32, b32) = (a as u32, b as u32);
    let clip = |s: u32, e: u32| {
        let (s, e) = (s.max(a32), e.min(b32));
        (s < e).then(|| (s - a32, e - a32))
    };
    let mut p = t.clone();
    p.content = TextStr::from(&t.content[a..b]);
    p.spans = t.spans.clip_range(a32, b32);
    // A plain text's paragraphs share its empty cold fields.
    if !t.cold.is_empty() {
        let cold = &mut *p.cold;
        if let Some(src_rare) = t.cold.rare.get() {
            let rare = &mut *cold.rare;
            rare.links = src_rare.links.iter().filter_map(|l| clip(l.start, l.end).map(|(start, end)| Link { start, end, ..l.clone() })).collect();
            rare.helps = src_rare.helps.iter().filter_map(|h| clip(h.start, h.end).map(|(start, end)| crate::el::TextHelp { start, end, ..h.clone() })).collect();
            rare.uncopied = src_rare.uncopied.iter().filter_map(|&(s, e)| clip(s, e)).collect();
            rare.rings = src_rare.rings.iter().filter_map(|&(s, e, c, w)| clip(s, e).map(|(s, e)| (s, e, c, w))).collect();
            rare.strikes = src_rare.strikes.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
            rare.double_strikes = src_rare.double_strikes.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
            rare.double_underlines = src_rare.double_underlines.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
            rare.overlines = src_rare.overlines.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
            rare.text_decorations = src_rare.text_decorations.iter().filter_map(|&d| clip(d.start, d.end).map(|(start, end)| d.with_range(start as usize..end as usize))).collect();
            rare.no_wrap_ranges = src_rare.no_wrap_ranges.iter().filter_map(|&(s, e)| clip(s, e)).collect();
            rare.case_ranges = src_rare.case_ranges.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
            rare.concealed = src_rare.concealed.iter().filter_map(|&(s, e)| clip(s, e)).collect();
            rare.replacements = src_rare.replacements.iter().filter(|(s, e, _)| a32 <= *s && *e <= b32).map(|(s, e, r)| (s - a32, e - a32, r.clone())).collect();
            rare.source_uncopied = src_rare.source_uncopied.iter().filter_map(|&(s, e)| clip(s, e)).collect();
            rare.a11y_replacements = src_rare.a11y_replacements.iter().filter(|(s, e, _)| a32 <= *s && *e <= b32).map(|(s, e, r)| (s - a32, e - a32, r.clone())).collect();
            rare.source_a11y_replacements = src_rare.source_a11y_replacements.iter().filter(|(s, e, _)| a32 <= *s && *e <= b32).map(|(s, e, r)| (s - a32, e - a32, r.clone())).collect();
            rare.span_styles = src_rare.span_styles.iter().filter_map(|s| clip(s.start(), s.end()).map(|(a, b)| s.with_range(a, b))).collect();
            rare.span_boxes = src_rare.span_boxes.iter().filter_map(|b| {
                let (start, end) = clip(b.start, b.end)?;
                let (cs, ce) = (b.start < a32, b.end > b32);
                let mut style = b.style;
                if cs || ce {
                    style = style
                        .pad_x(if cs { 0.0 } else { style.pad_left() }, if ce { 0.0 } else { style.pad_right() })
                        .with_open_edges(cs, ce);
                }
                Some(crate::text::SpanBoxRun { start, end, style })
            }).collect();
            rare.highlights = src_rare.highlights.iter().filter_map(|h| {
                if h.is_caret() {
                    let in_para = (a32 <= h.start && h.start <= b32) || (last && h.start > b32);
                    in_para.then(|| {
                        let at = h.start.min(b32) - a32;
                        crate::text::TextHighlight {
                            start: at,
                            end: at,
                            authored_start: at,
                            authored_end: at,
                            ..h.clone()
                        }
                    })
                } else {
                    clip(h.start, h.end).map(|(start, end)| crate::text::TextHighlight {
                        start,
                        end,
                        authored_start: start,
                        authored_end: end,
                        ..h.clone()
                    })
                }
            }).collect();
            rare.line_fills = src_rare.line_fills.iter().filter_map(|f| clip(f.start, f.end).map(|(start, end)| crate::el::LineFill { start, end, ..*f })).collect();
            // A chip lies inside one line; one across a newline has no paragraph to sit in.
            rare.pills = src_rare.pills.iter().filter(|c| a32 <= c.start && c.end <= b32).map(|c| crate::text::PillChip { start: c.start - a32, end: c.end - a32, ..c.clone() }).collect();
            rare.blocks = src_rare.blocks.get(k).copied().into_iter().collect();
            rare.line_layouts = src_rare.line_layouts.get(k).copied().filter(|l| !l.is_default()).into_iter().collect();
            rare.soft_breaks.clear();
        }
        if k > 0 {
            cold.text_indent = 0.0;
        }
        cold.copy_breaks = [if k == 0 { t.cold.copy_breaks[0] } else { 1 }, if last { t.cold.copy_breaks[1] } else { 1 }];
        cold.copy_prefix = if k == 0 { t.cold.copy_prefix.clone() } else { None };
    }
    // Fractional line heights, so the stacked paragraphs keep the one text's line pitch.
    p.exact_lines = true;
    p.clear_shape();
    let links = !p.cold.links.is_empty();
    e.text = Some(crate::cold::SharedBox::new(p));
    links
}
