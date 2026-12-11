//! Rounded background fills and rings for text highlights across single, column, paragraph, and
//! custom text flows.

use parley::{Layout, PositionedLayoutItem};
use rune_core::HashMap as FxHashMap;
use rune_core::color::Color;

use super::{Deco, Decoration, IntervalIndex, PaintedDeco, Visit, count_visit};
use crate::{Ink, TextFlow, TextHighlight, TextSystem, is_hidden_size, range_boxes};

impl TextSystem {
    /// Rounded background fills and rings for `highlights` in device px.
    #[cfg(test)]
    pub(crate) fn highlight_decorations(
        &self,
        layout: &Layout<Ink>,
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
                TextFlow::Custom(c) => crate::measurer::push_highlight_boxes(c, a..b, rows.clone(), origin, pad, vpad, radius, h.bg, ring, byte, out),
                TextFlow::Single(l) => {
                    let boxes = range_boxes(l, a, b, false);
                    push_highlight_boxes(l, 0, 0, cache.as_mut(), boxes, a..b, origin, pad, vpad, radius, h.bg, ring, byte, None, out);
                }
                TextFlow::Columns(cl) => {
                    let all_boxes = range_boxes(&cl.layout, a, b, false);
                    for (ci, col) in cl.columns.iter().enumerate() {
                        if col.height < rows.start || 0.0 > rows.end {
                            continue;
                        }
                        let col_boxes: Vec<_> = all_boxes.iter().copied().filter(|&(_, li)| col.lines.contains(&li)).collect();
                        if col_boxes.is_empty() {
                            continue;
                        }
                        push_highlight_boxes(
                            &cl.layout, ci, 0, cache.as_mut(), col_boxes, a..b,
                            [origin[0] + col.x, origin[1] + col.y_offset], pad, vpad, radius, h.bg, ring, byte, None, out,
                        );
                    }
                }
                TextFlow::Paragraphs(pl) => {
                    for p in pl.paragraph_window(a, b) {
                        if p.y + p.height < rows.start || p.y > rows.end {
                            continue;
                        }
                        let clipped = p.clip(a, b);
                        let mut boxes = clipped.map_or_else(Vec::new, |(sa, sb)| range_boxes(p.layout, sa, sb, false));
                        flow.push_newline_box(pl, &p, a, b, &mut boxes);
                        let (sa, sb) = clipped.unwrap_or((p.shaped(p.end), p.shaped(p.end)));
                        let base_line = pl.paragraph_line_offset(p.index);
                        push_highlight_boxes(p.layout, p.index, base_line, cache.as_mut(), boxes, sa..sb, [origin[0] + p.x, origin[1] + p.y], pad, vpad, radius, h.bg, ring, byte, Some(pl.blank_box), out);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_highlight_boxes(
    layout: &Layout<Ink>, para_idx: usize, base_line: usize, mut cache: Option<&mut HighlightLineCache>,
    boxes: Vec<(parley::BoundingBox, usize)>, range: std::ops::Range<usize>, origin: [f32; 2],
    pad: f32, vpad: f32, radius: f32, color: Color, ring: Option<(Color, f32)>,
    byte: u32, blank: Option<[f32; 3]>, out: &mut Vec<PaintedDeco>,
) {
    let mut last: Option<(usize, usize)> = None;
    let mut last_line_metrics: Option<(usize, Option<(f32, f32)>)> = None;
    for (bb, line_idx) in boxes {
        let w = (bb.x1 - bb.x0) as f32;
        if w <= 0.0 {
            continue;
        }
        let x0 = origin[0] + bb.x0 as f32;
        let (mut top, mut bot) = ((origin[1] + bb.y0 as f32).round(), (origin[1] + bb.y1 as f32).round());
        let span_y = layout.get(line_idx).and_then(|l| {
            let bx = (bb.x0 as f32, bb.x1 as f32);
            if let Some((_, m)) = last_line_metrics.filter(|&(li, _)| li == line_idx) {
                return m;
            }
            let (m, has_shift) = match cache.as_deref_mut() {
                Some(c) => c.metrics(layout, &l, para_idx, line_idx, range.clone(), bx),
                None => scan_highlight_line(layout, &l, range.clone(), bx),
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
        let rect = [x0 - pad, top, w + 2.0 * pad, (bot - top).max(0.0)];
        let merge_idx = last.filter(|&(li, _)| li == line_idx).and_then(|(_, idx)| {
            let (d, _) = out[idx].paint();
            ((d.rect[0] + d.rect[2] - rect[0] - 2.0 * pad).abs() < 1.0).then_some(idx)
        });
        if let Some(idx) = merge_idx {
            let (d, _) = out[idx].paint();
            if rect[3] > d.rect[3] {
                (d.rect[1], d.rect[3]) = (rect[1], rect[3]);
            }
            d.rect[2] = rect[0] + rect[2] - d.rect[0];
        } else {
            last = Some((line_idx, out.len()));
            out.push(PaintedDeco::new(Deco { rect, color, radius }, ring, byte).with_line((base_line + line_idx) as u32));
        }
    }
}

fn scan_highlight_line(layout: &Layout<Ink>, l: &parley::Line<'_, Ink>, range: std::ops::Range<usize>, bx: (f32, f32)) -> (Option<(f32, f32)>, bool) {
    let line_base = l.metrics().baseline;
    let mut has_shift = false;
    let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
    for item in l.items() {
        let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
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
    fn new(layout: &Layout<Ink>, l: &parley::Line<'_, Ink>) -> Self {
        let line_base = l.metrics().baseline;
        let mut has_shift = false;
        let mut runs = Vec::new();
        let (mut sorted, mut prev_start) = (true, 0usize);
        for item in l.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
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
    fn metrics(&mut self, layout: &Layout<Ink>, l: &parley::Line<'_, Ink>, para_idx: usize, line_idx: usize, range: std::ops::Range<usize>, bx: (f32, f32)) -> (Option<(f32, f32)>, bool) {
        self.lines.entry((para_idx, line_idx)).or_insert_with(|| HighlightLine::new(layout, l)).metrics(range, bx)
    }
}
