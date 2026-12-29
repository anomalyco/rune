//! Stage-2 greedy/constrained line-breaking loop over [`ShapedParagraph`].

#![forbid(unsafe_code)]

use super::super::shaped::{LogicalItem, ShapedCluster, ShapedParagraph};
use super::super::unicode::Whitespace;
use super::super::{Alignment, BreakReason, InlineBoxKind};
use super::{
    BC_HAS_CONTENT, BC_NO_BREAK_AFTER, BC_TEXT_WRAP, BreakParams, BreakerCursor, BreakerScratch,
    GlyphSliceRecord, LineConstraint, LineExtra, LineRecord, LineSink, VisualItem, align,
};

/// Bitmask of `ShapedCluster` whitespace bits (`0..=2`) and `CF_SOFT_WRAP_BEFORE` (bit 4).
const CF_WS_OR_SOFT_WRAP: u16 = 0x17;
const _: () = assert!(Whitespace::None.to_bits() == 0
    && (ShapedCluster::new(0, 1, 0.0, 0, 1, true, Whitespace::None, false, true, false, true).flags & CF_WS_OR_SOFT_WRAP) == 0
    && (ShapedCluster::new(0, 1, 0.0, 0, 0, false, Whitespace::None, true, false, false, false).flags & CF_WS_OR_SOFT_WRAP) == 0x10);

/// True for horizontal / non-newline whitespace (spaces, NBSP, tabs, ideographic spaces, and
/// Unicode space separators) that must not clear keep-with-next glue or split keep-with-prev.
#[inline]
pub(super) const fn is_horizontal_ws(ws: Whitespace) -> bool {
    matches!(
        ws,
        Whitespace::Space
            | Whitespace::NoBreakSpace
            | Whitespace::IdeographicSpace
            | Whitespace::OtherSpaceSeparator
            | Whitespace::Tab
    )
}

/// True if any zero-width transparent overlay box with `keep_with_next` lies in `start..end`.
#[inline]
pub(super) fn has_zero_keep_next_in(shaped: &ShapedParagraph, start: usize, end: usize) -> bool {
    let boxes = &shaped.inline_boxes;
    let mut i = boxes.partition_point(|b| b.inline_box.index < start);
    while i < boxes.len() && boxes[i].inline_box.index < end {
        let ib = boxes[i].inline_box;
        if ib.is_transparent_overlay() && ib.keep_with_next {
            return true;
        }
        i += 1;
    }
    false
}

/// True if any zero-width transparent overlay box with `keep_with_prev` lies at `byte`.
#[inline]
pub(super) fn has_zero_keep_prev_at(shaped: &ShapedParagraph, byte: usize) -> bool {
    let boxes = &shaped.inline_boxes;
    let mut i = boxes.partition_point(|b| b.inline_box.index < byte);
    while i < boxes.len() && boxes[i].inline_box.index == byte {
        let ib = boxes[i].inline_box;
        if ib.is_transparent_overlay() && ib.keep_with_prev {
            return true;
        }
        i += 1;
    }
    false
}

/// Amortized `O(1)` (strictly `O(N)` total) lookahead cursor reporting whether the next
/// non-horizontal-whitespace, non-out-of-flow, non-transparent item starting at
/// `(item_idx, cluster_idx)` is a `keep_with_prev` inline box.
pub(super) struct KeepPrevCursor {
    enabled: bool,
    has_zero_keep_prev: bool,
    start: (u32, u32),
    end: (u32, u32),
    result: bool,
}

impl KeepPrevCursor {
    #[inline]
    pub(super) fn new(shaped: &ShapedParagraph) -> Self {
        let mut enabled = false;
        let mut has_zero_keep_prev = false;
        for b in &shaped.inline_boxes {
            let ib = b.inline_box;
            if ib.kind != InlineBoxKind::OutOfFlow && ib.keep_with_prev {
                enabled = true;
                if ib.is_transparent_overlay() {
                    has_zero_keep_prev = true;
                }
            }
        }
        Self { enabled, has_zero_keep_prev, start: (u32::MAX, u32::MAX), end: (0, 0), result: false }
    }

    #[inline]
    pub(super) fn at(&mut self, shaped: &ShapedParagraph, item_idx: u32, cluster_idx: u32) -> bool {
        if !self.enabled {
            return false;
        }
        let pos = (item_idx, cluster_idx);
        if pos >= self.start && pos < self.end {
            return self.result;
        }
        self.scan(shaped, item_idx, cluster_idx)
    }

    fn scan(&mut self, shaped: &ShapedParagraph, item_idx: u32, cluster_idx: u32) -> bool {
        self.start = (item_idx, cluster_idx);
        let mut ii = item_idx as usize;
        while ii < shaped.logical_item_count() {
            match shaped.logical_item(ii) {
                LogicalItem::InlineBox(bi) => {
                    let ib = shaped.inline_boxes[bi as usize].inline_box;
                    if ib.kind == InlineBoxKind::OutOfFlow
                        || (ib.transparent_break && ib.width == 0.0 && !ib.keep_with_prev)
                    {
                        ii += 1;
                        continue;
                    }
                    self.end = (ii as u32, 1);
                    self.result = ib.keep_with_prev;
                    return self.result;
                }
                LogicalItem::TextRun(ri) => {
                    let run = &shaped.runs[ri as usize];
                    let mut ci = if ii == item_idx as usize {
                        (cluster_idx as usize).max(run.cluster_start as usize)
                    } else {
                        run.cluster_start as usize
                    };
                    let end = run.cluster_end as usize;
                    while ci < end {
                        let ws = shaped.clusters[ci].whitespace();
                        if self.has_zero_keep_prev {
                            let cr = shaped.cluster_byte_range(ci);
                            if has_zero_keep_prev_at(shaped, cr.start) {
                                self.end = (ii as u32, (ci + 1) as u32);
                                self.result = true;
                                return true;
                            }
                            if !is_horizontal_ws(ws) {
                                self.end = (ii as u32, ci as u32);
                                self.result = false;
                                return false;
                            }
                            if ci + 1 == end && has_zero_keep_prev_at(shaped, cr.end) {
                                self.end = (ii as u32, (ci + 1) as u32);
                                self.result = true;
                                return true;
                            }
                        } else if !is_horizontal_ws(ws) {
                            self.end = (ii as u32, ci as u32);
                            self.result = false;
                            return false;
                        }
                        ci += 1;
                    }
                    ii += 1;
                }
            }
        }
        self.end = (shaped.logical_item_count() as u32, 0);
        self.result = false;
        false
    }
}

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
    while ii < shaped.logical_item_count() {
        match shaped.logical_item(ii) {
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
                let hangs = !params.wrap_trailing_spaces && matches!(ws, Whitespace::Space | Whitespace::Tab | Whitespace::IdeographicSpace | Whitespace::OtherSpaceSeparator);
                return (c.is_soft_wrap_before(), overflow_wrap, hangs);
            }
        }
    }
    (false, false, false)
}

#[inline] #[allow(clippy::too_many_arguments)]
pub(super) fn break_into_vecs<F: FnMut(usize, usize) -> LineConstraint>(
    shaped: &ShapedParagraph, params: &BreakParams<'_>, scratch: &mut BreakerScratch, lines: &mut Vec<LineRecord>,
    items: &mut Vec<VisualItem>, glyph_slices: &mut Vec<GlyphSliceRecord>,
    line_extras: &mut Vec<LineExtra>, large_line_item_lens: &mut Vec<(u32, u32)>, out_width: &mut f32,
    out_full_width: &mut f32, out_height: &mut f64, mut constraint_for: Option<F>,
) {
    let cb = constraint_for.as_mut().map(|g| g as &mut dyn FnMut(usize, usize) -> LineConstraint);
    break_into_vecs_dyn(shaped, params, scratch, lines, items, glyph_slices,
        line_extras, large_line_item_lens, out_width, out_full_width, out_height, cb);
}

#[inline(never)] #[allow(clippy::too_many_arguments)]
fn break_into_vecs_dyn(
    shaped: &ShapedParagraph, params: &BreakParams<'_>, scratch: &mut BreakerScratch, lines: &mut Vec<LineRecord>,
    items: &mut Vec<VisualItem>, glyph_slices: &mut Vec<GlyphSliceRecord>,
    line_extras: &mut Vec<LineExtra>, large_line_item_lens: &mut Vec<(u32, u32)>, out_width: &mut f32,
    out_full_width: &mut f32, out_height: &mut f64, mut constraint_for: Option<&mut dyn FnMut(usize, usize) -> LineConstraint>,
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
        shaped, lines, items, glyph_slices, line_extras, large_line_item_lens,
        line_y: params.y_frac, height_f64: 0.0, gap_cursor: 0, line_gaps: params.line_gaps,
        isolate_cursor: align::IsolateCursor::default(), overlay_cursor: 0, wrap_trailing_spaces: params.wrap_trailing_spaces,
    };
    let mut cur = BreakerCursor::default();
    cur.reset_for_line(shaped);
    let (mut start_item, mut start_cluster) = (0_u32, 0_u32);
    let (mut para_idx, mut line_in_para) = (0_usize, 0_usize);
    let item_count = shaped.logical_item_count() as u32;
    let is_empty_layout = shaped.text_len == 0 && shaped.inline_boxes.is_empty();
    let (mut soft_break, mut emerg_break) = (None::<BreakerCursor>, None::<BreakerCursor>);
    let mut keep_prev = KeepPrevCursor::new(shaped);
    let has_zero_keep_next = shaped.inline_boxes.iter().any(|b| {
        b.inline_box.is_transparent_overlay() && b.inline_box.keep_with_next
    });
    let uniform_span_props = shaped.span_flags.len() == shaped.span_metrics.len()
        && shaped.span_flags.windows(2).all(|w| w[0] == w[1])
        && shaped.span_metrics.windows(2).all(|w| w[0] == w[1]);

    let mut constraints = |p_idx: usize, l_in_p: usize| -> LineConstraint {
        if let Some(cb) = constraint_for.as_deref_mut() {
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
        match shaped.logical_item(cur.item_idx as usize) {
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
                    && (!transparent || natural_break_at_index || cur.after_space());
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
                    if !transparent_zero { cur.set_after_space(false); }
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
                        if cur.text_wrap() && !keep_prev.at(shaped, cur.item_idx, 0) {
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
                    if !transparent_zero { cur.set_after_space(false); }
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
                        if cur.text_wrap() && !keep_prev.at(shaped, cur.item_idx, 0) {
                            soft_break = Some(cur);
                        }
                    }
                }
            }
            LogicalItem::TextRun(ri) => {
                let run = &shaped.runs[ri as usize];
                if cur.cluster_idx < run.cluster_start { cur.cluster_idx = run.cluster_start; }
                let mut broke = false;
                if (!run.has_multi_span() || uniform_span_props) && shaped.ligature_advances().is_empty()
                    && lc.char_cap.is_none() && !params.wrap_trailing_spaces && !keep_prev.enabled && !keep_prev.has_zero_keep_prev && !has_zero_keep_next
                {
                    let (run_end, mut ci) = (run.cluster_end as usize, cur.cluster_idx as usize);
                    if ci < run_end {
                        let style_idx = shaped.run_style_indices.get(ri as usize).copied().unwrap_or(0);
                        let text_wrap = shaped.span_text_wrap(style_idx);
                        let overflow_wrap = params.wrap_anywhere || shaped.span_overflow_wrap(style_idx);
                        let clusters = &shaped.clusters[..run_end];
                        let mut prev_wrap = cur.text_wrap();
                        let mut flags = if text_wrap { cur.flags | BC_TEXT_WRAP } else { cur.flags & !BC_TEXT_WRAP };
                        let (mut x, mut num_ws) = (cur.x, cur.num_word_separators);
                        let mut has_break = soft_break.is_some() || emerg_break.is_some();
                        let mut need_box = style_idx != cur.last_style_idx;
                        while ci < run_end {
                            let c = clusters[ci];
                            debug_assert!(!c.is_ligature_cont());
                            if !overflow_wrap && (c.flags & CF_WS_OR_SOFT_WRAP) == 0 {
                                let next_x = x + c.advance;
                                if next_x <= avail || !has_break {
                                    // Safe: `c` is non-WS/non-soft-wrap and fits, so no `soft_break` precedes it.
                                    if need_box { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; need_box = false; }
                                    x = next_x; ci += 1;
                                    if has_break {
                                        while ci < run_end && (clusters[ci].flags & CF_WS_OR_SOFT_WRAP) == 0 {
                                            let nx = x + clusters[ci].advance;
                                            if nx <= avail { x = nx; ci += 1; } else { break; }
                                        }
                                    } else {
                                        while ci < run_end && (clusters[ci].flags & CF_WS_OR_SOFT_WRAP) == 0 { x += clusters[ci].advance; ci += 1; }
                                    }
                                    flags = (flags | BC_HAS_CONTENT) & !BC_NO_BREAK_AFTER;
                                    prev_wrap = text_wrap; continue;
                                }
                            }
                            let ws = c.whitespace();
                            if ws == Whitespace::Newline {
                                (cur.x, cur.num_word_separators, cur.flags) = (x, num_ws, flags | BC_HAS_CONTENT);
                                cur.add_span_box(shaped, style_idx);
                                cur.cluster_idx = (ci + 1) as u32;
                                if cur.cluster_idx >= run.cluster_end { cur.item_idx += 1; }
                                sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Explicit, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                                soft_break = None; emerg_break = None; para_idx += 1; line_in_para = 0; line_chars = 0;
                                lc = constraints(para_idx, line_in_para);
                                avail = lc.break_max - lc.indent;
                                broke = true; break;
                            }
                            if (flags & BC_NO_BREAK_AFTER) == 0 && prev_wrap && x != 0.0 {
                                if c.is_soft_wrap_before() {
                                    (cur.cluster_idx, cur.x, cur.num_word_separators, cur.flags) = (ci as u32, x, num_ws, flags);
                                    soft_break = Some(cur); has_break = true;
                                } else if overflow_wrap {
                                    (cur.cluster_idx, cur.x, cur.num_word_separators, cur.flags) = (ci as u32, x, num_ws, flags);
                                    emerg_break = Some(cur); has_break = true;
                                }
                            }
                            let next_x = x + c.advance;
                            let hangs_full = matches!(ws, Whitespace::Space | Whitespace::Tab | Whitespace::IdeographicSpace | Whitespace::OtherSpaceSeparator);
                            if next_x <= avail || hangs_full || !has_break {
                                x = next_x; flags |= BC_HAS_CONTENT;
                                if need_box { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; need_box = false; }
                                if ws.is_space_or_nbsp() { num_ws += 1; }
                                if !is_horizontal_ws(ws) { flags &= !BC_NO_BREAK_AFTER; }
                                prev_wrap = text_wrap; ci += 1;
                            } else {
                                let (prev, reason) = if let Some(p) = soft_break.take() {
                                    emerg_break = None; (p, BreakReason::Regular)
                                } else {
                                    (emerg_break.take().expect("checked Some"), BreakReason::Emergency)
                                };
                                cur = prev;
                                sink.commit(&mut cur, &mut start_item, &mut start_cluster, reason, lc.line_x, lc.break_max, lc.indent, lc.align_width, scratch);
                                line_in_para += 1; line_chars = 0;
                                lc = constraints(para_idx, line_in_para);
                                avail = lc.break_max - lc.indent;
                                broke = true; break;
                            }
                        }
                        if !broke { (cur.x, cur.num_word_separators, cur.flags) = (x, num_ws, flags); }
                    }
                    if !broke { cur.cluster_idx = ci as u32; cur.item_idx += 1; }
                    continue;
                }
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
                        if !is_horizontal_ws(ws) { cur.set_no_break_after(false); }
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
                    let cr = shaped.cluster_byte_range(ci);
                    let suppress_before = (is_horizontal_ws(ws) && keep_prev.at(shaped, cur.item_idx, ci as u32))
                        || (keep_prev.has_zero_keep_prev && has_zero_keep_prev_at(shaped, cr.start));
                    if !cur.no_break_after() && !suppress_before && prev_wrap && cur.x != 0.0 {
                        if c.is_soft_wrap_before() || cur.after_space() { soft_break = Some(cur); }
                        else if overflow_wrap { emerg_break = Some(cur); }
                    }

                    let next_x = cur.x + shaped.atom_raw_advance(ci, atom_end);
                    let break_space = params.wrap_trailing_spaces && matches!(ws, Whitespace::Space | Whitespace::Tab | Whitespace::IdeographicSpace);
                    let hangs_full = !params.wrap_trailing_spaces && matches!(ws, Whitespace::Space | Whitespace::Tab | Whitespace::IdeographicSpace | Whitespace::OtherSpaceSeparator);
                    if next_x <= avail || hangs_full {
                        cur.x = next_x; cur.flags |= BC_HAS_CONTENT; cur.set_after_space(break_space);
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        if !is_horizontal_ws(ws) { cur.set_no_break_after(false); }
                        else if has_zero_keep_next && has_zero_keep_next_in(shaped, cr.start, cr.end) { cur.set_no_break_after(true); }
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
                        cur.x = next_x; cur.flags |= BC_HAS_CONTENT; cur.set_after_space(break_space);
                        if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                        if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                        if !is_horizontal_ws(ws) { cur.set_no_break_after(false); }
                        else if has_zero_keep_next && has_zero_keep_next_in(shaped, cr.start, cr.end) { cur.set_no_break_after(true); }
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
        shaped, sink.lines, sink.line_extras,
        params.max_width.unwrap_or(width), params.alignment, align_opts,
    );
    *out_width = width;
    *out_full_width = full_width;
    *out_height = if sink.lines.is_empty() { 0.0 } else { sink.height_f64 };
}

/// Output of [`break_range_until_converged`].
pub(super) struct IncrementalRangeResult {
    pub(super) converged_old_tail: Option<usize>,
    pub(super) end_y: f64,
    pub(super) end_height_f64: f64,
}

/// Breaks greedy single-paragraph lines starting at `(start_item, start_cluster)` and stops as
/// soon as a committed line ends at a verified suffix line start in `old` past `diff_end_new_byte`.
#[allow(clippy::too_many_arguments)]
pub(super) fn break_range_until_converged(
    old: &super::BrokenParagraph,
    shaped: &ShapedParagraph,
    params: &BreakParams<'_>,
    scratch: &mut BreakerScratch,
    sink: &mut LineSink<'_>,
    mut start_item: u32,
    mut start_cluster: u32,
    start_line_in_para: usize,
    diff_end_old_byte: usize,
    diff_end_new_byte: usize,
    byte_delta: isize,
    cluster_delta: isize,
    run_delta: isize,
) -> Option<IncrementalRangeResult> {
    let max_w = params.max_width?;
    let item_count = shaped.logical_item_count() as u32;
    let indent_for = |l_in_p: usize| if l_in_p == 0 { params.first_indent } else { params.hanging_indent };

    let mut cur = BreakerCursor::default();
    cur.reset_for_line(shaped);
    cur.item_idx = start_item;
    cur.cluster_idx = start_cluster;
    let mut line_in_para = start_line_in_para;
    let mut line_indent = indent_for(line_in_para);
    let mut avail = max_w - line_indent;
    let (mut soft_break, mut emerg_break) = (None::<BreakerCursor>, None::<BreakerCursor>);

    let check_converged = |next_item: u32, next_cluster: u32, next_line_in_para: usize| -> Option<usize> {
        if next_line_in_para == 0 || next_item >= item_count { return None; }
        let LogicalItem::TextRun(new_run) = shaped.logical_item(next_item as usize) else { return None; };
        let run = &shaped.runs[new_run as usize];
        let next_ci = next_cluster.max(run.cluster_start) as usize;
        if next_ci >= shaped.clusters.len() { return None; }
        let new_next_byte = shaped.clusters[next_ci].byte_start as usize;
        if new_next_byte < diff_end_new_byte { return None; }
        let old_next_byte = usize::try_from(new_next_byte as isize - byte_delta).ok()?;
        if old_next_byte < diff_end_old_byte { return None; }
        let old_tail_line = old.lines.partition_point(|l| (l.byte_start as usize) < old_next_byte);
        if old_tail_line < 1 || old_tail_line >= old.lines.len()
            || old.lines[old_tail_line].byte_start as usize != old_next_byte
            || old.lines[old_tail_line - 1].break_reason() == BreakReason::Explicit
        {
            return None;
        }
        let old_run = old.shaped.runs.partition_point(|r| (r.byte_end as usize) <= old_next_byte);
        if old_run >= old.shaped.runs.len() || (new_run as isize - old_run as isize) != run_delta {
            return None;
        }
        let old_r = &old.shaped.runs[old_run];
        let old_slice = &old.shaped.clusters[old_r.cluster_start as usize..old_r.cluster_end as usize];
        let old_next_ci = old_r.cluster_start as usize + old_slice.partition_point(|c| (c.byte_start as usize) < old_next_byte);
        if old_next_ci >= old.shaped.clusters.len()
            || old.shaped.clusters[old_next_ci].byte_start as usize != old_next_byte
            || (next_ci as isize - old_next_ci as isize) != cluster_delta
        {
            return None;
        }
        Some(old_tail_line)
    };

    while cur.item_idx < item_count {
        let LogicalItem::TextRun(ri) = shaped.logical_item(cur.item_idx as usize) else { return None; };
        let run = &shaped.runs[ri as usize];
        if cur.cluster_idx < run.cluster_start { cur.cluster_idx = run.cluster_start; }
        let mut broke = false;
        while cur.cluster_idx < run.cluster_end {
            let ci = cur.cluster_idx as usize;
            let mut atom_end = ci + 1;
            while atom_end < run.cluster_end as usize && shaped.clusters[atom_end].is_ligature_cont() { atom_end += 1; }
            let c = shaped.clusters[ci];
            let ws = c.whitespace();
            if ws == Whitespace::Newline { return None; }
            let style_idx = shaped.cluster_style_index(ri as usize, ci);
            let prev_wrap = cur.text_wrap();
            cur.set_text_wrap(shaped.span_text_wrap(style_idx));
            let overflow_wrap = params.wrap_anywhere || shaped.span_overflow_wrap(style_idx);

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
                if !is_horizontal_ws(ws) { cur.set_no_break_after(false); }
                cur.cluster_idx = atom_end as u32;
            } else if let Some(prev) = soft_break.take() {
                cur = prev; emerg_break = None;
                sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Regular, 0.0, max_w, line_indent, None, scratch);
                line_in_para += 1;
                if let Some(old_tail) = check_converged(start_item, start_cluster, line_in_para) {
                    return Some(IncrementalRangeResult { converged_old_tail: Some(old_tail), end_y: sink.line_y, end_height_f64: sink.height_f64 });
                }
                line_indent = indent_for(line_in_para); avail = max_w - line_indent;
                broke = true; break;
            } else if let Some(prev) = emerg_break.take() {
                cur = prev;
                sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::Emergency, 0.0, max_w, line_indent, None, scratch);
                line_in_para += 1;
                if let Some(old_tail) = check_converged(start_item, start_cluster, line_in_para) {
                    return Some(IncrementalRangeResult { converged_old_tail: Some(old_tail), end_y: sink.line_y, end_height_f64: sink.height_f64 });
                }
                line_indent = indent_for(line_in_para); avail = max_w - line_indent;
                broke = true; break;
            } else {
                cur.x = next_x; cur.flags |= BC_HAS_CONTENT;
                if style_idx != cur.last_style_idx { cur.add_span_box(shaped, style_idx); cur.last_style_idx = style_idx; }
                if ws.is_space_or_nbsp() { cur.num_word_separators += 1; }
                if !is_horizontal_ws(ws) { cur.set_no_break_after(false); }
                cur.cluster_idx = atom_end as u32;
            }
        }
        if !broke { cur.item_idx += 1; }
    }

    if cur.has_content() || sink.lines.is_empty() {
        sink.commit(&mut cur, &mut start_item, &mut start_cluster, BreakReason::None, 0.0, max_w, line_indent, None, scratch);
    }
    Some(IncrementalRangeResult { converged_old_tail: None, end_y: sink.line_y, end_height_f64: sink.height_f64 })
}
