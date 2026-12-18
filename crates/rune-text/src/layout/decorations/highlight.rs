//! Rounded background fills and rings for text highlights across single, column, paragraph, and
//! custom text flows.

use crate::{BoundingBox, BrokenParagraph, LineView, PositionedItem};
use rune_core::HashMap as FxHashMap;
use rune_core::color::Color;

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
        let mut cache = (highlights.len() > 1).then(HighlightLineCache::default);
        let mut box_cache = (highlights.len() > 1).then(super::super::cursor::RangeBoxCache::default);
        let (mut boxes_scratch, mut intervals_scratch) = (Vec::new(), Vec::new());
        let mut col_boxes = Vec::new();
        for h in highlights {
            let (a, b) = ((h.start as usize).min(len), (h.end as usize).min(len));
            if a >= b || (h.bg.a <= 0.0 && h.ring.is_none()) {
                continue;
            }
            let pad = h.pad * scale;
            let radius = h.radius * scale;
            let vpad = h.vpad * scale;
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
                    let (a, b) = snap_range_to_clusters(l, a, b);
                    match box_cache.as_mut() {
                        Some(bc) => bc.range_boxes_into(l, 0, a, b, &mut boxes_scratch),
                        None => super::super::cursor::range_boxes_into(l, a, b, false, &mut boxes_scratch, &mut intervals_scratch),
                    }
                    push_highlight_boxes(l, 0, 0, cache.as_mut(), &boxes_scratch, a..b, origin, pad, vpad, radius, h.bg, ring, byte, None, out);
                }
                TextFlow::Columns(cl) => {
                    let (a, b) = snap_range_to_clusters(&cl.layout, a, b);
                    match box_cache.as_mut() {
                        Some(bc) => bc.range_boxes_into(&cl.layout, 0, a, b, &mut boxes_scratch),
                        None => super::super::cursor::range_boxes_into(&cl.layout, a, b, false, &mut boxes_scratch, &mut intervals_scratch),
                    }
                    for (ci, col) in cl.columns.iter().enumerate() {
                        if col.height < rows.start || 0.0 > rows.end {
                            continue;
                        }
                        col_boxes.clear();
                        col_boxes.extend(boxes_scratch.iter().copied().filter(|&(_, li)| col.lines.contains(&li)));
                        if col_boxes.is_empty() {
                            continue;
                        }
                        push_highlight_boxes(
                            &cl.layout, ci, 0, cache.as_mut(), &col_boxes, a..b,
                            [origin[0] + col.x, origin[1] + col.y_offset], pad, vpad, radius, h.bg, ring, byte, None, out,
                        );
                    }
                }
                TextFlow::Paragraphs(pl) => {
                    for p in pl.paragraph_window(a, b) {
                        if p.y + p.height < rows.start || p.y > rows.end {
                            continue;
                        }
                        let clipped = p.clip(a, b).map(|(sa, sb)| snap_range_to_clusters(p.layout, sa, sb));
                        match clipped {
                            Some((sa, sb)) => match box_cache.as_mut() {
                                Some(bc) => bc.range_boxes_into(p.layout, p.index, sa, sb, &mut boxes_scratch),
                                None => super::super::cursor::range_boxes_into(p.layout, sa, sb, false, &mut boxes_scratch, &mut intervals_scratch),
                            },
                            None => boxes_scratch.clear(),
                        }
                        flow.push_newline_box(pl, &p, a, b, &mut boxes_scratch);
                        let (sa, sb) = clipped.unwrap_or((p.shaped(p.end), p.shaped(p.end)));
                        let base_line = pl.paragraph_line_offset(p.index);
                        let from = out.len();
                        push_highlight_boxes(p.layout, p.index, base_line, cache.as_mut(), &boxes_scratch, sa..sb, [origin[0] + p.x, origin[1] + p.y], pad, vpad, radius, h.bg, ring, byte, Some(pl.blank_box), out);
                        let next_start = pl.paragraph_start_byte(p.index + 1);
                        let includes_nl = next_start.is_some() && a <= p.end && p.end < b;
                        let nl_end = next_start.map_or(p.end, |ns| ns.min(b));
                        let last_line = base_line + p.layout.len().saturating_sub(1);
                        let nl_slot = includes_nl.then(|| {
                            let iter = out[from..].iter().enumerate().filter(|(_, d)| d.line_index as usize == last_line);
                            if p.flow == Flow::Rtl {
                                iter.min_by(|(_, x), (_, y)| x.rect[0].total_cmp(&y.rect[0])).map(|(k, _)| from + k)
                            } else {
                                iter.max_by(|(_, x), (_, y)| (x.rect[0] + x.rect[2]).total_cmp(&(y.rect[0] + y.rect[2]))).map(|(k, _)| from + k)
                            }
                        }).flatten();
                        for (off, d) in out[from..].iter_mut().enumerate() {
                            let mut cs = p.content(d.start_byte as usize);
                            let mut ce = p.content(d.end_byte as usize);
                            if nl_slot == Some(from + off) {
                                if cs == ce {
                                    cs = p.end;
                                    ce = nl_end;
                                } else {
                                    ce = ce.max(nl_end);
                                }
                            }
                            d.start_byte = cs as u32;
                            d.end_byte = ce.max(cs) as u32;
                        }
                    }
                }
            }
        }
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
    fn new(layout: &BrokenParagraph, l: &LineView<'_>) -> Self {
        let line_base = l.metrics().baseline;
        let mut has_shift = false;
        let mut runs = Vec::new();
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
}

impl HighlightLineCache {
    fn metrics(&mut self, layout: &BrokenParagraph, l: &LineView<'_>, para_idx: usize, line_idx: usize, range: std::ops::Range<usize>, bx: (f32, f32)) -> (Option<(f32, f32)>, bool) {
        self.lines.entry((para_idx, line_idx)).or_insert_with(|| HighlightLine::new(layout, l)).metrics(range, bx)
    }
}

#[cfg(test)]
#[path = "highlight_tests.rs"]
mod tests;
