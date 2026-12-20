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
pub(in crate::markdown) fn hash_style(s: &MarkdownStyle, include_text_width: bool, state: &mut impl std::hash::Hasher) {
    state.write_u64(hash_style_u64(s, include_text_width));
}

#[inline(never)]
fn hash_style_u64(s: &MarkdownStyle, include_text_width: bool) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let state = &mut hasher;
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
    std::hash::Hasher::finish(state)
}

impl std::hash::Hash for MarkdownStyle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        hash_style(self, true, state);
    }
}
