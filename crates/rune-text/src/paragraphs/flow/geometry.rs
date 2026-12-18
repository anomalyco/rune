//! Selection boxes and line extents in device coordinates.

use super::{
    BlockLine, BoundingBox, BreakReason, BrokenParagraph, Flow, LineView, ParagraphLayout, Piece, PositionedItem, TextFlow, cursor,
    is_hidden_size, range_boxes,
};

/// Clamps vertical overlap between consecutive distinct lines across adjacent paragraphs
/// (including newline boxes and negative half-leading across `\n`).
fn clamp_paragraph_line_overlaps(
    out: &mut [(BoundingBox, f32, usize)],
    line_tops: &[f64],
) {
    if out.len() < 2 {
        return;
    }
    let mut prev_start = 0usize;
    let mut prev_end = 1usize;
    while prev_end < out.len() && out[prev_end].2 == out[prev_start].2 {
        prev_end += 1;
    }
    while prev_end < out.len() {
        let curr_start = prev_end;
        let curr_li = out[curr_start].2;
        let mut curr_end = curr_start + 1;
        while curr_end < out.len() && out[curr_end].2 == curr_li {
            curr_end += 1;
        }
        let prev_li = out[prev_start].2;
        if curr_li > prev_li {
            let (mut prev_min_y0, mut prev_max_y1) = (f64::INFINITY, f64::NEG_INFINITY);
            for (bb, _, _) in &out[prev_start..prev_end] {
                prev_min_y0 = prev_min_y0.min(f64::from(bb.y0));
                prev_max_y1 = prev_max_y1.max(f64::from(bb.y1));
            }
            let (mut curr_min_y0, mut curr_max_y1) = (f64::INFINITY, f64::NEG_INFINITY);
            for (bb, _, _) in &out[curr_start..curr_end] {
                curr_min_y0 = curr_min_y0.min(f64::from(bb.y0));
                curr_max_y1 = curr_max_y1.max(f64::from(bb.y1));
            }
            if prev_max_y1 > curr_min_y0 {
                let top = line_tops[curr_start];
                let split = if top.is_finite() && top > prev_min_y0 && top < curr_max_y1 {
                    top
                } else {
                    0.5 * (prev_max_y1 + curr_min_y0)
                } as f32;
                for (bb, _, _) in &mut out[prev_start..prev_end] {
                    bb.y1 = bb.y1.min(split).max(bb.y0);
                }
                for (bb, _, _) in &mut out[curr_start..curr_end] {
                    bb.y0 = bb.y0.max(split).min(bb.y1);
                }
            }
        }
        prev_start = curr_start;
        prev_end = curr_end;
    }
}

impl TextFlow<'_> {
    /// Extends `p`'s trailing box or appends a newline box when `a..b` crosses `p`'s line break.
    pub(crate) fn push_newline_box(self, pl: &ParagraphLayout, p: &Piece<'_>, a: usize, b: usize, boxes: &mut Vec<(BoundingBox, usize)>) {
        if p.index + 1 >= pl.paragraphs.len() || a > p.end || p.end >= b { return; }
        if let Some((li, line)) = p.layout.lines().enumerate().next_back().filter(|_| !p.is_blank()) {
            let m = line.metrics();
            let (top, bot) = (m.block_min_coord.min(m.content_block_min_coord) as f64, m.block_max_coord.max(m.content_block_max_coord) as f64);
            let (ws, rtl, x) = (cursor::newline_width(&line, pl.newline), p.flow == Flow::Rtl, (m.inline_min_coord + m.offset) as f64);
            let on_line = boxes.iter_mut().filter(|(_, idx)| *idx == li);
            let edge = if rtl { on_line.min_by(|l, r| l.0.x0.total_cmp(&r.0.x0)) } else { on_line.max_by(|l, r| l.0.x1.total_cmp(&r.0.x1)) };
            match (edge, rtl) {
                (Some((bb, _)), false) => bb.x1 += ws as f32,
                (Some((bb, _)), true) => bb.x0 -= ws as f32,
                (None, false) => boxes.push((BoundingBox::new((x + m.advance as f64) as f32, top as f32, (x + m.advance as f64 + ws) as f32, bot as f32), li)),
                (None, true) => boxes.push((BoundingBox::new((x - ws) as f32, top as f32, x as f32, bot as f32), li)),
            }
        } else {
            let x = self.blank_start(p, pl.newline) as f64;
            boxes.push((BoundingBox::new(x as f32, 0.0, x as f32 + pl.newline, p.height), 0));
        }
    }

    /// 0-based visual line index offset for `piece` within this text flow.
    #[doc(hidden)]
    pub fn piece_line_offset(self, piece: &Piece<'_>) -> usize {
        match self {
            TextFlow::Paragraphs(pl) => pl.paragraph_line_offset(piece.index),
            TextFlow::Single(_) | TextFlow::Columns(_) | TextFlow::Custom(_) => 0,
        }
    }

    /// Boxes covering content bytes `a..b`, each with its line's baseline (see
    /// [`range_boxes`](crate::range_boxes)); a selected line break between paragraphs shows at the
    /// end of the line it ends, on the side its paragraph ends.
    pub fn range_boxes(self, a: usize, b: usize, pill_boxes: bool) -> Vec<(BoundingBox, f32)> {
        self.range_boxes_with_lines(a, b, pill_boxes).into_iter().map(|(bb, base, _)| (bb, base)).collect()
    }

    /// Like [`Self::range_boxes`], returning `(box, baseline, visual_line_index)` per visual line.
    #[doc(hidden)]
    pub fn range_boxes_with_lines(self, a: usize, b: usize, pill_boxes: bool) -> Vec<(BoundingBox, f32, usize)> {
        let baseline = |l: &BrokenParagraph, i: usize| l.get(i).map_or(0.0, |line| line.metrics().baseline);
        let pl = match self {
            TextFlow::Custom(c) => return c.range_boxes_with_lines(a, b),
            TextFlow::Single(l) => return range_boxes(l, a, b, pill_boxes).into_iter().map(|(bb, i)| (bb, baseline(l, i), i)).collect(),
            TextFlow::Columns(cl) => {
                if a >= b { return Vec::new(); }
                let mut boxes = cursor::range_boxes_unclamped(&cl.layout, a, b, pill_boxes);
                cursor::clamp_adjacent_line_overlaps_by(
                    &mut boxes,
                    |prev_li, curr_li| {
                        cl.column_for_line(prev_li).map(|c| c.lines.start)
                            == cl.column_for_line(curr_li).map(|c| c.lines.start)
                    },
                    |_, curr_li| cl.layout.get(curr_li).map(|l| l.metrics().block_min_coord as f64),
                );
                let mut out = Vec::with_capacity(boxes.len());
                for (mut bb, i) in boxes {
                    let Some(col) = cl.column_for_line(i) else { continue };
                    let (x, y) = (col.x, col.y_offset);
                    bb.x0 += x; bb.x1 += x; bb.y0 += y; bb.y1 += y;
                    out.push((bb, baseline(&cl.layout, i) + col.y_offset, i));
                }
                return out;
            }
            TextFlow::Paragraphs(pl) => pl,
        };
        let mut out = Vec::new();
        let mut line_tops: Vec<f64> = Vec::new();
        if a >= b { return out; }
        let mut shape_budget = super::waiting::MAX_RANGE_SHAPED_LINES;
        let (mut boxes_scratch, mut intervals_scratch) = (Vec::new(), Vec::new());
        for p in pl.paragraph_window(a, b) {
            if !p.shaped && !p.is_blank() {
                super::waiting::push_range_boxes(pl, &p, a, b, &mut out, &mut line_tops, &mut shape_budget);
                continue;
            }
            let (y, base_line) = (p.y as f64, pl.paragraph_line_offset(p.index));
            if let Some((sa, sb)) = p.clip(a, b) {
                cursor::range_boxes_into(p.layout, sa, sb, pill_boxes, &mut boxes_scratch, &mut intervals_scratch);
            } else {
                boxes_scratch.clear();
            }
            self.push_newline_box(pl, &p, a, b, &mut boxes_scratch);
            let blank = p.is_blank();
            for (mut bb, i) in boxes_scratch.drain(..) {
                bb.x0 += p.x; bb.x1 += p.x; bb.y0 += p.y; bb.y1 += p.y;
                let (base, top) = if blank {
                    (pl.blank_box[0], y)
                } else {
                    p.layout.get(i).map_or((pl.blank_box[0], y), |line| {
                        let m = line.metrics();
                        (m.baseline, y + f64::from(m.block_min_coord))
                    })
                };
                out.push((bb, base + p.y, base_line + i));
                line_tops.push(top);
            }
        }
        clamp_paragraph_line_overlaps(&mut out, &line_tops);
        out
    }

    /// Inline font-metric boxes (`[x0, baseline - ascent, x1, baseline + descent]` in device px)
    /// covering content bytes `a..b`, matching Blink's `Range::getBoundingClientRect()`. Falls
    /// back to the line box when no glyph run overlaps the range.
    pub fn inline_range_boxes(self, a: usize, b: usize) -> Vec<BoundingBox> {
        fn piece_boxes(
            l: &BrokenParagraph,
            sa: usize,
            sb: usize,
            boxes: &mut Vec<(BoundingBox, usize)>,
            intervals: &mut Vec<(f64, f64, f64, f64)>,
            out: &mut Vec<BoundingBox>,
            mut line_offset: impl FnMut(usize) -> Option<(f32, f32)>,
        ) {
            cursor::range_boxes_into(l, sa, sb, false, boxes, intervals);
            let mut pill_lookup = None;
            for (bb, line_idx) in boxes.drain(..) {
                let Some((x_off, y_off)) = line_offset(line_idx) else { continue };
                let (mut y0, mut y1) = (bb.y0, bb.y1);
                if let Some(line) = l.get(line_idx) {
                    let (bx0, bx1) = (bb.x0, bb.x1);
                    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
                    let (mut any_min_y, mut any_max_y) = (f32::INFINITY, f32::NEG_INFINITY);
                    for item in line.items() {
                        let PositionedItem::GlyphRun(gr) = item else { continue };
                        let run = gr.run();
                        if is_hidden_size(run.font_size()) {
                            continue;
                        }
                        let r = run.text_range();
                        if r.start < sb && sa < r.end {
                            let fm = run.font_metrics();
                            let base = gr.baseline();
                            let (ry0, ry1) = (base - fm.ascent, base + fm.descent.abs());
                            any_min_y = any_min_y.min(ry0);
                            any_max_y = any_max_y.max(ry1);
                            if bx1 <= bx0 || gr.advance() <= 0.0 || (gr.offset() + gr.advance() > bx0 + 1e-3 && gr.offset() < bx1 - 1e-3) {
                                min_y = min_y.min(ry0);
                                max_y = max_y.max(ry1);
                            }
                        }
                    }
                    if min_y > max_y && any_min_y <= any_max_y {
                        (min_y, max_y) = (any_min_y, any_max_y);
                    }
                    cursor::for_each_pill_box_with_lookup(l, &line, true, &mut pill_lookup, |ib, start, end| {
                        if let Some(end) = end && start < sb && sa < end {
                            (min_y, max_y) = (min_y.min(ib.y), max_y.max(ib.y + ib.height));
                        }
                    });
                    if min_y <= max_y {
                        y0 = min_y;
                        y1 = max_y;
                    }
                }
                out.push(BoundingBox::new(bb.x0 + x_off, y0 + y_off, bb.x1 + x_off, y1 + y_off));
            }
        }
        let mut out = Vec::new();
        if a >= b {
            return out;
        }
        let (mut boxes_scratch, mut intervals_scratch) = (Vec::new(), Vec::new());
        match self {
            TextFlow::Custom(c) => return c.inline_range_boxes(a, b),
            TextFlow::Single(l) => {
                piece_boxes(l, a, b, &mut boxes_scratch, &mut intervals_scratch, &mut out, |_| Some((0.0, 0.0)));
            }
            TextFlow::Columns(cl) => {
                piece_boxes(&cl.layout, a, b, &mut boxes_scratch, &mut intervals_scratch, &mut out, |line_idx| {
                    cl.column_for_line(line_idx).map(|c| (c.x, c.y_offset))
                });
            }
            TextFlow::Paragraphs(pl) => {
                let mut shape_budget = super::waiting::MAX_RANGE_SHAPED_LINES;
                for p in pl.paragraph_window(a, b) {
                    if !p.shaped && !p.is_blank() {
                        super::waiting::push_inline_boxes(pl, &p, a, b, &mut out, &mut shape_budget);
                    } else if let Some((sa, sb)) = p.clip(a, b) {
                        piece_boxes(p.layout, sa, sb, &mut boxes_scratch, &mut intervals_scratch, &mut out, |_| Some((p.x, p.y)));
                    }
                }
            }
        }
        out
    }

    /// The span its lines cover across, from the leftmost line start to the rightmost end, or
    /// `None` with no lines.
    pub fn extent(self) -> Option<(f32, f32)> {
        if let TextFlow::Custom(c) = self { return c.extent(); }
        let (lo, hi) = self.pieces().flat_map(|p| {
            let x = p.x;
            p.line_range().filter_map(move |li| p.layout.get(li)).map(move |l| {
                let m = l.metrics();
                (x + m.inline_min_coord + m.offset, m.advance)
            })
        })
            .fold((f32::MAX, f32::NEG_INFINITY), |(lo, hi), (start, advance)| (lo.min(start), hi.max(start + advance)));
        (lo <= hi).then_some((lo, hi))
    }

    /// Contiguous vertical extent `(top, bottom)` in device px of all visual lines intersecting
    /// content bytes `start..end`, or `None` when no line intersects it.
    #[doc(hidden)]
    pub fn line_span(self, start: usize, end: usize, line_px: f32) -> Option<(f32, f32)> {
        if start >= end {
            return None;
        }
        let line_bounds = |line: &LineView<'_>| {
            let m = line.metrics();
            let bot = if m.block_max_coord > m.block_min_coord {
                m.block_max_coord
            } else {
                m.block_min_coord + line_px
            };
            (m.block_min_coord, bot)
        };
        match self {
            TextFlow::Custom(c) => c.line_span(start, end, line_px),
            TextFlow::Single(layout) => {
                let mut span: Option<(f32, f32)> = None;
                for line in layout.lines() {
                    let r = line.text_range();
                    if r.start < end && start < r.end {
                        let (t, b) = line_bounds(&line);
                        span = Some(match span {
                            Some((lo, hi)) => (lo.min(t), hi.max(b)),
                            None => (t, b),
                        });
                    }
                }
                span
            }
            TextFlow::Columns(cl) => {
                let mut span: Option<(f32, f32)> = None;
                for col in &cl.columns {
                    for li in col.lines.clone() {
                        let Some(line) = cl.layout.get(li) else { continue };
                        let r = line.text_range();
                        if r.start < end && start < r.end {
                            let (t, b) = line_bounds(&line);
                            let (t, b) = (col.y_offset + t, col.y_offset + b);
                            span = Some(match span {
                                Some((lo, hi)) => (lo.min(t), hi.max(b)),
                                None => (t, b),
                            });
                        }
                    }
                }
                span
            }
            TextFlow::Paragraphs(pl) => {
                let lo = pl.partition_point_line_span_lo(start);
                let hi = pl.partition_point_start_byte_lt(end);
                if lo >= hi {
                    return None;
                }
                let para_span = |k: usize| -> Option<(f32, f32)> {
                    let q = pl.paragraph(k).expect("k < len");
                    if q.is_blank() {
                        return Some((q.y, q.y + q.height));
                    }
                    let piece = pl.piece_of(k);
                    if !q.is_shaped() {
                        return super::waiting::line_span(pl, &piece, start, end);
                    }
                    let Some((sa, sb)) = piece.clip(start, end) else {
                        return Some((q.y, q.y + q.height));
                    };
                    let mut span: Option<(f32, f32)> = None;
                    for line in piece.layout.lines() {
                        let r = line.text_range();
                        if r.start < sb && sa < r.end {
                            let (t, b) = line_bounds(&line);
                            span = Some(match span {
                                Some((a, c)) => (a.min(t), c.max(b)),
                                None => (t, b),
                            });
                        }
                    }
                    Some(match span {
                        Some((t, b)) => (q.y + t, q.y + b),
                        None => (q.y, q.y + q.height),
                    })
                };
                let (top, bot0) = para_span(lo)?;
                let bot = if hi - 1 == lo {
                    bot0
                } else {
                    para_span(hi - 1).map_or(bot0, |(_, b)| b)
                };
                Some((top, bot.max(top)))
            }
        }
    }

    /// Its lines top to bottom, each marked when a paragraph ends with it.
    #[doc(hidden)] pub fn block_lines(self, line_px: f32) -> Vec<BlockLine> {
        if let TextFlow::Custom(c) = self { return c.block_lines(line_px); }
        let mut out = Vec::new();
        for p in self.pieces() {
            let at = out.len();
            for li in p.line_range() {
                let Some(line) = p.layout.get(li) else { continue };
                let m = line.metrics();
                let bottom = if m.block_max_coord > m.block_min_coord { m.block_max_coord } else { m.block_min_coord + line_px };
                out.push(BlockLine { top: p.y + m.block_min_coord, bottom: p.y + bottom, baseline: p.y + m.baseline, last: line.break_reason() == BreakReason::Explicit });
            }
            if !p.whole {
                if out.len() == at {
                    out.push(BlockLine { top: p.y, bottom: p.y + p.height, baseline: p.y + p.height * 0.8, last: false });
                }
                if let Some(l) = out.last_mut() { l.last = true; }
            }
        }
        out
    }
}
