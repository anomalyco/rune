//! Stage-2 greedy/constrained line-breaking loop over [`ShapedParagraph`].

#![forbid(unsafe_code)]

use super::super::shaped::{LogicalItem, ShapedParagraph};
use super::super::unicode::Whitespace;
use super::super::{Alignment, BreakReason, InlineBoxKind};
use super::{
    BC_HAS_CONTENT, BreakParams, BreakerCursor, BreakerScratch, GlyphSliceRecord, LineConstraint,
    LineExtra, LineRecord, LineSink, VisualItem, align,
};

/// Scans past any `OutOfFlow` or zero-width `transparent_break` boxes at `box_byte` to inspect
/// the first text cluster starting at `box_byte`.
/// Returns `(natural_break_at_index, overflow_wrap_at_index, next_hangs_ws)`.
#[inline]
fn next_break_at_index(
    shaped: &ShapedParagraph,
    params: &BreakParams<'_>,
    from_item: u32,
    box_byte: usize,
) -> (bool, bool, bool) {
    let mut ii = from_item as usize + 1;
    while ii < shaped.logical_items.len() {
        match shaped.logical_items[ii] {
            LogicalItem::InlineBox(nbi) => {
                let nsb = shaped.inline_boxes[nbi as usize];
                if nsb.inline_box.kind == InlineBoxKind::OutOfFlow
                    || (nsb.inline_box.transparent_break && nsb.inline_box.index == box_byte)
                {
                    ii += 1;
                    continue;
                }
                return (false, false, false);
            }
            LogicalItem::TextRun(ri) => {
                let run = &shaped.runs[ri as usize];
                if run.cluster_start >= run.cluster_end {
                    ii += 1;
                    continue;
                }
                let ci = run.cluster_start as usize;
                let c = shaped.clusters[ci];
                if c.byte_start as usize != box_byte {
                    return (false, false, false);
                }
                let ws = c.whitespace();
                if ws == Whitespace::Newline {
                    return (false, false, false);
                }
                let style_idx = shaped.cluster_style_index(ri as usize, ci);
                let overflow_wrap = params.wrap_anywhere || shaped.span_overflow_wrap(style_idx);
                let hangs = matches!(
                    ws,
                    Whitespace::Space
                        | Whitespace::Tab
                        | Whitespace::IdeographicSpace
                        | Whitespace::OtherSpaceSeparator
                );
                return (c.is_soft_wrap_before(), overflow_wrap, hangs);
            }
        }
    }
    (false, false, false)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn break_into_vecs<F: FnMut(usize, usize) -> LineConstraint>(
    shaped: &ShapedParagraph,
    params: &BreakParams<'_>,
    scratch: &mut BreakerScratch,
    lines: &mut Vec<LineRecord>,
    line_byte_ranges: &mut Vec<(u32, u32)>,
    items: &mut Vec<VisualItem>,
    glyph_slices: &mut Vec<GlyphSliceRecord>,
    line_extras: &mut Vec<LineExtra>,
    large_line_item_lens: &mut Vec<(u32, u32)>,
    out_width: &mut f32,
    out_full_width: &mut f32,
    out_height: &mut f32,
    mut constraint_for: Option<F>,
) {
    let fit_plan = params.total_fit.as_ref().map(|(text, cfg)| {
        align::plan_total_fit(shaped, text, cfg, |para_idx, is_first| {
            let w = params.max_width?;
            let indent = if para_idx == 0 && is_first {
                params.first_indent
            } else if !is_first {
                params.hanging_indent
            } else {
                0.0
            };
            Some((w - indent).max(1.0))
        })
    });

    let mut sink = LineSink {
        shaped,
        lines,
        line_byte_ranges,
        items,
        glyph_slices,
        line_extras,
        large_line_item_lens,
        line_y: params.y_frac,
        gap_cursor: 0,
        line_gaps: params.line_gaps,
        isolate_cursor: align::IsolateCursor::default(),
    };
    let mut cur = BreakerCursor::default();
    cur.reset_for_line(shaped);
    let (mut start_item, mut start_cluster) = (0_u32, 0_u32);
    let (mut para_idx, mut line_in_para) = (0_usize, 0_usize);
    let item_count = shaped.logical_items.len() as u32;
    let is_empty_layout = shaped.text_len == 0 && shaped.inline_boxes.is_empty();
    let (mut soft_break, mut emerg_break) = (None::<BreakerCursor>, None::<BreakerCursor>);

    let mut constraints = |p_idx: usize, l_in_p: usize| -> LineConstraint {
        if let Some(cb) = constraint_for.as_mut() {
            return cb(p_idx, l_in_p);
        }
        let indent = if p_idx == 0 && l_in_p == 0 {
            params.first_indent
        } else if l_in_p > 0 {
            params.hanging_indent
        } else {
            0.0
        };
        let (lx, mut lm) = params
            .line_boxes
            .iter()
            .find(|&&(p, l, _, _)| p == p_idx && l == l_in_p)
            .map_or((0.0, params.max_width.unwrap_or(f32::MAX)), |&(_, _, x, w)| (x, w));
        let mut ao = None;
        if let Some(fit) = fit_plan.as_ref().and_then(|m| m.get(&(p_idx, l_in_p))) {
            lm = fit.cap + indent;
            ao = Some(fit.width + indent);
        }
        LineConstraint { line_x: lx, break_max: lm, align_width: ao, indent, char_cap: None }
    };
    let mut lc = constraints(0, 0);
    let mut avail = if is_empty_layout { f32::MAX } else { lc.break_max - lc.indent };
    let mut line_chars = 0_u32;

    while cur.item_idx < item_count {
        match shaped.logical_items[cur.item_idx as usize] {
            LogicalItem::InlineBox(bi) => {
                let sb = shaped.inline_boxes[bi as usize];
                if sb.inline_box.kind == InlineBoxKind::OutOfFlow {
                    cur.item_idx += 1;
                    continue;
                }
                let transparent = sb.inline_box.transparent_break;
                let keep_with_prev = sb.inline_box.keep_with_prev;
                let keep_with_next = sb.inline_box.keep_with_next;
                let (natural_break_at_index, overflow_wrap_at_index, next_hangs_ws) =
                    if transparent {
                        next_break_at_index(shaped, params, cur.item_idx, sb.inline_box.index)
                    } else {
                        (false, false, false)
                    };
                let can_break_before = !cur.no_break_after()
                    && !keep_with_prev
                    && (!transparent || natural_break_at_index);
                let can_emerg_before = !cur.no_break_after()
                    && !keep_with_prev
                    && transparent
                    && overflow_wrap_at_index
                    && !next_hangs_ws;

                let mut recorded_transparent_break = false;
                if lc.char_cap.is_none() && cur.x != 0.0 && cur.text_wrap() {
                    if can_break_before {
                        soft_break = Some(cur);
                        if transparent {
                            recorded_transparent_break = true;
                        }
                    } else if can_emerg_before {
                        emerg_break = Some(cur);
                        recorded_transparent_break = true;
                    }
                }

                let next_x = cur.x + sb.inline_box.width;
                let char_ok = lc.char_cap.is_none_or(|cap| line_chars < cap);
                let transparent_zero = transparent && sb.inline_box.width == 0.0;
                let fits = if lc.char_cap.is_some() {
                    char_ok
                } else {
                    transparent_zero || next_x <= avail || !cur.text_wrap()
                };

                if fits {
                    cur.x = next_x;
                    cur.flags |= BC_HAS_CONTENT;
                    cur.max_over = cur.max_over.max(sb.ascent + sb.baseline_offset);
                    cur.max_under = cur.max_under.max(sb.descent - sb.baseline_offset);
                    cur.content_over = cur.content_over.max(sb.ascent + sb.baseline_offset);
                    cur.content_under = cur.content_under.max(sb.descent - sb.baseline_offset);
                    cur.item_idx += 1;
                    line_chars += 1;
                    if lc.char_cap.is_some_and(|cap| line_chars >= cap) {
                        sink.commit(
                            &mut cur, &mut start_item, &mut start_cluster,
                            BreakReason::Emergency, lc.line_x, lc.break_max, lc.indent,
                            lc.align_width, scratch,
                        );
                        soft_break = None; emerg_break = None; line_in_para += 1; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                    } else if keep_with_next {
                        cur.set_no_break_after(true);
                    } else if transparent {
                        if recorded_transparent_break {
                            cur.set_no_break_after(true);
                        }
                    } else {
                        cur.set_no_break_after(false);
                        if cur.text_wrap() {
                            soft_break = Some(cur);
                        }
                    }
                } else if lc.char_cap.is_some() {
                    let reason = if cur.x == 0.0 {
                        cur.x = next_x;
                        cur.flags |= BC_HAS_CONTENT;
                        cur.max_over = cur.max_over.max(sb.ascent + sb.baseline_offset);
                        cur.max_under = cur.max_under.max(sb.descent - sb.baseline_offset);
                        cur.content_over = cur.content_over.max(sb.ascent + sb.baseline_offset);
                        cur.content_under = cur.content_under.max(sb.descent - sb.baseline_offset);
                        cur.item_idx += 1;
                        BreakReason::Emergency
                    } else {
                        BreakReason::Regular
                    };
                    sink.commit(
                        &mut cur, &mut start_item, &mut start_cluster,
                        reason, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch,
                    );
                    soft_break = None; emerg_break = None; line_in_para += 1; line_chars = 0;
                    lc = constraints(para_idx, line_in_para);
                    avail = lc.break_max - lc.indent;
                } else if let Some(prev) = soft_break.take() {
                    cur = prev;
                    emerg_break = None;
                    sink.commit(
                        &mut cur, &mut start_item, &mut start_cluster,
                        BreakReason::Regular, lc.line_x, lc.break_max, lc.indent,
                        lc.align_width, scratch,
                    );
                    line_in_para += 1; line_chars = 0;
                    lc = constraints(para_idx, line_in_para);
                    avail = lc.break_max - lc.indent;
                } else if let Some(prev) = emerg_break.take() {
                    cur = prev;
                    sink.commit(
                        &mut cur, &mut start_item, &mut start_cluster,
                        BreakReason::Emergency, lc.line_x, lc.break_max, lc.indent,
                        lc.align_width, scratch,
                    );
                    line_in_para += 1; line_chars = 0;
                    lc = constraints(para_idx, line_in_para);
                    avail = lc.break_max - lc.indent;
                } else {
                    cur.x = next_x;
                    cur.flags |= BC_HAS_CONTENT;
                    cur.max_over = cur.max_over.max(sb.ascent + sb.baseline_offset);
                    cur.max_under = cur.max_under.max(sb.descent - sb.baseline_offset);
                    cur.content_over = cur.content_over.max(sb.ascent + sb.baseline_offset);
                    cur.content_under = cur.content_under.max(sb.descent - sb.baseline_offset);
                    cur.item_idx += 1;
                    line_chars += 1;
                    if keep_with_next {
                        cur.set_no_break_after(true);
                    } else if transparent {
                        if recorded_transparent_break {
                            cur.set_no_break_after(true);
                        }
                    } else {
                        cur.set_no_break_after(false);
                        if cur.text_wrap() {
                            soft_break = Some(cur);
                        }
                    }
                }
            }
            LogicalItem::TextRun(ri) => {
                let run = &shaped.runs[ri as usize];
                if cur.cluster_idx < run.cluster_start { cur.cluster_idx = run.cluster_start; }
                let mut broke = false;
                while cur.cluster_idx < run.cluster_end {
                    let ci = cur.cluster_idx as usize;
                    let mut atom_end = ci + 1;
                    while atom_end < run.cluster_end as usize && shaped.clusters[atom_end].is_ligature_cont() {
                        atom_end += 1;
                    }
                    let atom_clusters = (atom_end - ci) as u32;
                    let c = shaped.clusters[ci];
                    let ws = c.whitespace();
                    let style_idx = shaped.cluster_style_index(ri as usize, ci);
                    let prev_wrap = cur.text_wrap();
                    cur.set_text_wrap(shaped.span_text_wrap(style_idx));
                    let overflow_wrap = params.wrap_anywhere || shaped.span_overflow_wrap(style_idx);

                    if ws == Whitespace::Newline {
                        cur.add_span_box(shaped, style_idx);
                        cur.flags |= BC_HAS_CONTENT;
                        cur.cluster_idx = atom_end as u32;
                        if cur.cluster_idx >= run.cluster_end { cur.item_idx += 1; }
                        sink.commit(
                            &mut cur, &mut start_item, &mut start_cluster,
                            BreakReason::Explicit, lc.line_x, lc.break_max, lc.indent,
                            lc.align_width, scratch,
                        );
                        soft_break = None; emerg_break = None; para_idx += 1; line_in_para = 0; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                        broke = true; break;
                    }
                    if let Some(cap) = lc.char_cap {
                        cur.x += shaped.atom_raw_advance(ci, atom_end);
                        cur.flags |= BC_HAS_CONTENT;
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        else { cur.set_no_break_after(false); }
                        cur.cluster_idx = atom_end as u32;
                        line_chars += atom_clusters;
                        if line_chars >= cap {
                            if cur.cluster_idx >= run.cluster_end { cur.item_idx += 1; }
                            sink.commit(
                                &mut cur, &mut start_item, &mut start_cluster,
                                BreakReason::Emergency, lc.line_x, lc.break_max, lc.indent,
                                lc.align_width, scratch,
                            );
                            soft_break = None; emerg_break = None; line_in_para += 1; line_chars = 0;
                            lc = constraints(para_idx, line_in_para);
                            avail = lc.break_max - lc.indent;
                            broke = true; break;
                        }
                        continue;
                    }
                    if !cur.no_break_after() && prev_wrap && cur.x != 0.0 {
                        if c.is_soft_wrap_before() { soft_break = Some(cur); }
                        else if overflow_wrap { emerg_break = Some(cur); }
                    }

                    let next_x = cur.x + shaped.atom_raw_advance(ci, atom_end);
                    let hangs_full = matches!(ws, Whitespace::Space | Whitespace::Tab | Whitespace::IdeographicSpace | Whitespace::OtherSpaceSeparator);
                    if next_x <= avail || hangs_full {
                        cur.x = next_x; cur.flags |= BC_HAS_CONTENT;
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        else { cur.set_no_break_after(false); }
                        cur.cluster_idx = atom_end as u32;
                    } else if let Some(prev) = soft_break.take() {
                        cur = prev; emerg_break = None;
                        sink.commit(
                            &mut cur, &mut start_item, &mut start_cluster,
                            BreakReason::Regular, lc.line_x, lc.break_max, lc.indent,
                            lc.align_width, scratch,
                        );
                        line_in_para += 1; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                        broke = true; break;
                    } else if let Some(prev) = emerg_break.take() {
                        cur = prev;
                        sink.commit(
                            &mut cur, &mut start_item, &mut start_cluster,
                            BreakReason::Emergency, lc.line_x, lc.break_max, lc.indent,
                            lc.align_width, scratch,
                        );
                        line_in_para += 1; line_chars = 0;
                        lc = constraints(para_idx, line_in_para);
                        avail = lc.break_max - lc.indent;
                        broke = true; break;
                    } else {
                        cur.x = next_x; cur.flags |= BC_HAS_CONTENT;
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        else { cur.set_no_break_after(false); }
                        cur.cluster_idx = atom_end as u32;
                    }
                }
                if !broke { cur.item_idx += 1; }
            }
        }
    }

    let trailing_after_nl = sink.lines.last().is_some_and(|l| l.break_reason() == BreakReason::Explicit);
    if cur.has_content() || sink.lines.is_empty() || trailing_after_nl {
        sink.commit(
            &mut cur, &mut start_item, &mut start_cluster,
            BreakReason::None, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch,
        );
    }
    #[cfg(test)]
    align::record_last_isolate_visits(sink.isolate_cursor.visits);

    let (mut width, mut full_width) = (0.0_f32, 0.0_f32);
    for (idx, line) in sink.lines.iter().enumerate() {
        let extra = line.extra_pos(idx as u32, sink.line_extras).map(|p| sink.line_extras[p]);
        let (x0, ind, hang) = extra.map_or((0.0, 0.0, 0.0), |e| (e.inline_min_coord, e.indent, e.hanging_advance));
        width = width.max(x0 + ind + line.advance - hang);
        full_width = full_width.max(x0 + ind + line.advance);
    }
    if params.max_width.is_none() {
        for ex in sink.line_extras.iter_mut() {
            if ex.inline_max_coord >= f32::MAX * 0.5 {
                ex.inline_max_coord = ex.inline_min_coord + width;
            }
        }
    }
    let mut align_opts = params.alignment_options;
    if fit_plan.is_some() { align_opts.last_line_alignment = Some(Alignment::Justify); }
    align::align_lines(
        shaped, sink.lines, sink.line_byte_ranges, sink.line_extras,
        params.max_width.unwrap_or(width), params.alignment, align_opts,
    );
    *out_width = width;
    *out_full_width = full_width;
    *out_height = if sink.lines.is_empty() { 0.0 } else { (sink.line_y - params.y_frac) as f32 };
}
