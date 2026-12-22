//! Selection boxes and line extents in device coordinates.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use super::{
    BlockLine, BoundingBox, BreakReason, BrokenParagraph, Flow, LineView, ParagraphLayout, Piece, PositionedItem, TextFlow, cursor,
    is_hidden_size,
};

const TRIM_VEC_CAP: usize = 64;
const MAX_VEC_CAP: usize = 512;

#[derive(Default)]
struct FlowGeomScratch {
    line_tops: Vec<f64>,
    line_indices: Vec<usize>,
    boxes: Vec<(BoundingBox, usize)>,
    waiting_boxes: Vec<(BoundingBox, f32, usize)>,
    intervals: Vec<(f64, f64, f64, f64)>,
}
#[inline]
fn clear_and_cap_vec<T>(v: &mut Vec<T>, cap: usize) -> bool {
    v.clear();
    if v.capacity() > cap { v.shrink_to(cap); if v.capacity() > cap { *v = Vec::new(); } }
    v.capacity() > 0
}
impl FlowGeomScratch {
    fn clear(&mut self) {
        self.line_tops.clear(); self.line_indices.clear(); self.boxes.clear();
        self.waiting_boxes.clear(); self.intervals.clear();
    }
    fn clear_and_cap(&mut self, cap: usize) -> bool {
        clear_and_cap_vec(&mut self.line_tops, cap) | clear_and_cap_vec(&mut self.line_indices, cap)
            | clear_and_cap_vec(&mut self.boxes, cap) | clear_and_cap_vec(&mut self.waiting_boxes, cap)
            | clear_and_cap_vec(&mut self.intervals, cap)
    }
}

rune_core::tls::thread_local! {
    static FLOW_GEOM_SCRATCH: RefCell<Option<FlowGeomScratch>> = const { RefCell::new(None) };
    static FLOW_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static FLOW_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}
fn take_flow_geom_scratch() -> Option<FlowGeomScratch> {
    FLOW_GEOM_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}
fn park_flow_geom_scratch(scratch: FlowGeomScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    let evicted = FLOW_GEOM_SCRATCH.try_with(|c| {
        let mut slot = c.try_borrow_mut().ok()?;
        if slot.is_some() || FLOW_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != expected_epoch { return None; }
        slot.replace(incoming.take()?)
    }).ok().flatten();
    drop(evicted); drop(incoming);
}
fn trim_flow_geom_scratch() {
    let epoch = FLOW_REST_EPOCH.try_with(|e| { let n = e.get().wrapping_add(1); e.set(n); n }).ok();
    let taken = take_flow_geom_scratch();
    if let (Some(mut s), Some(epoch)) = (taken, epoch) && s.clear_and_cap(TRIM_VEC_CAP) { park_flow_geom_scratch(s, epoch); }
}
fn release_flow_geom_scratch() {
    FLOW_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    drop(take_flow_geom_scratch());
}
#[cold] #[inline(never)]
fn register_flow_hooks() {
    register_thread_trim_hook(trim_flow_geom_scratch);
    register_thread_rest_hook(release_flow_geom_scratch);
}
struct FlowGeomScratchGuard { scratch: FlowGeomScratch, rest_epoch: u64 }
impl Drop for FlowGeomScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() { return; }
        let stale = self.rest_epoch.wrapping_add(1);
        if FLOW_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_VEC_CAP) { park_flow_geom_scratch(scratch, self.rest_epoch); }
    }
}
fn with_flow_geom_scratch<R>(f: impl FnOnce(&mut FlowGeomScratch) -> R) -> R {
    if !FLOW_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) { register_flow_hooks(); }
    let rest_epoch = FLOW_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut scratch = take_flow_geom_scratch().unwrap_or_default();
    scratch.clear();
    let mut guard = FlowGeomScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

trait RangeBoxEntry: Sized {
    const RECORD_LINE_INDEX: bool;
    fn from_parts(bb: BoundingBox, base: f32, line: usize) -> Self;
    fn bbox(&self) -> &BoundingBox;
    fn bbox_mut(&mut self) -> &mut BoundingBox;
    fn line_index(&self, line_indices: &[usize], idx: usize) -> usize;
    fn push_waiting(pl: &ParagraphLayout, p: &Piece<'_>, a: usize, b: usize, out: &mut Vec<Self>, scratch: &mut FlowGeomScratch, shape_budget: &mut usize);
}
impl RangeBoxEntry for (BoundingBox, f32, usize) {
    const RECORD_LINE_INDEX: bool = false;
    #[inline] fn from_parts(bb: BoundingBox, base: f32, line: usize) -> Self { (bb, base, line) }
    #[inline] fn bbox(&self) -> &BoundingBox { &self.0 }
    #[inline] fn bbox_mut(&mut self) -> &mut BoundingBox { &mut self.0 }
    #[inline] fn line_index(&self, _line_indices: &[usize], _idx: usize) -> usize { self.2 }
    fn push_waiting(pl: &ParagraphLayout, p: &Piece<'_>, a: usize, b: usize, out: &mut Vec<Self>, scratch: &mut FlowGeomScratch, shape_budget: &mut usize) {
        super::waiting::push_range_boxes(pl, p, a, b, out, &mut scratch.line_tops, shape_budget);
    }
}
impl RangeBoxEntry for (BoundingBox, f32) {
    const RECORD_LINE_INDEX: bool = true;
    #[inline] fn from_parts(bb: BoundingBox, base: f32, _line: usize) -> Self { (bb, base) }
    #[inline] fn bbox(&self) -> &BoundingBox { &self.0 }
    #[inline] fn bbox_mut(&mut self) -> &mut BoundingBox { &mut self.0 }
    #[inline] fn line_index(&self, line_indices: &[usize], idx: usize) -> usize { line_indices[idx] }
    fn push_waiting(pl: &ParagraphLayout, p: &Piece<'_>, a: usize, b: usize, out: &mut Vec<Self>, scratch: &mut FlowGeomScratch, shape_budget: &mut usize) {
        scratch.waiting_boxes.clear();
        super::waiting::push_range_boxes(pl, p, a, b, &mut scratch.waiting_boxes, &mut scratch.line_tops, shape_budget);
        out.reserve(scratch.waiting_boxes.len());
        scratch.line_indices.reserve(scratch.waiting_boxes.len());
        for (bb, base, line) in scratch.waiting_boxes.drain(..) { out.push((bb, base)); scratch.line_indices.push(line); }
    }
}

/// Clamps vertical overlap between consecutive distinct lines across adjacent paragraphs
/// (including newline boxes and negative half-leading across `\n`).
fn clamp_paragraph_line_overlaps<T: RangeBoxEntry>(out: &mut [T], line_tops: &[f64], line_indices: &[usize]) {
    if out.len() < 2 { return; }
    let (mut prev_start, mut prev_end, mut prev_li) = (0usize, 1usize, out[0].line_index(line_indices, 0));
    while prev_end < out.len() && out[prev_end].line_index(line_indices, prev_end) == prev_li { prev_end += 1; }
    while prev_end < out.len() {
        let (curr_start, curr_li) = (prev_end, out[prev_end].line_index(line_indices, prev_end));
        let mut curr_end = curr_start + 1;
        while curr_end < out.len() && out[curr_end].line_index(line_indices, curr_end) == curr_li { curr_end += 1; }
        if curr_li > prev_li {
            let (mut prev_min_y0, mut prev_max_y1) = (f64::INFINITY, f64::NEG_INFINITY);
            for item in &out[prev_start..prev_end] {
                prev_min_y0 = prev_min_y0.min(f64::from(item.bbox().y0));
                prev_max_y1 = prev_max_y1.max(f64::from(item.bbox().y1));
            }
            let (mut curr_min_y0, mut curr_max_y1) = (f64::INFINITY, f64::NEG_INFINITY);
            for item in &out[curr_start..curr_end] {
                curr_min_y0 = curr_min_y0.min(f64::from(item.bbox().y0));
                curr_max_y1 = curr_max_y1.max(f64::from(item.bbox().y1));
            }
            if prev_max_y1 > curr_min_y0 {
                let top = line_tops[curr_start];
                let split = if top.is_finite() && top > prev_min_y0 && top < curr_max_y1 { top } else { 0.5 * (prev_max_y1 + curr_min_y0) } as f32;
                for item in &mut out[prev_start..prev_end] { let bb = item.bbox_mut(); bb.y1 = bb.y1.min(split).max(bb.y0); }
                for item in &mut out[curr_start..curr_end] { let bb = item.bbox_mut(); bb.y0 = bb.y0.max(split).min(bb.y1); }
            }
        }
        (prev_start, prev_end, prev_li) = (curr_start, curr_end, curr_li);
    }
}

fn collect_range_boxes<T: RangeBoxEntry>(flow: TextFlow<'_>, a: usize, b: usize, pill_boxes: bool) -> Vec<T> {
    if a >= b { return Vec::new(); }
    let baseline = |l: &BrokenParagraph, i: usize| l.get(i).map_or(0.0, |line| line.metrics().baseline);
    if let TextFlow::Columns(cl) = flow {
        let mut boxes = cursor::range_boxes_unclamped(&cl.layout, a, b, pill_boxes);
        cursor::clamp_adjacent_line_overlaps_by(
            &mut boxes,
            |p, c| cl.column_for_line(p).map(|col| col.lines.start) == cl.column_for_line(c).map(|col| col.lines.start),
            |_, c| cl.layout.get(c).map(|l| l.metrics().block_min_coord as f64),
        );
        let mut out = Vec::with_capacity(boxes.len());
        for (mut bb, i) in boxes {
            let Some(col) = cl.column_for_line(i) else { continue };
            bb.x0 += col.x; bb.x1 += col.x; bb.y0 += col.y_offset; bb.y1 += col.y_offset;
            out.push(T::from_parts(bb, baseline(&cl.layout, i) + col.y_offset, i));
        }
        return out;
    }
    with_flow_geom_scratch(|scratch| match flow {
        TextFlow::Custom(_) | TextFlow::Columns(_) => Vec::new(),
        TextFlow::Single(l) => {
            cursor::range_boxes_into(l, a, b, pill_boxes, &mut scratch.boxes, &mut scratch.intervals);
            let mut out = Vec::with_capacity(scratch.boxes.len());
            for &(bb, i) in &scratch.boxes { out.push(T::from_parts(bb, baseline(l, i), i)); }
            out
        }
        TextFlow::Paragraphs(pl) => {
            let (mut out, mut shape_budget) = (Vec::new(), super::waiting::MAX_RANGE_SHAPED_LINES);
            for p in pl.paragraph_window(a, b) {
                if !p.shaped && !p.is_blank() { T::push_waiting(pl, &p, a, b, &mut out, scratch, &mut shape_budget); continue; }
                let (y, base_line, blank) = (p.y as f64, pl.paragraph_line_offset(p.index), p.is_blank());
                if let Some((sa, sb)) = p.clip(a, b) {
                    cursor::range_boxes_into(p.layout, sa, sb, pill_boxes, &mut scratch.boxes, &mut scratch.intervals);
                } else { scratch.boxes.clear(); }
                flow.push_newline_box(pl, &p, a, b, &mut scratch.boxes);
                for (mut bb, i) in scratch.boxes.drain(..) {
                    bb.x0 += p.x; bb.x1 += p.x; bb.y0 += p.y; bb.y1 += p.y;
                    let (base, top) = if blank { (pl.blank_box[0], y) } else {
                        p.layout.get(i).map_or((pl.blank_box[0], y), |line| { let m = line.metrics(); (m.baseline, y + f64::from(m.block_min_coord)) })
                    };
                    let line_idx = base_line + i;
                    out.push(T::from_parts(bb, base + p.y, line_idx));
                    scratch.line_tops.push(top);
                    if T::RECORD_LINE_INDEX { scratch.line_indices.push(line_idx); }
                }
            }
            clamp_paragraph_line_overlaps(&mut out, &scratch.line_tops, &scratch.line_indices);
            out
        }
    })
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
        if let TextFlow::Custom(c) = self { return c.range_boxes(a, b); }
        collect_range_boxes(self, a, b, pill_boxes)
    }

    /// Like [`Self::range_boxes`], returning `(box, baseline, visual_line_index)` per visual line.
    #[doc(hidden)]
    pub fn range_boxes_with_lines(self, a: usize, b: usize, pill_boxes: bool) -> Vec<(BoundingBox, f32, usize)> {
        if let TextFlow::Custom(c) = self { return c.range_boxes_with_lines(a, b); }
        collect_range_boxes(self, a, b, pill_boxes)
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
        if a >= b { return Vec::new(); }
        if let TextFlow::Custom(c) = self { return c.inline_range_boxes(a, b); }
        with_flow_geom_scratch(|scratch| {
            let mut out = Vec::new();
            match self {
                TextFlow::Custom(_) => {}
                TextFlow::Single(l) => {
                    piece_boxes(l, a, b, &mut scratch.boxes, &mut scratch.intervals, &mut out, |_| Some((0.0, 0.0)));
                }
                TextFlow::Columns(cl) => {
                    piece_boxes(&cl.layout, a, b, &mut scratch.boxes, &mut scratch.intervals, &mut out, |line_idx| {
                        cl.column_for_line(line_idx).map(|c| (c.x, c.y_offset))
                    });
                }
                TextFlow::Paragraphs(pl) => {
                    let mut shape_budget = super::waiting::MAX_RANGE_SHAPED_LINES;
                    for p in pl.paragraph_window(a, b) {
                        if !p.shaped && !p.is_blank() {
                            super::waiting::push_inline_boxes(pl, &p, a, b, &mut out, &mut shape_budget);
                        } else if let Some((sa, sb)) = p.clip(a, b) {
                            piece_boxes(p.layout, sa, sb, &mut scratch.boxes, &mut scratch.intervals, &mut out, |_| Some((p.x, p.y)));
                        }
                    }
                }
            }
            out
        })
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

#[cfg(test)]
#[path = "geometry_fast_tests.rs"]
mod fast_tests;
