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
        t.flags.set_sealed_isolates(false);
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
    // A plain text's paragraphs share its empty cold fields, and populated tiers stay shared or
    // unallocated when none of their clipped fields need rewriting.
    if let Some(src_cold) = t.cold.get() {
        let next_breaks = [
            if k == 0 { src_cold.copy_breaks[0] } else { 1 },
            if last { src_cold.copy_breaks[1] } else { 1 },
        ];
        let clear_indent = k > 0 && src_cold.text_indent.to_bits() != 0.0_f32.to_bits();
        let clear_prefix = k > 0 && src_cold.copy_prefix.is_some();
        let breaks_changed = next_breaks != src_cold.copy_breaks;
        let src_rare = src_cold.rare.get();
        let clip_rare = src_rare.is_some_and(|r| {
            !r.links.is_empty()
                || !r.uncopied.is_empty()
                || !r.no_wrap_ranges.is_empty()
                || !r.span_styles.is_empty()
                || !r.highlights.is_empty()
        });
        let src_extra = src_rare.and_then(|r| r.extra.get());
        let clip_extra = src_extra.is_some_and(|ex| {
            !ex.helps.is_empty()
                || !ex.rings.is_empty()
                || !ex.strikes.is_empty()
                || !ex.double_strikes.is_empty()
                || !ex.double_underlines.is_empty()
                || !ex.overlines.is_empty()
                || !ex.text_decorations.is_empty()
                || !ex.case_ranges.is_empty()
                || !ex.concealed.is_empty()
                || !ex.replacements.is_empty()
                || !ex.source_uncopied.is_empty()
                || !ex.a11y_replacements.is_empty()
                || !ex.source_a11y_replacements.is_empty()
                || !ex.span_boxes.is_empty()
                || !ex.line_fills.is_empty()
                || !ex.pills.is_empty()
                || !ex.blocks.is_empty()
                || !ex.line_layouts.is_empty()
                || !ex.soft_breaks.is_empty()
        });
        if clip_rare || clip_extra || clear_indent || clear_prefix || breaks_changed {
            let cold = &mut *p.cold;
            if (clip_rare || clip_extra)
                && let Some(src_rare) = src_rare
            {
                let rare = &mut *cold.rare;
                if clip_rare {
                    rare.links = src_rare.links.iter().filter_map(|l| clip(l.start, l.end).map(|(start, end)| Link { start, end, ..l.clone() })).collect();
                    rare.uncopied = src_rare.uncopied.iter().filter_map(|&(s, e)| clip(s, e)).collect();
                    rare.no_wrap_ranges = src_rare.no_wrap_ranges.iter().filter_map(|&(s, e)| clip(s, e)).collect();
                    rare.span_styles = src_rare.span_styles.iter().filter_map(|s| clip(s.start(), s.end()).map(|(a, b)| s.with_range(a, b))).collect();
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
                }
                if clip_extra
                    && let Some(src_extra) = src_extra
                {
                    let extra = &mut *rare.extra;
                    extra.helps = src_extra.helps.iter().filter_map(|h| clip(h.start, h.end).map(|(start, end)| crate::el::TextHelp { start, end, ..h.clone() })).collect();
                    extra.rings = src_extra.rings.iter().filter_map(|&(s, e, c, w)| clip(s, e).map(|(s, e)| (s, e, c, w))).collect();
                    extra.strikes = src_extra.strikes.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
                    extra.double_strikes = src_extra.double_strikes.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
                    extra.double_underlines = src_extra.double_underlines.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
                    extra.overlines = src_extra.overlines.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
                    extra.text_decorations = src_extra.text_decorations.iter().filter_map(|&d| clip(d.start, d.end).map(|(start, end)| d.with_range(start as usize..end as usize))).collect();
                    extra.case_ranges = src_extra.case_ranges.iter().filter_map(|&(s, e, c)| clip(s, e).map(|(s, e)| (s, e, c))).collect();
                    extra.concealed = src_extra.concealed.iter().filter_map(|&(s, e)| clip(s, e)).collect();
                    extra.replacements = src_extra.replacements.iter().filter(|(s, e, _)| a32 <= *s && *e <= b32).map(|(s, e, r)| (s - a32, e - a32, r.clone())).collect();
                    extra.source_uncopied = src_extra.source_uncopied.iter().filter_map(|&(s, e)| clip(s, e)).collect();
                    extra.a11y_replacements = src_extra.a11y_replacements.iter().filter(|(s, e, _)| a32 <= *s && *e <= b32).map(|(s, e, r)| (s - a32, e - a32, r.clone())).collect();
                    extra.source_a11y_replacements = src_extra.source_a11y_replacements.iter().filter(|(s, e, _)| a32 <= *s && *e <= b32).map(|(s, e, r)| (s - a32, e - a32, r.clone())).collect();
                    extra.span_boxes = src_extra.span_boxes.iter().filter_map(|b| {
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
                    extra.line_fills = src_extra.line_fills.iter().filter_map(|f| clip(f.start, f.end).map(|(start, end)| crate::el::LineFill { start, end, ..*f })).collect();
                    // A chip lies inside one line; one across a newline has no paragraph to sit in.
                    extra.pills = src_extra.pills.iter().filter(|c| a32 <= c.start && c.end <= b32).map(|c| crate::text::PillChip { start: c.start - a32, end: c.end - a32, ..c.clone() }).collect();
                    extra.blocks = src_extra.blocks.get(k).copied().into_iter().collect();
                    extra.line_layouts = src_extra.line_layouts.get(k).copied().filter(|l| !l.is_default()).into_iter().collect();
                    extra.soft_breaks.clear();
                }
            }
            if clear_indent {
                cold.text_indent = 0.0;
            }
            if breaks_changed {
                cold.copy_breaks = next_breaks;
            }
            if clear_prefix {
                cold.copy_prefix = None;
            }
        }
    }
    // Fractional line heights, so the stacked paragraphs keep the one text's line pitch.
    p.exact_lines = true;
    p.clear_shape();
    let links = !p.cold.links.is_empty();
    e.text = Some(crate::cold::SharedBox::new(p));
    links
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold::Cold;
    use crate::text::LineLayout;

    const MIXED: &str = "hello world\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}";

    #[test]
    fn dir_by_paragraph_keeps_text_extra_unallocated_for_rare_only_text() {
        let split = text(MIXED)
            .link(Link::new(0..5, "https://example.com"))
            .uncopied(6..11)
            .no_wrap_range(0..5)
            .dir_by_paragraph();
        assert_eq!(split.children.len(), 2);
        let p0 = split.children[0].text.as_deref().unwrap();
        let p1 = split.children[1].text.as_deref().unwrap();
        assert!(!p0.cold.rare.is_empty() && p0.cold.rare.extra.is_empty());
        assert!(!p1.cold.rare.is_empty() && p1.cold.rare.extra.is_empty());
        assert_eq!(p0.cold.links.len(), 1);
        assert_eq!((p0.cold.links[0].start, p0.cold.links[0].end), (0, 5));
        assert_eq!(p0.cold.uncopied, [(6, 11)]);
        assert_eq!(p0.cold.no_wrap_ranges, [(0, 5)]);
        assert!(p1.cold.links.is_empty());
        assert!(p1.cold.uncopied.is_empty());
        assert!(p1.cold.no_wrap_ranges.is_empty());
    }

    #[test]
    fn dir_by_paragraph_shares_unchanged_tiers_and_clips_populated_extra() {
        let cold_only = text(MIXED).selection_color(Color::BLACK).dir_by_paragraph();
        assert_eq!(cold_only.children.len(), 2);
        let c0 = cold_only.children[0].text.as_deref().unwrap();
        let c1 = cold_only.children[1].text.as_deref().unwrap();
        assert!(c0.cold.rare.is_empty() && c1.cold.rare.is_empty());
        assert!(Cold::ptr_eq(&c0.cold, &c1.cold));

        let shared_extra = text(MIXED)
            .link(Link::new(0..5, "https://example.com"))
            .on_link_hover(|_: &mut (), _, _, _| {})
            .dir_by_paragraph();
        assert_eq!(shared_extra.children.len(), 2);
        let s0 = shared_extra.children[0].text.as_deref().unwrap();
        let s1 = shared_extra.children[1].text.as_deref().unwrap();
        assert!(!s0.cold.rare.extra.is_empty());
        assert!(Cold::ptr_eq(&s0.cold.rare.extra, &s1.cold.rare.extra));
        assert_eq!(s0.cold.links.len(), 1);
        assert!(s1.cold.links.is_empty());

        let populated = text(MIXED)
            .text_help(0..5, "tip")
            .strike(0, 5, None)
            .line_layouts(vec![
                LineLayout { first_line_x: 8.0, wrap_x: 0.0, nowrap: false },
                LineLayout::default(),
            ])
            .copy_breaks(2, 2)
            .copy_prefix("> ")
            .text_indent(10.0)
            .dir_by_paragraph();
        assert_eq!(populated.children.len(), 2);
        let p0 = populated.children[0].text.as_deref().unwrap();
        let p1 = populated.children[1].text.as_deref().unwrap();
        assert_eq!(p0.cold.helps.len(), 1);
        assert_eq!((p0.cold.helps[0].start, p0.cold.helps[0].end), (0, 5));
        assert_eq!(p0.cold.strikes, [(0, 5, None)]);
        assert_eq!(p0.cold.line_layouts.len(), 1);
        assert_eq!(p0.cold.copy_breaks, [2, 1]);
        assert_eq!(p0.cold.copy_prefix.as_deref(), Some("> "));
        assert_eq!(p0.cold.text_indent.to_bits(), 10.0_f32.to_bits());

        assert!(p1.cold.helps.is_empty());
        assert!(p1.cold.strikes.is_empty());
        assert!(p1.cold.line_layouts.is_empty());
        assert_eq!(p1.cold.copy_breaks, [1, 2]);
        assert!(p1.cold.copy_prefix.is_none());
        assert_eq!(p1.cold.text_indent.to_bits(), 0.0_f32.to_bits());
    }
}
