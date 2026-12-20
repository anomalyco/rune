//! [`std::hash::Hash`] implementation for [`MarkdownStyle`].

use super::*;

#[inline]
pub(in crate::markdown) fn f32_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else { x.to_bits() }
}

struct HashFmt<T>(T);

impl<T: std::fmt::Debug> std::hash::Hash for HashFmt<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        struct Writer<'a, H: std::hash::Hasher>(&'a mut H);
        impl<H: std::hash::Hasher> std::fmt::Write for Writer<'_, H> {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                self.0.write(s.as_bytes());
                Ok(())
            }
        }
        use std::fmt::Write as _;
        write!(Writer(state), "{:?}", self.0).unwrap_or(());
    }
}

#[inline]
pub(in crate::markdown) fn cached_digest(s: &MarkdownStyle) -> (u64, u64) {
    *s.cached_digest.get_or_init(|| {
        let mut h = crate::markdown::memo::PairHasher::new();
        hash_style_dyn(s, false, &mut h);
        h.finish128()
    })
}

#[inline]
pub(in crate::markdown) fn hash_style(s: &MarkdownStyle, include_text_width: bool, state: &mut impl std::hash::Hasher) {
    let (d0, d1) = cached_digest(s);
    state.write_u64(d0);
    state.write_u64(d1);
    if include_text_width {
        s.text_width.map(f32_bits).hash(state);
    }
}

#[inline(never)]
fn hash_style_dyn(s: &MarkdownStyle, include_text_width: bool, mut sink: &mut dyn std::hash::Hasher) {
    let state = &mut sink;
    let MarkdownStyle {
            text,
            muted,
            accent,
            link_underline,
            code_bg,
            inline_code_text,
            code_block_fill,
            code_block_border,
            quote_rule,
            quote,
            rule,
            body,
            headings,
            heading_color,
            heading_level_colors,
            heading_rule,
            lead_heading_margin,
            list_item_line_height,
            linked_code_chip,
            code_block,
            code_text,
            plain_code_text,
            shell,
            link_hover,
            list_outside,
            list_nested,
            table_align,
            inline_code_scale,
            inline_code_weight,
            inline_code_pad,
            shortcut_keycaps,
            shortcut_border,
            code_block_pad,
            code_block_radius,
            list_indent,
            list_gap,
            strong_weight,
            strong_color,
            table_outline,
            table_rule,
            table_col_rule,
            table_row_hover,
            hover_motion,
            table_shrink,
            table_head_fill,
            table_head_text,
            table_head_rule,
            table_head_weight,
            table_min_column,
            table_tabular,
            table_font,
            table_pad,
            table_flush_left,
            ref table_frame,
            ref table_body,
            table_head_pad,
            table_full_width,
            table_radius,
            paragraph_margin,
            heading_margin,
            image_margin,
            table_margin,
            code_margin,
            block_margin,
            table_bar,
            code_bar,
            text_width,
            prose_width,
            prose_center,
            wide_fade,
            table_fade,
            math_scale,
            link_icon,
            diff_add,
            diff_remove,
            diff_add_text,
            diff_remove_text,
            diff_hues,
            diff_hunk,
            text_floor,
            syntax,
            highlight,
            selection,
            highlight_bg,
            highlight_fg,
            highlight_ring,
            highlight_current_bg,
            highlight_current_fg,
            highlight_current_ring,
            task,
            diagram,
            #[cfg(feature = "mermaid")]
            diagram_flowchart,
            cached_digest: _,
    } = *s;
        (text, muted, accent, link_underline, code_bg, code_block_fill, code_block_border, quote_rule, rule).hash(state);
        (body, headings, heading_color, code_block, (code_text, plain_code_text, inline_code_text, strong_color), (shortcut_keycaps, shortcut_border), shell, link_hover, list_outside, list_nested.map(|n| n.map(f32_bits)), table_align).hash(state);
        (
            heading_level_colors,
            heading_rule.map(|r| r.map(|(c, p)| (c, f32_bits(p)))),
            lead_heading_margin,
            list_item_line_height.map(f32_bits),
            linked_code_chip.map(|c| (c.fill, f32_bits(c.vpad), f32_bits(c.radius))),
        )
            .hash(state);
        (f32_bits(quote.width), f32_bits(quote.pad), quote.text).hash(state);
        [inline_code_scale, inline_code_weight, inline_code_pad, code_block_pad[0], code_block_pad[1], code_block_radius, table_radius, list_indent, list_gap, strong_weight, table_min_column]
            .map(f32_bits)
            .hash(state);
        (table_outline, table_rule, table_col_rule, table_row_hover, table_shrink, table_head_fill, table_head_text, table_head_rule, table_head_weight.map(f32_bits), table_tabular, table_font).hash(state);
        ([f32_bits(table_pad[0]), f32_bits(table_pad[1])], table_flush_left, table_head_pad.map(|p| p.map(f32_bits)), table_full_width, paragraph_margin.map(f32_bits), heading_margin.map(|m| m.map(f32_bits)), image_margin.map(f32_bits), table_margin.map(f32_bits), code_margin.map(f32_bits), block_margin.map(|m| m.map(f32_bits))).hash(state);
        table_frame.map(|TableFrame { fill, ring, pad }| (fill, ring, f32_bits(pad))).hash(state);
        let hashed_text_width = if include_text_width { text_width.map(f32_bits) } else { None };
        (table_bar, hashed_text_width, prose_width.map(f32_bits), prose_center, f32_bits(wide_fade), f32_bits(table_fade), f32_bits(math_scale), link_icon.map(|l| l.map(f32_bits))).hash(state);
        match code_bar {
            None => 0u8.hash(state),
            Some(bar) => (1u8, HashFmt(bar)).hash(state),
        }
        match table_body {
            None => 0u8.hash(state),
            Some(TableBody { fill, radius, shadows }) => {
                1u8.hash(state);
                (fill, f32_bits(*radius), shadows.len()).hash(state);
                for rune::Shadow { x, y, blur, spread, color, inset } in shadows {
                    ([f32_bits(*x), f32_bits(*y), f32_bits(*blur), f32_bits(*spread)], color, inset).hash(state);
                }
            }
        }
        (diff_add, diff_remove, diff_add_text, diff_remove_text, diff_hues, diff_hunk, f32_bits(text_floor), syntax, highlight, selection).hash(state);
        (
            highlight_bg,
            highlight_fg,
            highlight_ring.map(|(c, w)| (c, f32_bits(w))),
            highlight_current_bg,
            highlight_current_fg,
            highlight_current_ring.map(|(c, w)| (c, f32_bits(w))),
        )
            .hash(state);
        crate::tokens::kit::hash_anim_pair(hover_motion, state);
        let TaskPaint { fill_on, border_on, border_off, fill_off, hover, focus_ring, mark, check, radius, motion, hover_motion: task_hover_motion, size, left, top, active } = task;
        (fill_on, border_on, border_off, fill_off, hover, focus_ring, mark, std::ptr::from_ref(check).addr(), f32_bits(radius), f32_bits(motion.duration), f32_bits(motion.bounce)).hash(state);
        crate::tokens::kit::hash_anim_pair(task_hover_motion, state);
        (f32_bits(size), left.map(f32_bits), top.map(f32_bits)).hash(state);
        active.map(|a| (a.mark, a.ink, a.fill, a.border)).hash(state);
        let DiagramPaint {
            text,
            muted,
            surface,
            surface_border,
            node_fill,
            node_border,
            line,
            cluster_fill,
            note_fill,
            note_border,
            font,
            max_width,
            min_scale,
            max_items,
            hover,
            hover_neighbours,
        } = diagram;
        (text, muted, surface, surface_border, node_fill, node_border, line, cluster_fill, note_fill, note_border).hash(state);
        (font, f32_bits(max_width), f32_bits(min_scale), max_items, hover, hover_neighbours).hash(state);
        #[cfg(feature = "mermaid")]
        diagram_flowchart.hash(state);
}

impl std::hash::Hash for MarkdownStyle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        hash_style(self, true, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest_of(s: &MarkdownStyle, include_text_width: bool) -> (u64, u64) {
        let mut h = crate::markdown::memo::PairHasher::new();
        hash_style(s, include_text_width, &mut h);
        h.finish128()
    }

    fn assert_invalidates(
        base: &MarkdownStyle,
        base_digest: (u64, u64),
        label: &str,
        f: impl Fn(MarkdownStyle) -> MarkdownStyle,
    ) {
        let mutated = f(base.clone());
        assert!(mutated.cached_digest.get().is_none(), "{label} must clear cached_digest");
        let fresh = f(MarkdownStyle::neutral(true));
        let got = digest_of(&mutated, true);
        assert_eq!(got, digest_of(&fresh, true), "{label} must match freshly built digest");
        assert_ne!(got, base_digest, "{label} must change digest");
    }

    #[test]
    fn cached_digest_populates_clones_and_invalidates_on_builders() {
        fn assert_traits<T: Clone + std::fmt::Debug + Send + Sync>() {}
        assert_traits::<MarkdownStyle>();

        let base = MarkdownStyle::neutral(true);
        assert!(base.cached_digest.get().is_none());
        let base_false = digest_of(&base, false);
        assert_eq!(base_false, digest_of(&base, false));
        let cached = base.cached_digest.get().copied();
        assert!(cached.is_some());

        let cloned = base.clone();
        assert_eq!(cloned.cached_digest.get().copied(), cached);
        let base_true = digest_of(&base, true);
        assert_eq!(base_true, digest_of(&cloned, true));

        let mut ha = std::collections::hash_map::DefaultHasher::new();
        let mut hb = std::collections::hash_map::DefaultHasher::new();
        base.hash(&mut ha);
        MarkdownStyle::neutral(true).hash(&mut hb);
        assert_eq!(ha.finish(), hb.finish());

        let c1 = Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 };
        let c2 = Color { r: 0.1, g: 0.5, b: 0.9, a: 1.0 };
        let body = base.body_text_style();
        let kit = Kit::neutral(true);

        // One builder per `style_setters!` arm.
        assert_invalidates(&base, base_true, "text", |s| s.text(c1));
        assert_invalidates(&base, base_true, "heading_color", |s| s.heading_color(c1));
        assert_invalidates(&base, base_true, "code_block_radius", |s| s.code_block_radius(2.0));
        assert_invalidates(&base, base_true, "prose_width", |s| s.prose_width(420.0));
        assert_invalidates(&base, base_true, "paragraph_margin", |s| s.paragraph_margin(4.0, 18.0));
        assert_invalidates(&base, base_true, "diff", |s| s.diff(c1, c2));
        assert_invalidates(&base, base_true, "diagram", |s| s.diagram(c1, c2, c1));
        assert_invalidates(&base, base_true, "shell_code", |s| s.shell_code(c1, c2, c1));

        // Non-macro builders in `style/builders.rs`.
        assert_invalidates(&base, base_true, "link", |s| s.link(c1));
        assert_invalidates(&base, base_true, "list", |s| s.list(24.0, 6.0));
        assert_invalidates(&base, base_true, "inline_code_font", |s| s.inline_code_font(0.85, 500.0));
        assert_invalidates(&base, base_true, "strong_weight", |s| s.strong_weight(500.0));
        assert_invalidates(&base, base_true, "diagram_max_width", |s| s.diagram_max_width(400.0));
        assert_invalidates(&base, base_true, "diagram_min_scale", |s| s.diagram_min_scale(0.5));
        assert_invalidates(&base, base_true, "quote", |s| s.quote(c1, 3.0, 8.0, c2));
        assert_invalidates(&base, base_true, "heading_level_color", |s| s.heading_level_color(1, c1));
        assert_invalidates(&base, base_true, "heading_rule", |s| s.heading_rule(1, c1, 4.0));
        assert_invalidates(&base, base_true, "heading_font", |s| s.heading_font(1, body));
        assert_invalidates(&base, base_true, "heading_margin", |s| s.heading_margin(1, 10.0, 4.0));
        assert_invalidates(&base, base_true, "diff_text_tint", |s| s.diff_text_tint(0.5));
        assert_invalidates(&base, base_true, "syntax", |s| s.syntax(Syntax::Keyword, c1));
        #[cfg(feature = "mermaid")]
        {
            let geom = rune_mermaid::FlowchartGeometry::default().rect_min_size([140.0, 32.0]);
            assert_invalidates(&base, base_true, "diagram_flowchart_geometry", |s| {
                s.diagram_flowchart_geometry(geom)
            });
        }

        // Sibling-module builders (`link_icon`, `margin`, `table`, `task`).
        assert_invalidates(&base, base_true, "link_icons", |s| s.link_icons(14.0, 4.0));
        assert_invalidates(&base, base_true, "list_margin", |s| s.list_margin(10.0, 20.0));
        assert_invalidates(&base, base_true, "quote_margin", |s| s.quote_margin(10.0, 20.0));
        assert_invalidates(&base, base_true, "rule_margin", |s| s.rule_margin(10.0, 20.0));
        assert_invalidates(&base, base_true, "table_outline", |s| s.table_outline(None));
        assert_invalidates(&base, base_true, "table_rules", |s| s.table_rules(c1));
        assert_invalidates(&base, base_true, "table_full_width", |s| s.table_full_width(true));
        assert_invalidates(&base, base_true, "table_header_weight", |s| s.table_header_weight(500.0));
        assert_invalidates(&base, base_true, "table_body", |s| s.table_body(c1, 4.0, &[]));
        assert_invalidates(&base, base_true, "table_margin", |s| s.table_margin(2.0, 4.0));
        assert_invalidates(&base, base_true, "table_scroll_bar", |s| s.table_scroll_bar(c1, c2));
        assert_invalidates(&base, base_true, "table_card", |s| s.table_card(&kit));
        assert_invalidates(&base, base_true, "task_active", |s| {
            s.task_active(TaskActiveMark::Dash, c1, c2, c1)
        });
        assert_invalidates(&base, base_true, "task_checkbox", |s| {
            s.task_checkbox(14.0, 3.0, 4.0, Some(2.0), c1, c2, c2, c1)
        });

        // Guarded no-op inputs preserve the cached digest.
        assert_eq!(base.clone().inline_code_font(0.0, f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().strong_weight(f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().diagram_max_width(f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().diagram_min_scale(f32::NAN).cached_digest.get().copied(), cached);
        assert_eq!(base.clone().diff_text_tint(f32::INFINITY).cached_digest.get().copied(), cached);

        // `include_text_width == false` ignores `text_width`; `true` includes it.
        let wide = base.clone().text_width(640.0);
        assert!(wide.cached_digest.get().is_none(), "text_width must clear cached_digest");
        let narrow = wide.clone().text_width(320.0);
        assert_eq!(digest_of(&wide, false), base_false);
        assert_eq!(digest_of(&narrow, false), base_false);
        assert_ne!(digest_of(&wide, true), base_true);
        assert_ne!(digest_of(&wide, true), digest_of(&narrow, true));
        assert_eq!(
            digest_of(&wide, true),
            digest_of(&MarkdownStyle::neutral(true).text_width(640.0), true)
        );
    }
}
