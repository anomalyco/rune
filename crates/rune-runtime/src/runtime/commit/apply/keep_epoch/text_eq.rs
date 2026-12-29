//! Paint-epoch equality for text specs: spans, pills, bare icons and the cold text tables.

use super::*;

#[inline]
fn opt_pixels_eq(a: &Option<crate::pixels::Pixels>, b: &Option<crate::pixels::Pixels>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(pa), Some(pb)) => std::sync::Arc::ptr_eq(&pa.source, &pb.source),
        _ => false,
    }
}

fn same_bare_icon(a: &Option<Box<crate::text::BareIcon>>, b: &Option<Box<crate::text::BareIcon>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::text::BareIcon { size, gap, radius, image, replace, label, help } = y.as_ref();
            x.size.to_bits() == size.to_bits()
                && x.gap.to_bits() == gap.to_bits()
                && x.radius.to_bits() == radius.to_bits()
                && opt_pixels_eq(&x.image, image)
                && x.replace == *replace
                && x.label == *label
                && x.help == *help
        }
        _ => false,
    }
}

fn same_pill(a: &crate::text::PillChip, b: &crate::text::PillChip) -> bool {
    let crate::text::PillChip {
        start, end, icon, icon_anim_rate, icon_playback, image, bg, fg, ring, radius, pad_x, margin_x, bare,
    } = b;
    a.start == *start
        && a.end == *end
        && match (a.icon, *icon) {
            (None, None) => true,
            (Some(ia), Some(ib)) => std::ptr::eq(ia, ib),
            _ => false,
        }
        && a.icon_anim_rate == *icon_anim_rate
        && a.icon_playback == *icon_playback
        && opt_pixels_eq(&a.image, image)
        && a.bg == *bg
        && a.fg == *fg
        && a.ring == *ring
        && opt_f32_bits(a.radius, *radius)
        && opt_f32_bits(a.pad_x, *pad_x)
        && opt_f32_bits(a.margin_x, *margin_x)
        && same_bare_icon(&a.bare, bare)
}

fn same_text_help(a: &crate::el::TextHelp, b: &crate::el::TextHelp) -> bool {
    a.start == b.start
        && a.end == b.end
        && a.text == b.text
        && a.side == b.side
        && a.delay.map(f64::to_bits) == b.delay.map(f64::to_bits)
}

fn same_rich_copy_spec(a: &crate::el::RichCopySpec, b: &crate::el::RichCopySpec) -> bool {
    a.pill_replacements == b.pill_replacements
        && a.isolate_marks == b.isolate_marks
        && a.edit.is_secure() == b.edit.is_secure()
        && a.edit.text == b.edit.text
        && a.edit.marks() == b.edit.marks()
        && a.edit.blocks() == b.edit.blocks()
        && a.edit.soft_breaks() == b.edit.soft_breaks()
        && a.edit.concealed() == b.edit.concealed()
        && a.edit.replacements() == b.edit.replacements()
        && a.edit.forced_dir() == b.edit.forced_dir()
}

#[inline(always)]
fn text_extra_reusable(extra: &crate::cold::Cold<crate::el::TextExtra>) -> bool {
    extra.get().is_none_or(|e| e.live.is_none() && e.advance_in.is_none())
}

fn same_text_extra(a: &crate::cold::Cold<crate::el::TextExtra>, b: &crate::cold::Cold<crate::el::TextExtra>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return text_extra_reusable(a);
    }
    let crate::el::TextExtra {
        source, live, live_reflow,
        #[cfg(debug_assertions)]
        live_source: _,
        positioned, link_cursor, helps, span_hovers, on_link_hover, on_link_focus, on_hover_offset, word_at, advance_in,
        caret, caret_style, selection_style, rings,
        hanging_indent, line_layouts, middle_truncate, middle_truncate_options, ellipsis, ellipsis_el, strikes, double_strikes,
        double_underlines, overlines, text_decorations, span_boxes, case_ranges, concealed, replacements,
        source_uncopied, a11y_replacements, source_a11y_replacements,
        font_features, line_height_mode, word_break, wrap_trailing_spaces, text_wrap, text_box_trim, text_box_edge, word_spacing, font_width, font_synthesis, text_columns, inline_boxes, inline_anchors, trailing_last_line, line_widgets,
        line_fills, blocks, soft_breaks, pills, pill_colors, rich_style,
        text_stroke, text_shadows, text_stroke_ranges, text_shadow_ranges, code_block_style, text_gradient, text_path, copy_edit, grid_cell_extras,
    } = &**b;
    // LiveText and run-measured cells never preserve epochs across rebuilds.
    opt_box_eq(&a.source, source)
        && a.live.is_none() && live.is_none()
        && a.live_reflow == *live_reflow
        && a.advance_in.is_none() && advance_in.is_none()
        && match (&a.positioned, positioned) {
            (None, None) => true,
            (Some(pa), Some(pb)) => pa.id() == pb.id() && pa.view_box_size() == pb.view_box_size(),
            _ => false,
        }
        && a.link_cursor == *link_cursor
        && a.helps.len() == helps.len()
        && a.helps.iter().zip(helps).all(|(x, y)| same_text_help(x, y))
        && a.span_hovers == *span_hovers
        && a.on_link_hover.is_some() == on_link_hover.is_some()
        && a.on_link_focus.is_some() == on_link_focus.is_some()
        && a.on_hover_offset.is_some() == on_hover_offset.is_some()
        && a.word_at.is_some() == word_at.is_some()
        && a.caret == *caret
        && a.caret_style.map(crate::CaretStyle::bits) == caret_style.map(crate::CaretStyle::bits)
        && a.selection_style == *selection_style
        && a.rings == *rings
        && a.hanging_indent == *hanging_indent
        && a.line_layouts.len() == line_layouts.len()
        && a.line_layouts.iter().zip(line_layouts).all(|(x, y)| x.hash_bits() == y.hash_bits())
        && a.middle_truncate == *middle_truncate
        && opt_box_eq(&a.middle_truncate_options, middle_truncate_options)
        && a.ellipsis == *ellipsis
        && a.ellipsis_el == *ellipsis_el
        && a.strikes == *strikes
        && a.double_strikes == *double_strikes
        && a.double_underlines == *double_underlines
        && a.overlines == *overlines
        && a.text_decorations == *text_decorations
        && a.span_boxes == *span_boxes
        && a.case_ranges == *case_ranges
        && a.concealed == *concealed
        && a.replacements == *replacements
        && a.source_uncopied == *source_uncopied
        && a.a11y_replacements == *a11y_replacements
        && a.source_a11y_replacements == *source_a11y_replacements
        && a.font_features == *font_features
        && a.line_height_mode == *line_height_mode
        && a.word_break == *word_break
        && a.wrap_trailing_spaces == *wrap_trailing_spaces
        && a.text_wrap == *text_wrap
        && a.text_box_trim == *text_box_trim
        && a.text_box_edge == *text_box_edge
        && a.word_spacing.to_bits() == word_spacing.to_bits()
        && a.font_width.ratio().to_bits() == font_width.ratio().to_bits()
        && a.font_synthesis == *font_synthesis
        && a.text_columns.hash_bits() == text_columns.hash_bits()
        && a.inline_boxes == *inline_boxes
        && a.inline_anchors == *inline_anchors
        && a.trailing_last_line == *trailing_last_line
        && a.line_widgets == *line_widgets
        && a.line_fills == *line_fills
        && a.blocks == *blocks
        && a.soft_breaks == *soft_breaks
        && a.pills.len() == pills.len()
        && a.pills.iter().zip(pills).all(|(x, y)| same_pill(x, y))
        && a.pill_colors == *pill_colors
        && a.rich_style == *rich_style
        && a.text_stroke == *text_stroke
        && a.text_shadows == *text_shadows
        && a.text_stroke_ranges == *text_stroke_ranges
        && a.text_shadow_ranges == *text_shadow_ranges
        && a.code_block_style == *code_block_style
        && opt_box_eq(&a.text_gradient, text_gradient)
        && match (&a.text_path, text_path) {
            (None, None) => true,
            (Some(pa), Some(pb)) => pa.eq_bits(pb),
            _ => false,
        }
        && match (&a.copy_edit, copy_edit) {
            (None, None) => true,
            (Some(ca), Some(cb)) => same_rich_copy_spec(ca, cb),
            _ => false,
        }
        && a.grid_cell_extras == *grid_cell_extras
}

fn same_text_rare(a: &crate::cold::Cold<crate::el::TextRare>, b: &crate::cold::Cold<crate::el::TextRare>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return a.get().is_none_or(|r| text_extra_reusable(&r.extra));
    }
    let crate::el::TextRare {
        extra,
        links,
        on_link,
        on_link_secondary,
        uncopied,
        no_wrap_ranges,
        span_styles,
        highlights,
    } = &**b;
    a.links == *links
        && a.on_link.is_some() == on_link.is_some()
        && a.on_link_secondary.is_some() == on_link_secondary.is_some()
        && a.uncopied == *uncopied
        && a.no_wrap_ranges == *no_wrap_ranges
        && a.span_styles == *span_styles
        && a.highlights == *highlights
        && same_text_extra(&a.extra, extra)
}

fn same_text_cold(a: &crate::cold::Cold<crate::el::TextCold>, b: &crate::cold::Cold<crate::el::TextCold>) -> bool {
    if crate::cold::Cold::ptr_eq(a, b) {
        return a.get().and_then(|c| c.rare.get()).is_none_or(|r| text_extra_reusable(&r.extra));
    }
    let crate::el::TextCold {
        rare, selection, copy_prefix, span_radius, text_indent, fade_em,
        copy_breaks, align_y, mono_tab_columns, secure_revealed, secure_concealed,
        no_drag_selection, lang, isolates,
    } = &**b;
    a.selection == *selection
        && a.copy_prefix == *copy_prefix
        && a.span_radius.to_bits() == span_radius.to_bits()
        && a.text_indent.to_bits() == text_indent.to_bits()
        && a.fade_em.to_bits() == fade_em.to_bits()
        && a.copy_breaks == *copy_breaks
        && a.align_y == *align_y
        && a.mono_tab_columns == *mono_tab_columns
        && a.secure_revealed == *secure_revealed
        && a.secure_concealed == *secure_concealed
        && a.no_drag_selection == *no_drag_selection
        && a.lang == *lang
        && a.isolates_slice() == isolates.as_deref().map_or(&[][..], Vec::as_slice)
        && same_text_rare(&a.rare, rare)
}

#[doc(hidden)] pub fn same_text_spec(a: &crate::cold::SharedBox<TextSpec>, b: &crate::cold::SharedBox<TextSpec>) -> bool {
    if crate::cold::SharedBox::ptr_eq(a, b) {
        return a.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| text_extra_reusable(&r.extra));
    }
    let TextSpec {
        content, spans, style_ref, cold, shape_key, color, shape_scale, reveal, max_lines, flags,
        align, wrap, truncate, truncate_fade, justify, selectable, redacted, exact_lines, by_line,
        reveal_unit,
    } = &**b;
    let _ = style_ref;
    a.flags.without_sealed_isolates() == flags.without_sealed_isolates()
        && a.shape_scale == *shape_scale
        && a.shape_key == *shape_key
        && a.color == *color
        && (TextSpec::style_ptr_eq(a, b) || a.style == b.style)
        && a.max_lines == *max_lines
        && a.reveal.to_bits() == reveal.to_bits()
        && a.reveal_unit == *reveal_unit
        && a.align == *align
        && a.wrap == *wrap
        && a.truncate == *truncate
        && a.truncate_fade == *truncate_fade
        && a.justify == *justify
        && a.selectable == *selectable
        && a.redacted == *redacted
        && a.exact_lines == *exact_lines
        && a.by_line == *by_line
        && a.content == *content
        && a.spans == *spans
        && same_text_cold(&a.cold, cold)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold::SharedBox;
    use crate::el::{LineFill, TextStr};

    #[test]
    fn same_text_spec_handles_split_text_rare_and_text_extra() {
        let mut a = TextSpec::new(TextStr::from_static("hello"));
        a.cold.uncopied.push((0, 1));
        let mut b = TextSpec::new(TextStr::from_static("hello"));
        b.cold.uncopied.push((0, 1));
        let box_a = SharedBox::new(a.clone());
        let box_b = SharedBox::new(b.clone());
        assert!(same_text_spec(&box_a, &box_b));

        b.cold.uncopied.push((2, 3));
        assert!(!same_text_spec(&box_a, &SharedBox::new(b)));

        let mut c = a.clone();
        c.cold.line_fills.push(LineFill::new(0, 1).bg(crate::Color::WHITE));
        let mut d = a.clone();
        d.cold.line_fills.push(LineFill::new(0, 1).bg(crate::Color::WHITE));
        assert!(!same_text_spec(&box_a, &SharedBox::new(c.clone())));
        assert!(same_text_spec(&SharedBox::new(c.clone()), &SharedBox::new(d)));

        c.cold.line_fills[0] = LineFill::new(0, 2).bg(crate::Color::WHITE);
        let mut e = a;
        e.cold.line_fills.push(LineFill::new(0, 1).bg(crate::Color::WHITE));
        assert!(!same_text_spec(&SharedBox::new(c), &SharedBox::new(e)));

        let mut live_a = TextSpec::new(TextStr::from_static("hello"));
        live_a.cold.live = Some(crate::LiveText::new("hello"));
        let live_box = SharedBox::new(live_a.clone());
        assert!(!same_text_spec(&live_box, &live_box));
        // Distinct TextCold sharing the same Rc<TextRare> -> hits same_text_rare ptr_eq branch.
        let mut live_same_rare = TextSpec::new(TextStr::from_static("hello"));
        live_same_rare.cold.rare = live_a.cold.rare.clone();
        assert!(!same_text_spec(&live_box, &SharedBox::new(live_same_rare)));
        // Distinct TextRare (equal fields) sharing the same Rc<TextExtra> -> hits same_text_extra ptr_eq branch.
        let mut live_same_extra = TextSpec::new(TextStr::from_static("hello"));
        live_same_extra.cold.rare.extra = live_a.cold.rare.extra.clone();
        assert!(!same_text_spec(&live_box, &SharedBox::new(live_same_extra)));
    }

    #[test]
    fn same_text_spec_rejects_advance_in_across_all_ptr_eq_tiers() {
        let mut adv = TextSpec::new(TextStr::from_static("A"));
        adv.cold.advance_in = Some((crate::text::Run::new("AV"), 0));
        let adv_box = SharedBox::new(adv.clone());
        // Pointer-equal SharedBox<TextSpec>.
        assert!(!same_text_spec(&adv_box, &adv_box));
        // Distinct TextSpec sharing Cold<TextCold>.
        assert!(!same_text_spec(&adv_box, &SharedBox::new(adv.clone())));
        // Distinct TextCold sharing Cold<TextRare>.
        let mut same_rare = TextSpec::new(TextStr::from_static("A"));
        same_rare.cold.rare = adv.cold.rare.clone();
        assert!(!same_text_spec(&adv_box, &SharedBox::new(same_rare)));
        // Distinct TextRare sharing Cold<TextExtra>.
        let mut same_extra = TextSpec::new(TextStr::from_static("A"));
        same_extra.cold.rare.extra = adv.cold.rare.extra.clone();
        assert!(!same_text_spec(&adv_box, &SharedBox::new(same_extra)));
        // Distinct TextExtra with equal advance_in.
        let mut distinct = TextSpec::new(TextStr::from_static("A"));
        distinct.cold.advance_in = Some((crate::text::Run::new("AV"), 0));
        assert!(!same_text_spec(&adv_box, &SharedBox::new(distinct)));
    }
}
