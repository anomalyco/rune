//! Rounded background fills and rings for text highlights across single, column, paragraph, and
//! custom text flows.

use crate::{BoundingBox, BrokenParagraph, LineView, ParagraphLayout, Piece, PositionedItem};
use rune_core::HashMap as FxHashMap;
use rune_core::color::Color;

mod scratch;

use super::{
    Deco, Decoration, IntervalIndex, PaintedDeco, Visit, count_visit, custom_fragment_byte_range,
    line_fragment_byte_range, snap_custom_range, snap_range_to_clusters,
};
use crate::{Flow, TextFlow, TextHighlight, TextSystem, is_hidden_size};

impl TextSystem {
    /// Rounded background fills and rings for `highlights` in device px.
    #[cfg(test)]
    pub(crate) fn highlight_decorations(
        &self,
        layout: &BrokenParagraph,
        highlights: &[TextHighlight],
        len: usize,
        scale: f32,
        origin: [f32; 2],
        out: &mut Vec<PaintedDeco>,
    ) {
        self.highlight_decorations_flow(TextFlow::Single(layout), highlights, len, scale, origin, f32::NEG_INFINITY..f32::INFINITY, out);
    }

    /// `highlight_decorations` over a [`TextFlow`] in visible device rows `rows`,
    /// preserving the trailing newline highlight box where a multi-line highlight crosses `\n`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn highlight_decorations_flow(
        &self,
        flow: TextFlow<'_>,
        highlights: &[TextHighlight],
        len: usize,
        scale: f32,
        origin: [f32; 2],
        rows: std::ops::Range<f32>,
        out: &mut Vec<PaintedDeco>,
    ) {
        if highlights.is_empty() {
            return;
        }
        let row_band = match flow {
            TextFlow::Single(l) if l.is_empty() => return,
            TextFlow::Paragraphs(pl) if pl.paragraphs.is_empty() => return,
            TextFlow::Single(_) | TextFlow::Paragraphs(_) => expanded_row_band(&rows, highlights, scale),
            TextFlow::Custom(_) | TextFlow::Columns(_) => None,
        };
        let (single_window, para_window) = match (flow, row_band) {
            (TextFlow::Single(l), Some((vs, ve, _))) => {
                let w = visible_line_window(l, vs, ve);
                if matches!(w, LineWindow::Empty { .. }) { return; }
                (w, ParaWindow::All { clamp_lines: false })
            }
            (TextFlow::Paragraphs(pl), Some((vs, ve, _))) => {
                let w = visible_para_window(pl, vs, ve);
                if matches!(w, ParaWindow::Empty) { return; }
                (LineWindow::All, w)
            }
            _ => (LineWindow::All, ParaWindow::All { clamp_lines: false }),
        };
        scratch::with_highlight_scratch(highlights.len() > 1, |scratch| {
            for h in highlights {
                let (a, b) = ((h.start as usize).min(len), (h.end as usize).min(len));
                if a >= b || (h.bg.a <= 0.0 && h.ring.is_none()) { continue; }
                let (pad, radius, vpad) = (h.pad * scale, h.radius * scale, h.vpad * scale);
                let ring = h.ring.map(|(c, rw)| (c, rw * scale));
                let byte = (b as u32).saturating_sub(1);
                match flow {
                    TextFlow::Custom(c) => {
                        let (a, b) = snap_custom_range(c, a, b);
                        let from = out.len();
                        crate::measurer::push_highlight_boxes(c, a..b, rows.clone(), origin, pad, vpad, radius, h.bg, ring, byte, out);
                        for d in &mut out[from..] {
                            let bx0 = d.rect[0] - origin[0] + pad;
                            let bx1 = bx0 + (d.rect[2] - 2.0 * pad).max(0.0);
                            let r = custom_fragment_byte_range(c, d.line_index as usize, a, b, bx0, bx1);
                            d.start_byte = r.start as u32;
                            d.end_byte = r.end as u32;
                        }
                    }
                    TextFlow::Single(l) => {
                        let hs = HighlightStyle { range: (a, b), origin, pad, vpad, radius, bg: h.bg, ring, byte };
                        let tight = row_band.and_then(|(_, _, max_vp)| {
                            if !h.vpad.is_finite() || !vpad.is_finite() { return None; }
                            let vp = vpad.max(0.0);
                            if vp < max_vp { Some((rows.start - vp, rows.end + vp)) } else { None }
                        });
                        emit_single_highlight(l, single_window, tight, &hs, scratch, out);
                    }
                    TextFlow::Columns(cl) => {
                        let (a, b) = snap_range_to_clusters(&cl.layout, a, b);
                        fill_range_boxes(&cl.layout, 0, (a, b), scratch);
                        if scratch.rects.is_empty() || 0.0 > rows.end { continue; }
                        debug_assert!(scratch.rects.is_sorted_by_key(|&(_, li)| li));
                        let (mut cursor, mut prev_start) = (0usize, 0usize);
                        for (ci, col) in cl.columns.iter().enumerate() {
                            if col.height < rows.start || col.lines.start >= col.lines.end { continue; }
                            if col.lines.start < prev_start {
                                cursor = scratch.rects.partition_point(|&(_, li)| li < col.lines.start);
                            } else {
                                while cursor < scratch.rects.len() && scratch.rects[cursor].1 < col.lines.start {
                                    cursor += 1;
                                }
                            }
                            prev_start = col.lines.start;
                            let mut end = cursor;
                            while end < scratch.rects.len() && scratch.rects[end].1 < col.lines.end {
                                end += 1;
                            }
                            if cursor == end { continue; }
                            push_highlight_boxes(
                                &cl.layout, ci, 0, scratch.lines.as_mut(), &scratch.rects[cursor..end], a..b,
                                [origin[0] + col.x, origin[1] + col.y_offset], pad, vpad, radius, h.bg, ring, byte, None, out,
                            );
                        }
                    }
                    TextFlow::Paragraphs(pl) => {
                        let hs = HighlightStyle { range: (a, b), origin, pad, vpad, radius, bg: h.bg, ring, byte };
                        let h_rows = highlight_row_band(&rows, h.vpad, vpad);
                        match para_window {
                            ParaWindow::Empty => {}
                            ParaWindow::All { clamp_lines } => {
                                for p in pl.paragraph_window(a, b) {
                                    emit_paragraph_highlight(pl, &p, &hs, h_rows, clamp_lines, scratch, out);
                                }
                            }
                            ParaWindow::Slice { paras: (vis_lo, vis_hi), byte_lo, byte_hi } => {
                                if b <= byte_lo || a > byte_hi { continue; }
                                let start_pi = if a <= byte_lo { vis_lo } else { para_slice_start(pl, vis_lo, vis_hi, a) };
                                for pi in start_pi..vis_hi {
                                    if pl.paragraph_start_byte(pi).is_some_and(|s| s >= b) { break; }
                                    let p = pl.piece_of(pi);
                                    emit_paragraph_highlight(pl, &p, &hs, h_rows, true, scratch, out);
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

/// Ceiling (`2^22`) below which `f32` ULP is at most `0.25`, matching `ParagraphLayout::has_waiting_in_rows`.
const SAFE_F32_MONO_LIMIT: f32 = 4_194_304.0;

#[derive(Clone, Copy)]
enum LineWindow {
    All,
    Empty { includes_last_line: bool },
    Slice { lines: (usize, usize), vis_bytes: (usize, usize), query_bytes: (usize, usize), overhang: (f32, f32) },
}

#[derive(Clone, Copy)]
enum ParaWindow {
    All { clamp_lines: bool },
    Empty,
    Slice { paras: (usize, usize), byte_lo: usize, byte_hi: usize },
}

#[derive(Clone, Copy)]
struct HighlightStyle {
    range: (usize, usize), origin: [f32; 2], pad: f32, vpad: f32, radius: f32,
    bg: Color, ring: Option<(Color, f32)>, byte: u32,
}

struct HighlightScratch {
    lines: Option<HighlightLineCache>,
    boxes: Option<super::super::cursor::RangeBoxCache>,
    rects: Vec<(BoundingBox, usize)>,
    intervals: Vec<(f64, f64, f64, f64)>,
    para_lines: Option<((usize, u32, u32), LineWindow)>,
}

#[inline]
fn coords_exceed_mono(height: f32, vis_start: f32, vis_end: f32, last: f32) -> bool {
    let over = |v: f32| v.is_finite() && v.abs() >= SAFE_F32_MONO_LIMIT;
    vis_start.is_nan() || vis_end.is_nan() || height.is_nan() || height >= SAFE_F32_MONO_LIMIT
        || last.is_nan() || over(vis_start) || over(vis_end) || over(last)
}

#[inline]
fn expanded_row_band(rows: &std::ops::Range<f32>, highlights: &[TextHighlight], scale: f32) -> Option<(f32, f32, f32)> {
    if rows.start.is_nan() || rows.end.is_nan() || (rows.start == f32::NEG_INFINITY && rows.end == f32::INFINITY) {
        return None;
    }
    let max_vp = highlights.iter().try_fold(0.0_f32, |acc, h| {
        if !h.vpad.is_finite() { return None; }
        let vp = h.vpad * scale;
        if !vp.is_finite() { return None; }
        Some(acc.max(vp))
    })?;
    Some((rows.start - max_vp, rows.end + max_vp, max_vp))
}

#[inline]
fn highlight_row_band(rows: &std::ops::Range<f32>, raw_vpad: f32, scaled_vpad: f32) -> (f32, f32) {
    if raw_vpad.is_finite() && scaled_vpad.is_finite() {
        let vp = scaled_vpad.max(0.0);
        (rows.start - vp, rows.end + vp)
    } else {
        (f32::NEG_INFINITY, f32::INFINITY)
    }
}

#[inline]
fn line_y_bounds(layout: &BrokenParagraph, idx: usize) -> Option<(f32, f32)> {
    let m = layout.get(idx)?.metrics();
    Some((m.block_min_coord.min(m.content_block_min_coord), m.block_max_coord.max(m.content_block_max_coord)))
}

#[inline]
fn line_in_rows(layout: &BrokenParagraph, idx: usize, start: f32, end: f32) -> bool {
    let Some((top, bot)) = line_y_bounds(layout, idx) else { return false };
    if bot < start || top > end { return false; }
    true
}

#[inline]
fn line_byte_span(layout: &BrokenParagraph, lo: usize, hi: usize) -> Option<(usize, usize)> {
    let byte_lo = (lo..hi).find_map(|i| {
        let lr = layout.get(i)?.text_range();
        if lr.start < lr.end { Some(lr.start) } else { None }
    })?;
    let byte_hi = (lo..hi).rev().find_map(|i| {
        let lr = layout.get(i)?.text_range();
        if lr.start < lr.end { Some(lr.end) } else { None }
    }).unwrap_or(byte_lo);
    Some((byte_lo, byte_hi))
}

/// Conservative non-negative `(up, down)` overhang beyond `LineRecord::top..bottom`, covering
/// negative half-leading (e.g. tall spans under `LineHeightMode::Absolute`), line-relative runs,
/// fallback fonts taller than their owning span, and quantization rounding; `None` falls back to `All`.
fn layout_overhang(layout: &BrokenParagraph) -> Option<(f32, f32)> {
    let shaped = &layout.shaped;
    let q_pad = if shaped.quantize { 1.0 } else { 0.5 };
    if shaped.span_metrics.is_empty() {
        return if shaped.runs.is_empty() && shaped.inline_boxes.is_empty() { Some((q_pad, q_pad)) } else { None };
    }
    // Seed raw overhang at 0.0 so positive-leading spans cannot mask rounding/quantization overhang
    // from inline boxes or block-box fallback highlights (`span_y == None`).
    let (mut raw_up, mut raw_down) = (0.0_f32, 0.0_f32);
    let (mut min_over, mut min_under) = (f32::INFINITY, f32::INFINITY);
    for m in &shaped.span_metrics {
        if !m.ascent.is_finite() || !m.descent.is_finite() || !m.over.is_finite()
            || !m.under.is_finite() || !m.baseline_offset.is_finite() || m.over + m.under < 0.0
        {
            return None;
        }
        raw_up = raw_up.max(m.ascent - m.over);
        raw_down = raw_down.max(m.descent.abs() - m.under);
        min_over = min_over.min(m.over);
        min_under = min_under.min(m.under);
    }
    let (mut max_fm_asc, mut max_fm_desc) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for fm in &shaped.font_metrics {
        if !fm.ascent.is_finite() || !fm.descent.is_finite() { return None; }
        max_fm_asc = max_fm_asc.max(fm.ascent);
        max_fm_desc = max_fm_desc.max(fm.descent.abs());
    }
    for sb in &shaped.inline_boxes {
        if !sb.ascent.is_finite() || !sb.descent.is_finite()
            || !sb.baseline_offset.is_finite() || !sb.inline_box.height.is_finite()
        {
            return None;
        }
        raw_down = raw_down.max(sb.inline_box.height - (sb.ascent + sb.descent));
    }
    let (loose_up, loose_down) = (max_fm_asc - min_over, max_fm_desc - min_under);
    if loose_up > raw_up || loose_down > raw_down {
        if shaped.font_metrics.len() == 1 || shaped.rare.is_some() || shaped.runs.len() > 256 {
            raw_up = raw_up.max(loose_up);
            raw_down = raw_down.max(loose_down);
        } else {
            for (ri, run) in shaped.runs.iter().enumerate() {
                if is_hidden_size(run.font_size) { continue; }
                let fm = shaped.font_metrics.get(run.metrics_index as usize)?;
                let si = shaped.run_style_indices.get(ri).copied().unwrap_or(0) as usize;
                let m = shaped.span_metrics.get(si)?;
                raw_up = raw_up.max(fm.ascent - m.over);
                raw_down = raw_down.max(fm.descent.abs() - m.under);
            }
        }
    }
    let (up, down) = (raw_up + q_pad, raw_down + q_pad);
    if up.is_finite() && down.is_finite() { Some((up, down)) } else { None }
}

fn visible_line_window(layout: &BrokenParagraph, vis_start: f32, vis_end: f32) -> LineWindow {
    let len = layout.len();
    if len == 0 { return LineWindow::Empty { includes_last_line: false }; }
    let Some((up, down)) = layout_overhang(layout) else { return LineWindow::All };
    let (search_start, search_end) = (vis_start - down, vis_end + up);
    let last_top = layout.get(len - 1).map_or(0.0, LineView::top);
    if coords_exceed_mono(layout.height(), search_start, search_end, last_top) { return LineWindow::All; }
    let mut lo = if search_start == f32::NEG_INFINITY { 0 } else {
        let (mut a, mut b) = (0usize, len);
        while a < b {
            let mid = a + (b - a) / 2;
            if layout.get(mid).is_some_and(|l| l.bottom() < search_start) { a = mid + 1; } else { b = mid; }
        }
        a
    };
    while let Some((_, bot)) = lo.checked_sub(1).and_then(|i| line_y_bounds(layout, i)) {
        if bot < vis_start { break; }
        lo -= 1;
    }
    let mut hi = if search_end == f32::INFINITY { len } else {
        let (mut a, mut b) = (lo, len);
        while a < b {
            let mid = a + (b - a) / 2;
            if layout.get(mid).is_some_and(|l| l.top() > search_end) { b = mid; } else { a = mid + 1; }
        }
        a
    };
    while let Some((top, _)) = line_y_bounds(layout, hi) {
        if top > vis_end { break; }
        hi += 1;
    }
    if lo >= hi { return LineWindow::Empty { includes_last_line: false }; }
    if lo == 0 && hi == len { return LineWindow::All; }
    let Some(vis_bytes) = line_byte_span(layout, lo, hi) else {
        return LineWindow::Empty { includes_last_line: hi == len };
    };
    // Expand the range-box query by one neighboring text line on each side for bit-exact overlap clamping.
    let q_lo = lo.checked_sub(1).and_then(|i| layout.get(i)).map(LineView::text_range)
        .filter(|r| r.start < r.end).map_or(vis_bytes.0, |r| r.start.min(vis_bytes.0));
    let q_hi = layout.get(hi).map(LineView::text_range)
        .filter(|r| r.start < r.end).map_or(vis_bytes.1, |r| r.end.max(vis_bytes.1));
    LineWindow::Slice { lines: (lo, hi), vis_bytes, query_bytes: (q_lo, q_hi), overhang: (up, down) }
}

fn visible_para_window(pl: &ParagraphLayout, vis_start: f32, vis_end: f32) -> ParaWindow {
    let len = pl.paragraphs.len();
    if len == 0 { return ParaWindow::Empty; }
    let last_y = pl.paragraph(len - 1).map_or(0.0, |p| p.y);
    if coords_exceed_mono(TextFlow::Paragraphs(pl).height(), vis_start, vis_end, last_y) {
        return ParaWindow::All { clamp_lines: false };
    }
    let mut lo = if vis_start == f32::NEG_INFINITY { 0 } else { pl.partition_point_bottom_lt(vis_start) };
    while let Some(prev) = lo.checked_sub(1).and_then(|i| pl.paragraph(i)) {
        let bottom = prev.y + prev.height;
        if bottom < vis_start && (prev.height >= 1.0 || bottom + 1.0 < vis_start) { break; }
        lo -= 1;
    }
    let mut hi = if vis_end == f32::INFINITY { len } else { pl.partition_point_y_le(vis_end) };
    while let Some(next) = pl.paragraph(hi) {
        if next.y > vis_end { break; }
        hi += 1;
    }
    if lo >= hi { return ParaWindow::Empty; }
    if lo == 0 && hi == len { return ParaWindow::All { clamp_lines: true }; }
    let (Some(first), Some(last)) = (pl.paragraph(lo), pl.paragraph(hi - 1)) else {
        return ParaWindow::All { clamp_lines: false };
    };
    ParaWindow::Slice { paras: (lo, hi), byte_lo: first.start_byte(), byte_hi: last.end_byte() }
}

#[inline]
fn para_slice_start(pl: &ParagraphLayout, mut lo: usize, mut hi: usize, a: usize) -> usize {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if pl.paragraph(mid).is_some_and(|p| p.end_byte() < a) { lo = mid + 1; } else { hi = mid; }
    }
    lo
}

#[inline]
fn fill_range_boxes(layout: &BrokenParagraph, para_idx: usize, range: (usize, usize), scratch: &mut HighlightScratch) {
    match scratch.boxes.as_mut() {
        Some(bc) => bc.range_boxes_into(layout, para_idx, range.0, range.1, &mut scratch.rects),
        None => super::super::cursor::range_boxes_into(layout, range.0, range.1, false, &mut scratch.rects, &mut scratch.intervals),
    }
}

fn fill_clamped_boxes(
    layout: &BrokenParagraph, para_idx: usize, range: (usize, usize), window: LineWindow, scratch: &mut HighlightScratch,
) -> Option<(usize, usize)> {
    let (a, b) = range;
    match window {
        LineWindow::Empty { .. } => { scratch.rects.clear(); None }
        LineWindow::All => {
            let snapped = snap_range_to_clusters(layout, a, b);
            fill_range_boxes(layout, para_idx, snapped, scratch);
            Some(snapped)
        }
        LineWindow::Slice { lines: (lo, hi), vis_bytes, query_bytes, .. } => {
            if b < vis_bytes.0 || a > vis_bytes.1 {
                scratch.rects.clear();
                return None;
            }
            let (sa, sb) = snap_range_to_clusters(layout, a, b);
            if sb <= vis_bytes.0 || sa >= vis_bytes.1 {
                scratch.rects.clear();
                return None;
            }
            let qa = if sa < vis_bytes.0 { sa.max(query_bytes.0) } else { sa };
            let qb = if sb > vis_bytes.1 { sb.min(query_bytes.1) } else { sb };
            fill_range_boxes(layout, para_idx, (qa, qb), scratch);
            if sa < vis_bytes.0 || sb > vis_bytes.1 {
                scratch.rects.retain(|&(_, li)| li >= lo && li < hi);
            }
            Some((sa, sb))
        }
    }
}

fn emit_single_highlight(
    layout: &BrokenParagraph, window: LineWindow, tight: Option<(f32, f32)>,
    h: &HighlightStyle, scratch: &mut HighlightScratch, out: &mut Vec<PaintedDeco>,
) {
    let Some((sa, sb)) = fill_clamped_boxes(layout, 0, h.range, window, scratch) else { return };
    if let (Some((hs, he)), LineWindow::Slice { overhang: (up, down), .. }) = (tight, window) {
        scratch.rects.retain(|&(_, li)| line_in_rows(layout, li, hs - down, he + up));
    }
    if scratch.rects.is_empty() { return; }
    push_highlight_boxes(
        layout, 0, 0, scratch.lines.as_mut(), &scratch.rects, sa..sb,
        h.origin, h.pad, h.vpad, h.radius, h.bg, h.ring, h.byte, None, out,
    );
}

fn emit_paragraph_highlight(
    pl: &ParagraphLayout, p: &Piece<'_>, h: &HighlightStyle,
    h_rows: (f32, f32), clamp_lines: bool, scratch: &mut HighlightScratch, out: &mut Vec<PaintedDeco>,
) {
    let (h_start, h_end) = h_rows;
    if p.y + p.height < h_start || p.y > h_end { return; }
    let (a, b) = h.range;
    let line_window = if clamp_lines && !p.is_blank() && p.layout.len() > 1 && p.y.is_finite()
        && h_start <= h_end && (h_start != f32::NEG_INFINITY || h_end != f32::INFINITY)
    {
        let key = (p.index, h_start.to_bits(), h_end.to_bits());
        match scratch.para_lines {
            Some((k, w)) if k == key => w,
            _ => {
                let w = visible_line_window(p.layout, h_start - p.y, h_end - p.y);
                scratch.para_lines = Some((key, w));
                w
            }
        }
    } else {
        LineWindow::All
    };
    let last_li = p.layout.len().saturating_sub(1);
    let keep_newline = match line_window {
        LineWindow::All => true,
        LineWindow::Empty { includes_last_line } => {
            if !includes_last_line { return; }
            true
        }
        LineWindow::Slice { lines: (lo, hi), .. } => last_li >= lo && last_li < hi,
    };
    let clipped = p.clip(a, b);
    let mut snapped = match clipped {
        Some(r) if !matches!(line_window, LineWindow::Empty { .. }) => {
            fill_clamped_boxes(p.layout, p.index, r, line_window, scratch)
        }
        _ => { scratch.rects.clear(); None }
    };
    if keep_newline { TextFlow::Paragraphs(pl).push_newline_box(pl, p, a, b, &mut scratch.rects); }
    if scratch.rects.is_empty() { return; }
    if snapped.is_none() && let Some((sa, sb)) = clipped {
        snapped = Some(snap_range_to_clusters(p.layout, sa, sb));
    }
    let (sa, sb) = snapped.unwrap_or_else(|| (p.shaped(p.end), p.shaped(p.end)));
    let base_line = pl.paragraph_line_offset(p.index);
    let from = out.len();
    push_highlight_boxes(
        p.layout, p.index, base_line, scratch.lines.as_mut(), &scratch.rects, sa..sb,
        [h.origin[0] + p.x, h.origin[1] + p.y], h.pad, h.vpad, h.radius, h.bg, h.ring, h.byte, Some(pl.blank_box), out,
    );
    let next_start = pl.paragraph_start_byte(p.index + 1);
    let includes_nl = next_start.is_some() && a <= p.end && p.end < b;
    let nl_end = next_start.map_or(p.end, |ns| ns.min(b));
    let last_line = base_line + last_li;
    let nl_slot = includes_nl.then(|| {
        let iter = out[from..].iter().enumerate().filter(|(_, d)| d.line_index as usize == last_line);
        if p.flow == Flow::Rtl {
            iter.min_by(|(_, x), (_, y)| x.rect[0].total_cmp(&y.rect[0])).map(|(k, _)| from + k)
        } else {
            iter.max_by(|(_, x), (_, y)| (x.rect[0] + x.rect[2]).total_cmp(&(y.rect[0] + y.rect[2]))).map(|(k, _)| from + k)
        }
    }).flatten();
    for (off, d) in out[from..].iter_mut().enumerate() {
        let (mut cs, mut ce) = (p.content(d.start_byte as usize), p.content(d.end_byte as usize));
        if nl_slot == Some(from + off) {
            if cs == ce { (cs, ce) = (p.end, nl_end); } else { ce = ce.max(nl_end); }
        }
        d.start_byte = cs as u32;
        d.end_byte = ce.max(cs) as u32;
    }
}

/// Computes horizontal `(pad_left, pad_right)` for a background/highlight fragment on `line`
/// covering part or all of byte range `range_start..range_end`.
///
/// Unwrapped single-line ranges keep `pad` on both edges. Wrapped multi-line fragments suppress
/// `pad` on interior break edges (which carry no inline `CodePad` and may sit flush against
/// adjacent punctuation, such as a trailing RTL `.` opposite `CodePad`).
#[doc(hidden)]
pub fn wrapped_edge_pads(
    line: &LineView<'_>,
    range_start: usize,
    range_end: usize,
    default_rtl: bool,
    pad: f32,
) -> (f32, f32) {
    if pad <= 0.0 || range_start >= range_end {
        return (pad, pad);
    }
    let lr = line.text_range();
    let has_start = range_start >= lr.start;
    let has_end = range_end <= lr.end;
    if has_start && has_end {
        return (pad, pad);
    }
    if !has_start && !has_end {
        return (0.0, 0.0);
    }
    let (mut frag_x0, mut frag_x1) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut run_rtl: Option<bool> = None;
    for item in line.items() {
        let PositionedItem::GlyphRun(gr) = item else { continue };
        let r = gr.run().text_range();
        if r.start < range_end && range_start < r.end {
            let gx0 = gr.offset();
            let gx1 = gx0 + gr.advance();
            frag_x0 = frag_x0.min(gx0);
            frag_x1 = frag_x1.max(gx1);
            if (has_start && r.start <= range_start) || (has_end && r.end >= range_end) || run_rtl.is_none() {
                run_rtl = Some(gr.run().is_rtl());
            }
        }
    }
    let fallback_rtl = run_rtl.unwrap_or(default_rtl);
    if frag_x0 > frag_x1 {
        return if has_start {
            if fallback_rtl { (0.0, pad) } else { (pad, 0.0) }
        } else if fallback_rtl {
            (pad, 0.0)
        } else {
            (0.0, pad)
        };
    }
    // Prefer the visually adjacent non-overlapping run logically closest to the kept endpoint
    // (such as inline-code `CodePad` right before `range_start` or right after `range_end`,
    // which sits on the isolate's physical side even when inner code text runs RTL).
    if has_start {
        let mut best_end = 0usize;
        let mut side_left: Option<bool> = None;
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.end <= range_start && r.end >= best_end && gr.advance() > 0.0 {
                let gx0 = gr.offset();
                let gx1 = gx0 + gr.advance();
                if (gx1 - frag_x0).abs() < 1.5 {
                    best_end = r.end;
                    side_left = Some(true);
                } else if (gx0 - frag_x1).abs() < 1.5 {
                    best_end = r.end;
                    side_left = Some(false);
                }
            }
        }
        if side_left.unwrap_or(!fallback_rtl) { (pad, 0.0) } else { (0.0, pad) }
    } else {
        let mut best_start = usize::MAX;
        let mut side_right: Option<bool> = None;
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.start >= range_end && r.start <= best_start && gr.advance() > 0.0 {
                let gx0 = gr.offset();
                let gx1 = gx0 + gr.advance();
                if (gx0 - frag_x1).abs() < 1.5 {
                    best_start = r.start;
                    side_right = Some(true);
                } else if (gx1 - frag_x0).abs() < 1.5 {
                    best_start = r.start;
                    side_right = Some(false);
                }
            }
        }
        if side_right.unwrap_or(!fallback_rtl) { (0.0, pad) } else { (pad, 0.0) }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_highlight_boxes(
    layout: &BrokenParagraph, para_idx: usize, base_line: usize, mut cache: Option<&mut HighlightLineCache>,
    boxes: &[(BoundingBox, usize)], range: std::ops::Range<usize>, origin: [f32; 2],
    pad: f32, vpad: f32, radius: f32, color: Color, ring: Option<(Color, f32)>,
    byte: u32, blank: Option<[f32; 3]>, out: &mut Vec<PaintedDeco>,
) {
    let mut last: Option<(usize, usize, f32)> = None;
    let mut last_line_metrics: Option<(usize, Option<(f32, f32)>)> = None;
    for (bi, &(bb, line_idx)) in boxes.iter().enumerate() {
        let w = bb.x1 - bb.x0;
        if w <= 0.0 {
            continue;
        }
        let x0 = origin[0] + bb.x0;
        let (mut top, mut bot) = ((origin[1] + bb.y0).round(), (origin[1] + bb.y1).round());
        let line = layout.get(line_idx);
        let span_y = line.as_ref().and_then(|l| {
            let bx = (bb.x0, bb.x1);
            if let Some((_, m)) = last_line_metrics.filter(|&(li, _)| li == line_idx) {
                return m;
            }
            let (m, has_shift) = match cache.as_deref_mut() {
                Some(c) => c.metrics(layout, l, para_idx, line_idx, range.clone(), bx),
                None => scan_highlight_line(layout, l, range.clone(), bx),
            };
            if !has_shift {
                last_line_metrics = Some((line_idx, m));
            }
            m
        });
        if let Some((y0, y1)) = span_y {
            top = (origin[1] + y0 - vpad).round();
            bot = (origin[1] + y1 + vpad).round();
        } else if let Some(b) = blank {
            let bbase = origin[1] + b[0];
            top = (bbase - b[1] - vpad).round();
            bot = (bbase + b[2] + vpad).round();
        }
        let (pad_l, pad_r) = match line.as_ref() {
            Some(l) if pad > 0.0 => wrapped_edge_pads(l, range.start, range.end, layout.is_rtl(), pad),
            _ => (pad, pad),
        };
        let multi_frag = (bi > 0 && boxes[bi - 1].1 == line_idx)
            || (bi + 1 < boxes.len() && boxes[bi + 1].1 == line_idx);
        let (frag_start, frag_end) = match line.as_ref() {
            Some(l) if multi_frag => {
                match line_fragment_byte_range(layout, l, range.start, range.end, bb.x0, bb.x1) {
                    Some(r) => (r.start as u32, r.end as u32),
                    None => (range.end as u32, range.end as u32),
                }
            }
            Some(l) => {
                let lr = l.text_range();
                let s = lr.start.max(range.start).min(range.end);
                let e = lr.end.min(range.end).max(s);
                (s as u32, e as u32)
            }
            None => (range.start as u32, range.end as u32),
        };
        let rect = [x0 - pad_l, top, w + pad_l + pad_r, (bot - top).max(0.0)];
        let merge_idx = last
            .filter(|&(li, _, prev_x1)| li == line_idx && (prev_x1 - x0).abs() < 1.0)
            .map(|(_, idx, _)| idx);
        if let Some(idx) = merge_idx {
            let (d, _) = out[idx].paint();
            if rect[3] > d.rect[3] {
                (d.rect[1], d.rect[3]) = (rect[1], rect[3]);
            }
            d.rect[2] = rect[0] + rect[2] - d.rect[0];
            out[idx].start_byte = out[idx].start_byte.min(frag_start);
            out[idx].end_byte = out[idx].end_byte.max(frag_end);
            last = Some((line_idx, idx, x0 + w));
        } else {
            last = Some((line_idx, out.len(), x0 + w));
            out.push(
                PaintedDeco::new(Deco { rect, color, radius }, ring, byte)
                    .with_text_range(frag_start, frag_end)
                    .with_line((base_line + line_idx) as u32)
                    .as_highlight(),
            );
        }
    }
}

fn scan_highlight_line(layout: &BrokenParagraph, l: &LineView<'_>, range: std::ops::Range<usize>, bx: (f32, f32)) -> (Option<(f32, f32)>, bool) {
    let line_base = l.metrics().baseline;
    let mut has_shift = false;
    let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
    for item in l.items() {
        let PositionedItem::GlyphRun(gr) = item else { continue };
        count_visit(Visit::HighlightRun);
        let run = gr.run();
        if is_hidden_size(run.font_size()) { continue; }
        let base = gr.baseline();
        if base != line_base { has_shift = true; }
        let r = run.text_range();
        if (r.start < range.end && range.start < r.end) || (range.is_empty() && r.end == range.end) {
            let fm = run.font_metrics();
            let (ry0, ry1) = (base - fm.ascent, base + fm.descent.abs());
            y0 = y0.min(ry0);
            y1 = y1.max(ry1);
            if range.is_empty() || bx.1 <= bx.0 || gr.advance() <= 0.0 || (gr.offset() + gr.advance() > bx.0 + 1e-3 && gr.offset() < bx.1 - 1e-3) {
                xy0 = xy0.min(ry0);
                xy1 = xy1.max(ry1);
            }
        }
    }
    let (mut out0, mut out1) = if has_shift && xy0 <= xy1 { (xy0, xy1) } else { (y0, y1) };
    super::super::cursor::for_each_pill_box(layout, l, true, |ib, start, end| {
        if let Some(end) = end && ((start < range.end && range.start < end) || (range.is_empty() && end == range.end)) {
            (out0, out1) = (out0.min(ib.y), out1.max(ib.y + ib.height));
        }
    });
    ((out0 <= out1).then_some((out0, out1)), has_shift)
}

struct HighlightRun { start: usize, end: usize, x0: f32, x1: f32, y0: f32, y1: f32 }
struct HighlightLine { index: IntervalIndex<HighlightRun, usize>, has_shift: bool }

impl HighlightLine {
    fn new(layout: &BrokenParagraph, l: &LineView<'_>, mut runs: Vec<(HighlightRun, usize)>) -> Self {
        runs.clear();
        let line_base = l.metrics().baseline;
        let mut has_shift = false;
        let (mut sorted, mut prev_start) = (true, 0usize);
        for item in l.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            count_visit(Visit::HighlightRun);
            let run = gr.run();
            if is_hidden_size(run.font_size()) { continue; }
            let base = gr.baseline();
            if base != line_base { has_shift = true; }
            let r = run.text_range();
            if r.start < prev_start { sorted = false; }
            prev_start = r.start;
            let fm = run.font_metrics();
            let (x0, x1) = (gr.offset(), gr.offset() + gr.advance());
            runs.push((HighlightRun { start: r.start, end: r.end, x0, x1, y0: base - fm.ascent, y1: base + fm.descent.abs() }, r.end));
        }
        super::super::cursor::for_each_pill_box(layout, l, true, |ib, start, end| {
            if let Some(end) = end {
                if start < prev_start { sorted = false; }
                prev_start = start;
                runs.push((HighlightRun { start, end, x0: ib.x, x1: ib.x + ib.width, y0: ib.y, y1: ib.y + ib.height }, end));
            }
        });
        Self {
            index: IntervalIndex::new(runs, sorted, |a, b| a.start.cmp(&b.start), 0, std::cmp::max),
            has_shift,
        }
    }

    fn metrics(&mut self, range: std::ops::Range<usize>, bx: (f32, f32)) -> (Option<(f32, f32)>, bool) {
        let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
        if range.is_empty() {
            let pos = range.end;
            for (r, _) in self.index.partition_from(Visit::HighlightRun, |max_end| max_end < pos) {
                if r.start > pos { break; }
                count_visit(Visit::HighlightRun);
                if r.end == pos { y0 = y0.min(r.y0); y1 = y1.max(r.y1); }
            }
            return ((y0 <= y1).then_some((y0, y1)), self.has_shift);
        }
        let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
        for (r, _) in self.index.seek(Visit::HighlightRun, |max_end| max_end <= range.start) {
            if r.start >= range.end { break; }
            count_visit(Visit::HighlightRun);
            if r.end > range.start {
                y0 = y0.min(r.y0);
                y1 = y1.max(r.y1);
                if self.has_shift && (bx.1 <= bx.0 || r.x1 <= r.x0 || (r.x1 > bx.0 + 1e-3 && r.x0 < bx.1 - 1e-3)) {
                    xy0 = xy0.min(r.y0);
                    xy1 = xy1.max(r.y1);
                }
            }
        }
        let out = if self.has_shift && xy0 <= xy1 { Some((xy0, xy1)) } else { (y0 <= y1).then_some((y0, y1)) };
        (out, self.has_shift)
    }
}

#[derive(Default)]
struct HighlightLineCache {
    lines: FxHashMap<(usize, usize), HighlightLine>,
    free_runs: Vec<Vec<(HighlightRun, usize)>>,
}

impl HighlightLineCache {
    fn metrics(&mut self, layout: &BrokenParagraph, l: &LineView<'_>, para_idx: usize, line_idx: usize, range: std::ops::Range<usize>, bx: (f32, f32)) -> (Option<(f32, f32)>, bool) {
        let free = &mut self.free_runs;
        self.lines.entry((para_idx, line_idx)).or_insert_with(|| HighlightLine::new(layout, l, free.pop().unwrap_or_default())).metrics(range, bx)
    }
}

#[cfg(test)]
#[path = "highlight_tests.rs"]
mod tests;

#[cfg(test)]
mod cull_tests {
    use std::rc::Rc;

    use super::*;
    use crate::layout::cursor::take_range_box_line_visits;
    use crate::{Alignment, BareIcon, LineHeightMode, PillChip, Replace, RichLayoutOptions, Span, TextDir, TextInput, TextLayout, TextStyle};

    const BG: Color = Color { r: 0.2, g: 0.4, b: 0.8, a: 0.5 };
    const BG2: Color = Color { r: 0.9, g: 0.7, b: 0.1, a: 0.6 };
    const RING: Color = Color { r: 0.1, g: 0.2, b: 0.9, a: 1.0 };

    #[derive(Debug, PartialEq, Eq)]
    struct DecoSnap {
        rect: [u32; 4],
        color: [u32; 4],
        radius: u32,
        ring: Option<([u32; 4], u32)>,
        byte: u32,
        start_byte: u32,
        end_byte: u32,
        line_index: u32,
    }

    fn snap_iter<'a>(iter: impl IntoIterator<Item = &'a PaintedDeco>) -> Vec<DecoSnap> {
        iter.into_iter().map(|d| DecoSnap {
            rect: d.rect.map(f32::to_bits),
            color: [d.color.r, d.color.g, d.color.b, d.color.a].map(f32::to_bits),
            radius: d.radius.to_bits(),
            ring: d.ring.map(|(c, w)| ([c.r, c.g, c.b, c.a].map(f32::to_bits), w.to_bits())),
            byte: d.byte,
            start_byte: d.start_byte,
            end_byte: d.end_byte,
            line_index: d.line_index,
        }).collect()
    }

    fn make_paragraphs(ts: &mut TextSystem, src: &str, style: TextStyle, scale: f32, max_width: Option<f32>) -> Rc<ParagraphLayout> {
        let mut spec = TextInput::plain(src, &[], style);
        spec.by_paragraph = true;
        spec.by_line = true;
        spec.dir = TextDir::Fixed(Flow::Ltr);
        let mut pl = match ts.layout_text(&spec, true, scale, max_width, Alignment::Start, None) {
            TextLayout::Paragraphs(pl) => pl,
            _ => panic!("expected ParagraphLayout"),
        };
        if pl.waiting() {
            let done = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
            assert!(done.is_some(), "fill_paragraphs_in_place should progress waiting layout");
        }
        assert!(!pl.waiting(), "test paragraph layout must be fully shaped");
        pl
    }

    fn make_lines(count: usize) -> (String, Vec<(usize, usize)>) {
        let mut src = String::new();
        let mut spans = Vec::with_capacity(count);
        for i in 0..count {
            if i > 0 { src.push('\n'); }
            let start = src.len();
            src.push_str(&format!("line {i:02} alpha"));
            spans.push((start, src.len()));
        }
        (src, spans)
    }

    #[test]
    fn single_visible_parity_unsorted_overlapping_and_select_all_clamp() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let (scale, origin) = (1.5_f32, [7.5_f32, 13.0_f32]);
        let (src, spans) = make_lines(60);
        let layout = ts.layout_rich(&src, &[], style, scale, None);
        assert_eq!(layout.len(), 60);

        let mut hls: Vec<_> = spans.iter().rev()
            .map(|&(s, e)| TextHighlight::new((s + 8)..e, BG).pad(1.5).vpad(1.0).radius(2.0))
            .collect();
        for i in [59, 32, 30, 31, 0, 29] {
            let (s, e) = spans[i];
            hls.push(TextHighlight::new((s + 5)..e, BG2).pad(2.0).vpad(1.0).ring(RING, 1.0));
        }
        hls.push(TextHighlight::new(0..src.len(), BG).pad(2.0).vpad(1.0).radius(3.0));

        let rows = (layout.get(30).unwrap().top() + 4.0)..(layout.get(32).unwrap().bottom() - 4.0);
        let (mut full, mut culled) = (Vec::new(), Vec::new());
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), scale, origin, f32::NEG_INFINITY..f32::INFINITY, &mut full);
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), scale, origin, rows.clone(), &mut culled);
        assert_eq!(snap_iter(&culled), snap_iter(full.iter().filter(|d| d.line_index >= 30 && d.line_index <= 32)));
        assert!(!culled.is_empty() && culled.len() < full.len());

        let sel = [TextHighlight::new(0..src.len(), BG).vpad(0.0)];
        let (mut sel_full, mut sel_culled) = (Vec::new(), Vec::new());
        take_range_box_line_visits();
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &sel, src.len(), scale, origin, f32::NEG_INFINITY..f32::INFINITY, &mut sel_full);
        let full_visits = take_range_box_line_visits();
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &sel, src.len(), scale, origin, rows.clone(), &mut sel_culled);
        let culled_visits = take_range_box_line_visits();
        assert_eq!(sel_culled.len(), 3);
        assert_eq!(snap_iter(&sel_culled), snap_iter(sel_full.iter().filter(|d| d.line_index >= 30 && d.line_index <= 32)));
        assert!(culled_visits * 2 < full_visits, "expected SelectAll clamping: {culled_visits} vs {full_visits}");

        let offscreen: Vec<_> = (0..10).chain(50..60)
            .map(|i| TextHighlight::new(spans[i].0..spans[i].1, BG).vpad(0.0))
            .collect();
        let mut off_out = Vec::new();
        take_range_box_line_visits();
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &offscreen, src.len(), scale, origin, rows, &mut off_out);
        assert!(off_out.is_empty());
        assert_eq!(take_range_box_line_visits(), 0);
    }

    #[test]
    fn single_vpad_expansion_mixed_and_non_finite() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let scale = 2.0_f32;
        let (src, spans) = make_lines(20);
        let layout = ts.layout_rich(&src, &[], style, scale, None);
        let l10 = layout.get(10).unwrap();
        let rows = (l10.top() + 10.0)..(l10.bottom() - 10.0);

        let h0 = TextHighlight::new(spans[9].0..spans[9].1, BG).vpad(0.0);
        let h_big = TextHighlight::new(spans[9].0..spans[9].1, BG2).vpad(12.0);
        let mut h_neg = TextHighlight::new(spans[9].0..spans[9].1, BG);
        h_neg.vpad = -5.0;

        let mut out = Vec::new();
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h0.clone()], src.len(), scale, [0.0, 0.0], rows.clone(), &mut out);
        assert!(out.is_empty());
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_neg], src.len(), scale, [0.0, 0.0], rows.clone(), &mut out);
        assert!(out.is_empty());

        let (mut big_full, mut big_culled, mut mixed) = (Vec::new(), Vec::new(), Vec::new());
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_big.clone()], src.len(), scale, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut big_full);
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_big.clone()], src.len(), scale, [0.0, 0.0], rows.clone(), &mut big_culled);
        assert_eq!(big_culled.len(), 1);
        assert_eq!(snap_iter(&big_culled), snap_iter(&big_full));
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h0, h_big], src.len(), scale, [0.0, 0.0], rows.clone(), &mut mixed);
        assert_eq!(snap_iter(&mixed), snap_iter(&big_full));

        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut h_bad = TextHighlight::new(spans[0].0..spans[0].1, BG);
            h_bad.vpad = bad;
            let (mut exp, mut got) = (Vec::new(), Vec::new());
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_bad.clone()], src.len(), scale, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut exp);
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_bad], src.len(), scale, [0.0, 0.0], rows.clone(), &mut got);
            assert_eq!(snap_iter(&got), snap_iter(&exp), "non-finite vpad {bad:?} must fall back uncapped");
        }
    }

    #[test]
    fn single_rows_edge_cases_and_trailing_newline() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let (src, spans) = make_lines(10);
        let layout = ts.layout_rich(&src, &[], style, 1.0, None);
        let hls = [
            TextHighlight::new(spans[0].0..spans[0].1, BG).vpad(0.0),
            TextHighlight::new(spans[4].0..spans[4].1, BG2).vpad(0.0),
            TextHighlight::new(spans[9].0..spans[9].1, BG).vpad(0.0),
        ];
        let mut full = Vec::new();
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut full);
        assert_eq!(full.len(), 3);

        let l4 = layout.get(4).unwrap();
        let mid = (l4.top() + l4.bottom()) * 0.5;
        for nan_rows in [f32::NAN..f32::NAN, f32::NAN..mid, mid..f32::NAN] {
            let mut got = Vec::new();
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), 1.0, [0.0, 0.0], nan_rows, &mut got);
            assert_eq!(snap_iter(&got), snap_iter(&full));
        }

        let (mut at_mid, mut top_half, mut bot_half) = (Vec::new(), Vec::new(), Vec::new());
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), 1.0, [0.0, 0.0], mid..mid, &mut at_mid);
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..mid, &mut top_half);
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), 1.0, [0.0, 0.0], mid..f32::INFINITY, &mut bot_half);
        assert_eq!(snap_iter(&at_mid), snap_iter(&full[1..2]));
        assert_eq!(snap_iter(&top_half), snap_iter(&full[0..2]));
        assert_eq!(snap_iter(&bot_half), snap_iter(&full[1..3]));

        for empty_rows in [(l4.bottom() + 5.0)..(l4.top() - 5.0), -200.0..-100.0, 10_000.0..20_000.0, f32::INFINITY..f32::NEG_INFINITY] {
            let mut got = Vec::new();
            take_range_box_line_visits();
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &hls, src.len(), 1.0, [0.0, 0.0], empty_rows, &mut got);
            assert!(got.is_empty());
            assert_eq!(take_range_box_line_visits(), 0);
        }

        let nl_src = "aaa\nbbb\n\nccc\nddd";
        let nl_layout = ts.layout_rich(nl_src, &[], style, 1.0, None);
        let nl_rows = (nl_layout.get(1).unwrap().top() + 4.0)..(nl_layout.get(2).unwrap().bottom() - 4.0);
        for range in [3..4, 3..5, 7..8, 8..9, 9..10, 0..nl_src.len()] {
            let hl = [TextHighlight::new(range.clone(), BG).vpad(0.0)];
            let (mut exp_all, mut got) = (Vec::new(), Vec::new());
            ts.highlight_decorations_flow(TextFlow::Single(&nl_layout), &hl, nl_src.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut exp_all);
            ts.highlight_decorations_flow(TextFlow::Single(&nl_layout), &hl, nl_src.len(), 1.0, [0.0, 0.0], nl_rows.clone(), &mut got);
            assert_eq!(snap_iter(&got), snap_iter(exp_all.iter().filter(|d| d.line_index == 1 || d.line_index == 2)), "range {range:?}");
        }
    }

    #[test]
    fn paragraphs_visible_parity_trailing_newline_vpad_and_clamp() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let (scale, origin) = (1.5_f32, [5.0_f32, 9.0_f32]);
        let mut lines: Vec<String> = (0..12).map(|i| format!("para {i:02} alpha")).collect();
        lines[5].clear();
        let src = lines.join("\n");
        let pl = make_paragraphs(&mut ts, &src, style, scale, None);
        assert_eq!(pl.paragraphs.len(), 12);

        let (p3, p4, p5, p6) = (pl.paragraph(3).unwrap(), pl.paragraph(4).unwrap(), pl.paragraph(5).unwrap(), pl.paragraph(6).unwrap());
        let rows = (p4.y + 4.0)..(p6.y + p6.height - 4.0);
        let mut hls = Vec::new();
        for i in (0..12).rev() {
            let p = pl.paragraph(i).unwrap();
            if p.start_byte() < p.end_byte() {
                hls.push(TextHighlight::new((p.start_byte() + 8)..p.end_byte(), BG).vpad(0.0));
            }
        }
        for at in [p3.end_byte(), p4.end_byte(), p5.start_byte(), p6.end_byte()] {
            hls.push(TextHighlight::new(at..(at + 1), BG2).vpad(0.0));
        }
        hls.push(TextHighlight::new(0..src.len(), BG).pad(1.5).vpad(0.0));

        let (mut full, mut culled) = (Vec::new(), Vec::new());
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &hls, src.len(), scale, origin, f32::NEG_INFINITY..f32::INFINITY, &mut full);
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &hls, src.len(), scale, origin, rows.clone(), &mut culled);
        assert_eq!(snap_iter(&culled), snap_iter(full.iter().filter(|d| d.line_index >= 4 && d.line_index <= 6)));

        let (mut only_p3_nl, mut only_p6_nl) = (Vec::new(), Vec::new());
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &[TextHighlight::new(p3.end_byte()..(p3.end_byte() + 1), BG2).vpad(0.0)], src.len(), scale, origin, rows.clone(), &mut only_p3_nl);
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &[TextHighlight::new(p6.end_byte()..(p6.end_byte() + 1), BG2).vpad(0.0)], src.len(), scale, origin, rows.clone(), &mut only_p6_nl);
        assert!(only_p3_nl.is_empty());
        assert_eq!(only_p6_nl.len(), 1);
        assert_eq!(only_p6_nl[0].line_index, 6);

        let sel = [TextHighlight::new(0..src.len(), BG).vpad(0.0)];
        let (mut s_full, mut s_culled, mut off_out) = (Vec::new(), Vec::new(), Vec::new());
        take_range_box_line_visits();
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &sel, src.len(), scale, origin, f32::NEG_INFINITY..f32::INFINITY, &mut s_full);
        let full_v = take_range_box_line_visits();
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &sel, src.len(), scale, origin, rows.clone(), &mut s_culled);
        let culled_v = take_range_box_line_visits();
        assert!(culled_v * 2 < full_v, "expected paragraph SelectAll clamp: {culled_v} vs {full_v}");
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &[TextHighlight::new(0..4, BG).vpad(0.0)], src.len(), scale, origin, rows, &mut off_out);
        assert!(off_out.is_empty());
        assert_eq!(take_range_box_line_visits(), 0);

        let tight = (p4.y + 10.0)..(p4.y + p4.height - 10.0);
        let mut p3_pad = Vec::new();
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &[TextHighlight::new(p3.start_byte()..p3.end_byte(), BG2).vpad(12.0)], src.len(), scale, origin, tight, &mut p3_pad);
        assert_eq!(p3_pad.len(), 1);
        assert_eq!(p3_pad[0].line_index, 3);

        let mid = p4.y + p4.height * 0.5;
        let (mut nan_out, mut half_nan, mut eq_out, mut inv_out) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &sel, src.len(), scale, origin, f32::NAN..f32::NAN, &mut nan_out);
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &sel, src.len(), scale, origin, f32::NAN..mid, &mut half_nan);
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &sel, src.len(), scale, origin, mid..mid, &mut eq_out);
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &sel, src.len(), scale, origin, (p4.y + p4.height + 5.0)..(p4.y - 5.0), &mut inv_out);
        assert_eq!(snap_iter(&nan_out), snap_iter(&s_full));
        assert_eq!(snap_iter(&half_nan), snap_iter(s_full.iter().filter(|d| d.line_index <= 4)));
        assert_eq!(eq_out.len(), 1);
        assert_eq!(eq_out[0].line_index, 4);
        assert!(inv_out.is_empty());

        let wrapped = format!("{}\ntail", "word ".repeat(80));
        let pl_w = make_paragraphs(&mut ts, &wrapped, style, 1.0, Some(100.0));
        let wp0 = pl_w.paragraph(0).unwrap();
        assert!(wp0.layout.len() >= 15);
        let w_rows = (wp0.y + wp0.layout.get(8).unwrap().top() + 4.0)..(wp0.y + wp0.layout.get(10).unwrap().bottom() - 4.0);
        let w_sel = [TextHighlight::new(0..wrapped.len(), BG).vpad(0.0)];
        let (mut wf, mut wc) = (Vec::new(), Vec::new());
        take_range_box_line_visits();
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl_w), &w_sel, wrapped.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut wf);
        let wf_v = take_range_box_line_visits();
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl_w), &w_sel, wrapped.len(), 1.0, [0.0, 0.0], w_rows, &mut wc);
        let wc_v = take_range_box_line_visits();
        assert_eq!(snap_iter(&wc), snap_iter(wf.iter().filter(|d| d.line_index >= 8 && d.line_index <= 10)));
        assert_eq!(wc.len(), 3);
        assert!(wc_v < wf_v, "expected wrapped paragraph line clamp: {wc_v} vs {wf_v}");

        let mut h_nan = TextHighlight::new(0..4, BG2);
        h_nan.vpad = f32::NAN;
        let mix_w = [h_nan, TextHighlight::new(0..wrapped.len(), BG).vpad(0.0)];
        let (mut mf, mut mc) = (Vec::new(), Vec::new());
        let w_rows2 = (wp0.y + wp0.layout.get(8).unwrap().top() + 4.0)..(wp0.y + wp0.layout.get(10).unwrap().bottom() - 4.0);
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl_w), &mix_w, wrapped.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut mf);
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl_w), &mix_w, wrapped.len(), 1.0, [0.0, 0.0], w_rows2, &mut mc);
        let wp0_lines = wp0.layout.len() as u32;
        assert_eq!(snap_iter(mc.iter().filter(|d| d.line_index < wp0_lines)), snap_iter(mf.iter().filter(|d| d.line_index < wp0_lines)));
    }

    #[test]
    fn single_overhanging_negative_half_leading_across_short_line() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(12.0, 400.0).lh(20.0);
        let opts = RichLayoutOptions::new().line_height_mode(LineHeightMode::Absolute);

        for tail_lines in [0usize, 50] {
            let mut src = String::from("x\nx\nBIG");
            for _ in 0..tail_lines { src.push_str("\nx"); }
            let spans = [Span::new(4, 7).size(120.0)];
            let layout = ts.layout_rich_with(&src, &spans, style, 1.0, None, opts);
            assert_eq!(layout.len(), 3 + tail_lines);
            let l0 = layout.get(0).unwrap();
            let rows = l0.top()..(l0.bottom() - 2.0);
            let h_big = TextHighlight::new(4..7, BG).vpad(0.0);
            let (mut full, mut culled) = (Vec::new(), Vec::new());
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_big.clone()], src.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut full);
            assert_eq!(full.len(), 1);
            assert!(full[0].rect[1] < rows.end && full[0].rect[1] + full[0].rect[3] > rows.start, "BIG span must overhang line 1 into line 0: {:?}", full[0].rect);
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_big.clone()], src.len(), 1.0, [0.0, 0.0], rows.clone(), &mut culled);
            assert_eq!(snap_iter(&culled), snap_iter(&full), "tail_lines={tail_lines}");

            // Mixed vpad (`tight` filtering) must still keep the overhanging `vpad = 0` span.
            let mixed = [h_big, TextHighlight::new(0..1, BG2).vpad(10.0)];
            let (mut mf, mut mc) = (Vec::new(), Vec::new());
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &mixed, src.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut mf);
            ts.highlight_decorations_flow(TextFlow::Single(&layout), &mixed, src.len(), 1.0, [0.0, 0.0], rows.clone(), &mut mc);
            assert_eq!(snap_iter(&mc), snap_iter(&mf), "mixed vpad tail_lines={tail_lines}");

            if tail_lines == 50 {
                let far = [TextHighlight::new((src.len() - 1)..src.len(), BG).vpad(0.0)];
                let mut far_out = Vec::new();
                take_range_box_line_visits();
                ts.highlight_decorations_flow(TextFlow::Single(&layout), &far, src.len(), 1.0, [0.0, 0.0], rows, &mut far_out);
                assert!(far_out.is_empty());
                assert_eq!(take_range_box_line_visits(), 0);
            }
        }
    }

    #[test]
    fn paragraph_u2028_empty_trailing_visual_line_keeps_newline_highlight() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let src = "alpha\u{2028}\nbeta";
        let pl = make_paragraphs(&mut ts, src, style, 1.0, None);
        assert_eq!(pl.paragraphs.len(), 2);
        let p0 = pl.paragraph(0).unwrap();
        assert_eq!(p0.layout.len(), 2);
        let empty_last = p0.layout.get(1).unwrap();
        let lr = empty_last.text_range();
        assert!(lr.start >= lr.end, "expected empty trailing visual line after U+2028, got {lr:?}");
        let rows = (p0.y + empty_last.top() + 4.0)..(p0.y + empty_last.bottom() - 4.0);
        let origin = [3.0_f32, 7.0_f32];

        for range in [p0.end_byte()..(p0.end_byte() + 1), 0..src.len()] {
            let hl = [TextHighlight::new(range.clone(), BG).pad(2.0).vpad(0.0)];
            let (mut full, mut culled) = (Vec::new(), Vec::new());
            ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &hl, src.len(), 1.0, origin, f32::NEG_INFINITY..f32::INFINITY, &mut full);
            ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &hl, src.len(), 1.0, origin, rows.clone(), &mut culled);
            let exp = snap_iter(full.iter().filter(|d| d.line_index == 1));
            assert_eq!(exp.len(), 1, "expected newline highlight on empty trailing line for {range:?}");
            assert_eq!(snap_iter(&culled), exp, "U+2028 trailing newline parity for {range:?}");
        }

        let mut head_only = Vec::new();
        ts.highlight_decorations_flow(TextFlow::Paragraphs(&pl), &[TextHighlight::new(0..5, BG).vpad(0.0)], src.len(), 1.0, origin, rows, &mut head_only);
        assert!(head_only.is_empty());
    }

    #[test]
    fn single_fractional_inline_box_overhang_survives_positive_leading() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(8.0, 400.0).lh(20.0);
        let body = "a \u{FFFC} b\nx\nx";
        let start = body.find('\u{FFFC}').unwrap();
        let end = start + '\u{FFFC}'.len_utf8();
        let pills = [PillChip {
            start: start as u32, end: end as u32, icon: None, icon_anim_rate: None, icon_playback: None,
            image: None, bg: None, fg: None, ring: None, radius: None, pad_x: None, margin_x: None,
            bare: Some(Box::new(BareIcon {
                size: 0.0, gap: 0.0, radius: 0.0, image: None,
                replace: Some(Replace { width: 14.0, ascent: 10.0, descent: 10.25, rise: 0.0, bleed: 0.0 }),
                label: None, help: None,
            })),
        }];
        let mut spec = TextInput::plain(body, &[], style);
        spec.pills = &pills;
        spec.line_height_mode = LineHeightMode::Absolute;
        let layout = ts.layout_for_spec(&spec, 1.0, None, Alignment::Start);
        assert_eq!(layout.len(), 3);
        assert!(layout.shaped.quantize && !layout.shaped.inline_boxes.is_empty());
        let root = layout.shaped.span_metrics[0];
        assert!(root.ascent - root.over <= -4.0 && root.descent.abs() - root.under <= -4.0, "expected positive leading: {root:?}");
        let m0 = layout.get(0).unwrap().metrics();
        assert!((m0.content_block_max_coord - m0.block_max_coord - 0.25).abs() < 1e-4, "expected 0.25 quantized overhang: {m0:?}");
        let (_, down) = layout_overhang(&layout).expect("finite overhang");
        assert!(down >= 0.25, "overhang must cover 0.25 inline-box quantization slack, got {down}");

        let rows = (m0.block_max_coord + 0.1)..(m0.block_max_coord + 0.2);
        let origin = [0.0_f32, 0.3_f32];
        let h_img = TextHighlight::new(start..end, BG).vpad(0.0);
        let (mut full, mut culled) = (Vec::new(), Vec::new());
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_img.clone()], body.len(), 1.0, origin, f32::NEG_INFINITY..f32::INFINITY, &mut full);
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &[h_img.clone()], body.len(), 1.0, origin, rows.clone(), &mut culled);
        assert_eq!(full.len(), 1);
        assert_eq!(snap_iter(&culled), snap_iter(&full));

        let mixed = [h_img, TextHighlight::new((body.len() - 1)..body.len(), BG2).vpad(5.0)];
        let mut mixed_out = Vec::new();
        ts.highlight_decorations_flow(TextFlow::Single(&layout), &mixed, body.len(), 1.0, origin, rows, &mut mixed_out);
        assert_eq!(snap_iter(&mixed_out), snap_iter(&full));
    }
}
