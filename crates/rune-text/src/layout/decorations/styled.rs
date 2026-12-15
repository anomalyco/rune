//! Emission of styled paint-only [`TextDecoration`] lines (solid, double, dotted, dashed, wavy)
//! with optional thickness and vertical offset across underline, strikethrough, and overline.

use super::{
    Deco, DecoPattern, Decoration, IntervalIndex, PaintedDeco, StrikeSpanIndex, Visit,
    count_visit, custom_fragment_byte_range, double_stroke_and_gap, line_fragment_byte_range,
    snap_custom_range, snap_range_to_clusters,
};
use parley::{Layout, PositionedLayoutItem};
use rune_core::HashMap as FxHashMap;
use rune_core::color::Color;

use crate::{
    CustomTextLayout, DecorationLine, DecorationStyle, Ink, Span, TextDecoration, TextSystem,
    is_hidden_size, range_boxes,
};

#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn non_neg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[derive(Clone, Copy)]
struct RunMetrics {
    baseline: f32,
    ascent: f32,
    underline_offset: f32,
    underline_size: f32,
    strike_offset: f32,
    strike_size: f32,
}

fn best_run_metrics(line: &parley::Line<'_, Ink>, a: usize, b: usize, bx0: f32, bx1: f32) -> Option<RunMetrics> {
    let mut best: Option<(f32, RunMetrics)> = None;
    for item in line.items() {
        count_visit(Visit::StyledRun);
        let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
        let run = gr.run();
        if is_hidden_size(run.font_size()) {
            continue;
        }
        let r = run.text_range();
        if r.end <= a || b <= r.start {
            continue;
        }
        let overlap = (gr.offset() + gr.advance()).min(bx1) - gr.offset().max(bx0);
        if best.is_none_or(|(prev, _)| overlap > prev) {
            let fm = run.font_metrics();
            best = Some((
                overlap,
                RunMetrics {
                    baseline: gr.baseline(),
                    ascent: fm.ascent,
                    underline_offset: fm.underline_offset,
                    underline_size: fm.underline_size,
                    strike_offset: fm.strikethrough_offset,
                    strike_size: fm.strikethrough_size,
                },
            ));
        }
    }
    best.map(|(_, m)| m)
}

struct StyledRun {
    order: usize,
    start: usize,
    end: usize,
    x0: f32,
    x1: f32,
    metrics: RunMetrics,
}

struct StyledLine {
    index: IntervalIndex<StyledRun, f32>,
}

impl StyledLine {
    fn new(line: &parley::Line<'_, Ink>) -> Self {
        let mut runs = Vec::new();
        let (mut sorted, mut prev_x0) = (true, f32::NEG_INFINITY);
        for (order, item) in line.items().enumerate() {
            count_visit(Visit::StyledRun);
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if is_hidden_size(run.font_size()) { continue; }
            let r = run.text_range();
            let (x0, x1) = (gr.offset(), gr.offset() + gr.advance());
            if x0 < prev_x0 { sorted = false; }
            prev_x0 = x0;
            let fm = run.font_metrics();
            let metrics = RunMetrics {
                baseline: gr.baseline(),
                ascent: fm.ascent,
                underline_offset: fm.underline_offset,
                underline_size: fm.underline_size,
                strike_offset: fm.strikethrough_offset,
                strike_size: fm.strikethrough_size,
            };
            runs.push((StyledRun { order, start: r.start, end: r.end, x0, x1, metrics }, x1));
        }
        Self {
            index: IntervalIndex::new(
                runs,
                sorted,
                |a, b| a.x0.total_cmp(&b.x0).then_with(|| a.order.cmp(&b.order)),
                f32::NEG_INFINITY,
                f32::max,
            ),
        }
    }

    fn best(&mut self, a: usize, b: usize, bx0: f32, bx1: f32) -> Option<RunMetrics> {
        let consider = |best: &mut Option<(f32, usize, RunMetrics)>, r: &StyledRun| {
            let overlap = r.x1.min(bx1) - r.x0.max(bx0);
            if best.is_none_or(|(ov, ord, _)| overlap > ov || (overlap == ov && r.order < ord)) {
                *best = Some((overlap, r.order, r.metrics));
            }
        };
        let mut best = None;
        for (r, _) in self.index.seek(Visit::StyledRun, |max_x1| max_x1 <= bx0) {
            if r.x0 >= bx1 { break; }
            count_visit(Visit::StyledRun);
            if r.end <= a || b <= r.start || r.x1 <= bx0 { continue; }
            consider(&mut best, r);
        }
        if let Some((_, _, m)) = best { return Some(m); }
        for (r, _) in self.index.all() {
            count_visit(Visit::StyledRun);
            if r.end <= a || b <= r.start { continue; }
            consider(&mut best, r);
        }
        best.map(|(_, _, m)| m)
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_styled_box(
    deco: &TextDecoration,
    rm: RunMetrics,
    x0: f32,
    w: f32,
    color: Color,
    scale: f32,
    origin_y: f32,
    byte: u32,
    text_range: (u32, u32),
    line_idx: u32,
    out: &mut Vec<PaintedDeco>,
) {
    let style = deco.decoration_style();
    let custom_h = deco.decoration_thickness().map(|pt| (pt * scale).max(0.5));
    let extra_off = deco.decoration_offset().unwrap_or(0.0) * scale;
    let line = deco.decoration_line();

    let raw_size = match line {
        DecorationLine::Underline | DecorationLine::Overline => rm.underline_size,
        DecorationLine::Strikethrough => rm.strike_size,
    };

    let (h, gap) = match (style, custom_h) {
        (DecorationStyle::Double, Some(ch)) => (ch, ch.max(scale.round()).max(1.0)),
        (DecorationStyle::Double, None) => double_stroke_and_gap(raw_size, scale),
        (_, Some(ch)) => (ch, 0.0),
        (_, None) => {
            let base = if raw_size > 0.0 { raw_size } else { scale };
            (base.max(scale).round().max(1.0), 0.0)
        }
    };
    let geom_h = custom_h.unwrap_or_else(|| (if raw_size > 0.0 { raw_size } else { scale }).max(scale).max(1.0));

    let (quad_h, pattern) = match style {
        DecorationStyle::Solid => (h, None),
        DecorationStyle::Double => (2.0 * h + gap, None),
        DecorationStyle::Dotted => {
            let period = (geom_h * 2.0).max(2.0);
            let phase = (period - geom_h) * 0.5;
            (geom_h, Some(DecoPattern { mode: DecoPattern::DOTTED, thickness: geom_h, period, aux: 0.0, phase }))
        }
        DecorationStyle::Dashed => {
            let dash = (geom_h * 3.0).max(2.0);
            let dash_gap = (geom_h * 2.0).max(1.5);
            let period = dash + dash_gap;
            (h, Some(DecoPattern { mode: DecoPattern::DASHED, thickness: h, period, aux: dash, phase: 0.0 }))
        }
        DecorationStyle::Wavy => {
            let amp = geom_h.max(scale);
            let period = (amp * 6.0).max(4.0);
            let qh = 2.0 * amp + geom_h;
            (qh, Some(DecoPattern { mode: DecoPattern::WAVY, thickness: geom_h, period, aux: amp, phase: 0.0 }))
        }
    };

    let y = match line {
        DecorationLine::Underline => {
            let off = if rm.underline_offset < 0.0 { rm.underline_offset.min(-1.0) } else { -2.0 * scale };
            (origin_y + rm.baseline - off + extra_off).round()
        }
        DecorationLine::Strikethrough => {
            let raw_off = if rm.strike_offset != 0.0 { rm.strike_offset } else { rm.ascent * 0.32 };
            let default_size = if rm.strike_size > 0.0 { rm.strike_size } else { scale };
            if style != DecorationStyle::Double && style != DecorationStyle::Wavy && custom_h.is_none() {
                (origin_y + rm.baseline - raw_off + extra_off).round()
            } else {
                let mid_y = origin_y + rm.baseline - raw_off + default_size * 0.5 + extra_off;
                (mid_y - quad_h * 0.5).round()
            }
        }
        DecorationLine::Overline => {
            let stroke_h = pattern.map_or(h, |p| p.thickness);
            let lift = (quad_h - stroke_h).max(0.0);
            (origin_y + rm.baseline - rm.ascent - lift + extra_off).round()
        }
    };

    let (fs, fe) = text_range;
    if let Some(pat) = pattern {
        out.push(PaintedDeco::with_pattern(Deco { rect: [x0, y, w, quad_h], color, radius: 0.0 }, pat, byte).with_text_range(fs, fe).with_line(line_idx));
    } else {
        out.push(PaintedDeco::new(Deco { rect: [x0, y, w, h], color, radius: 0.0 }, None, byte).with_text_range(fs, fe).with_line(line_idx).as_line());
        if style == DecorationStyle::Double {
            out.push(PaintedDeco::new(Deco { rect: [x0, y + h + gap, w, h], color, radius: 0.0 }, None, byte).with_text_range(fs, fe).with_line(line_idx).as_line());
        }
    }
}

impl TextSystem {
    /// Emits painted geometry for styled [`TextDecoration`] ranges in device px.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn styled_decorations(
        &self,
        layout: &Layout<Ink>,
        spans: &[Span],
        decorations: &[TextDecoration],
        default_color: Color,
        scale: f32,
        origin: [f32; 2],
        out: &mut Vec<PaintedDeco>,
    ) {
        self.styled_decorations_in_lines(layout, 0..layout.len(), spans, decorations, default_color, scale, origin, out);
    }

    /// Like [`Self::styled_decorations`], restricted to visual lines inside `lines`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn styled_decorations_in_lines(
        &self,
        layout: &Layout<Ink>,
        lines: std::ops::Range<usize>,
        spans: &[Span],
        decorations: &[TextDecoration],
        default_color: Color,
        scale: f32,
        origin: [f32; 2],
        out: &mut Vec<PaintedDeco>,
    ) {
        if decorations.is_empty() || lines.is_empty() {
            return;
        }
        let mut span_index: Option<StrikeSpanIndex> = None;
        let mut line_cache: FxHashMap<usize, StyledLine> = FxHashMap::default();
        let multi = decorations.len() > 1;
        let mut box_cache = multi.then(super::super::cursor::RangeBoxCache::default);
        for deco in decorations {
            let (raw_a, raw_b) = (deco.start as usize, deco.end as usize);
            if raw_a >= raw_b {
                continue;
            }
            let (a, b) = snap_range_to_clusters(layout, raw_a, raw_b);
            let color = deco
                .decoration_color()
                .or_else(|| {
                    if multi && spans.len() > 1 {
                        span_index.get_or_insert_with(|| StrikeSpanIndex::new(spans)).color_for(raw_a, raw_b)
                    } else {
                        spans
                            .iter()
                            .find(|sp| (sp.start as usize) <= raw_a && raw_b <= (sp.end as usize) && sp.color.is_some())
                            .and_then(|sp| sp.color)
                    }
                })
                .unwrap_or(default_color);
            if color.a <= 0.0 {
                continue;
            }
            let boxes = match box_cache.as_mut() {
                Some(bc) => bc.range_boxes(layout, 0, a, b),
                None => range_boxes(layout, a, b, false),
            };
            let use_cache = multi || boxes.len() > 1;
            for (bi, &(bb, line_idx)) in boxes.iter().enumerate() {
                if !lines.contains(&line_idx) {
                    continue;
                }
                let w = (bb.x1 - bb.x0) as f32;
                if w <= 0.0 {
                    continue;
                }
                let Some(line) = layout.get(line_idx) else { continue };
                let m = line.metrics();
                let (bx0, bx1) = (bb.x0 as f32, bb.x1 as f32);
                let rm = if use_cache {
                    line_cache
                        .entry(line_idx)
                        .or_insert_with(|| StyledLine::new(&line))
                        .best(a, b, bx0, bx1)
                } else {
                    best_run_metrics(&line, a, b, bx0, bx1)
                }
                .unwrap_or(RunMetrics {
                    baseline: m.baseline,
                    ascent: m.line_height * 0.8,
                    underline_offset: -2.0 * scale,
                    underline_size: 0.0,
                    strike_offset: m.line_height * 0.25,
                    strike_size: 0.0,
                });
                let lr = line.text_range();
                let byte = lr.end.min(raw_b).saturating_sub(1) as u32;
                let multi_frag = (bi > 0 && boxes[bi - 1].1 == line_idx) || (bi + 1 < boxes.len() && boxes[bi + 1].1 == line_idx);
                let text_range = multi_frag
                    .then(|| line_fragment_byte_range(layout, &line, a, b, bx0, bx1))
                    .flatten()
                    .map_or_else(|| { let s = lr.start.max(a).min(b); (s as u32, lr.end.min(b).max(s) as u32) }, |r| (r.start as u32, r.end as u32));
                emit_styled_box(deco, rm, origin[0] + bb.x0 as f32, w, color, scale, origin[1], byte, text_range, line_idx as u32, out);
            }
        }
    }

    /// Emits painted geometry for styled [`TextDecoration`] ranges on a provider-measured
    /// [`CustomTextLayout`] in device px, clamping to `max_lines` (when non-zero) and visible
    /// layout-local device `rows`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn styled_decorations_custom(
        &self,
        custom: &CustomTextLayout,
        max_lines: usize,
        decorations: &[TextDecoration],
        default_color: Color,
        scale: f32,
        origin: [f32; 2],
        rows: std::ops::Range<f32>,
        out: &mut Vec<PaintedDeco>,
    ) {
        if decorations.is_empty() {
            return;
        }
        let cs = custom.scale;
        for deco in decorations {
            let (raw_a, raw_b) = (deco.start as usize, deco.end as usize);
            if raw_a >= raw_b {
                continue;
            }
            let (a, b) = snap_custom_range(custom, raw_a, raw_b);
            let color = deco.decoration_color().unwrap_or(default_color);
            if color.a <= 0.0 {
                continue;
            }
            let boxes = custom.range_boxes_with_lines(a, b);
            for (bi, &(bb, base_px, line_idx)) in boxes.iter().enumerate() {
                if max_lines > 0 && line_idx >= max_lines {
                    continue;
                }
                let w = (bb.x1 - bb.x0) as f32;
                if w <= 0.0 {
                    continue;
                }
                if (bb.y1 as f32) < rows.start || (bb.y0 as f32) > rows.end {
                    continue;
                }
                let Some(line) = custom.measured.lines.get(line_idx) else { continue };
                let line_top_px = finite_or_zero(line.top) * cs;
                let line_h_px = non_neg_finite(line.height) * cs;
                let ascent = if base_px > line_top_px {
                    base_px - line_top_px
                } else {
                    line_h_px * 0.8
                };
                let rm = RunMetrics {
                    baseline: base_px,
                    ascent,
                    underline_offset: -2.0 * scale,
                    underline_size: 0.0,
                    strike_offset: line_h_px * 0.25,
                    strike_size: 0.0,
                };
                let byte = line.bytes.end.min(raw_b).saturating_sub(1) as u32;
                let multi_frag = (bi > 0 && boxes[bi - 1].2 == line_idx) || (bi + 1 < boxes.len() && boxes[bi + 1].2 == line_idx);
                let text_range = if multi_frag {
                    let r = custom_fragment_byte_range(custom, line_idx, a, b, bb.x0 as f32, bb.x1 as f32);
                    (r.start as u32, r.end as u32)
                } else {
                    let s = line.bytes.start.max(a).min(b);
                    (s as u32, line.bytes.end.min(b).max(s) as u32)
                };
                emit_styled_box(
                    deco,
                    rm,
                    origin[0] + bb.x0 as f32,
                    w,
                    color,
                    scale,
                    origin[1],
                    byte,
                    text_range,
                    line_idx as u32,
                    out,
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "styled_tests.rs"]
mod tests;
