//! Emission of styled paint-only [`TextDecoration`] lines (solid, double, dotted, dashed, wavy)
//! with optional thickness and vertical offset across underline, strikethrough, and overline.

use super::super::cursor::range_boxes_into;
use super::{
    Deco, DecoPattern, Decoration, IntervalIndex, PaintedDeco, StrikeSpanIndex, Visit,
    count_visit, custom_fragment_byte_range, double_stroke_and_gap, line_fragment_byte_range,
    snap_custom_range, snap_range_to_clusters,
};
use crate::{BrokenParagraph, LineView, PositionedItem};
use rune_core::HashMap as FxHashMap;
use rune_core::color::Color;

mod scratch;

use crate::{
    CustomTextLayout, DecorationLine, DecorationStyle, Span, TextDecoration, TextSystem,
    is_hidden_size,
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
    font_size: f32,
    ascent: f32,
    underline_size: f32,
    strike_offset: f32,
    strike_size: f32,
}

fn best_run_metrics(line: &LineView<'_>, a: usize, b: usize, bx0: f32, bx1: f32) -> Option<RunMetrics> {
    let mut best: Option<(f32, RunMetrics)> = None;
    for item in line.items() {
        count_visit(Visit::StyledRun);
        let PositionedItem::GlyphRun(gr) = item else { continue };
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
                    font_size: run.font_size(),
                    ascent: fm.ascent,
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
    fn new(line: &LineView<'_>, mut runs: Vec<(StyledRun, f32)>) -> Self {
        runs.clear();
        let (mut sorted, mut prev_x0) = (true, f32::NEG_INFINITY);
        for (order, item) in line.items().enumerate() {
            count_visit(Visit::StyledRun);
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if is_hidden_size(run.font_size()) { continue; }
            let r = run.text_range();
            let (x0, x1) = (gr.offset(), gr.offset() + gr.advance());
            if x0 < prev_x0 { sorted = false; }
            prev_x0 = x0;
            let fm = run.font_metrics();
            let metrics = RunMetrics {
                baseline: gr.baseline(),
                font_size: run.font_size(),
                ascent: fm.ascent,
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

#[derive(Default)]
struct StyledLineCache {
    lines: FxHashMap<usize, StyledLine>,
    free_runs: Vec<Vec<(StyledRun, f32)>>,
}

impl StyledLineCache {
    fn best(
        &mut self,
        line_idx: usize,
        line: &LineView<'_>,
        a: usize,
        b: usize,
        bx0: f32,
        bx1: f32,
    ) -> Option<RunMetrics> {
        let free = &mut self.free_runs;
        self.lines
            .entry(line_idx)
            .or_insert_with(|| StyledLine::new(line, free.pop().unwrap_or_default()))
            .best(a, b, bx0, bx1)
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_styled_box(
    deco: &TextDecoration,
    rm: RunMetrics,
    skip_line: Option<&LineView<'_>>,
    x0: f32,
    w: f32,
    color: Color,
    scale: f32,
    origin: [f32; 2],
    byte: u32,
    text_range: (u32, u32),
    line_idx: u32,
    out: &mut Vec<PaintedDeco>,
) {
    let style = deco.decoration_style();
    let custom_h = deco.decoration_thickness().map(|pt| (pt * scale).max(0.5));
    let extra_off = deco.decoration_offset().unwrap_or(0.0) * scale;
    let line = deco.decoration_line();
    let origin_y = origin[1];

    let (h, gap, geom_h, ul_off) = if line == DecorationLine::Underline {
        let (off, uh) = super::super::underline::underline_metrics(
            rm.font_size,
            scale,
            deco.decoration_thickness(),
            deco.decoration_offset(),
        );
        let eff_size = if rm.font_size.is_finite() && rm.font_size > 0.0 {
            rm.font_size
        } else {
            10.0 * scale.max(1.0)
        };
        let gh = custom_h.unwrap_or_else(|| super::super::underline::auto_underline_thickness_raw(eff_size));
        let g = if style == DecorationStyle::Double { uh.max(scale.round()).max(1.0) } else { 0.0 };
        (uh, g, gh, off)
    } else {
        let raw_size = match line {
            DecorationLine::Overline | DecorationLine::Underline => rm.underline_size,
            DecorationLine::Strikethrough => rm.strike_size,
        };
        let (lh, g) = match (style, custom_h) {
            (DecorationStyle::Double, Some(ch)) => (ch, ch.max(scale.round()).max(1.0)),
            (DecorationStyle::Double, None) => double_stroke_and_gap(raw_size, scale),
            (_, Some(ch)) => (ch, 0.0),
            (_, None) => {
                let base = if raw_size > 0.0 { raw_size } else { scale };
                (base.max(scale).round().max(1.0), 0.0)
            }
        };
        let gh = custom_h.unwrap_or_else(|| (if raw_size > 0.0 { raw_size } else { scale }).max(scale).max(1.0));
        (lh, g, gh, 0.0)
    };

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
        DecorationLine::Underline => (origin_y + rm.baseline + ul_off).round(),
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
    let x1 = x0 + w;
    let skip_view = skip_line.filter(|_| deco.skips_ink());
    if let Some(pat) = pattern {
        let mut emit = |sx0: f32, sx1: f32| {
            let sw = if sx0 == x0 && sx1 == x1 { w } else { sx1 - sx0 };
            let mut seg_pat = pat;
            if sx0 != x0 && pat.period > 0.0 {
                seg_pat.phase = (pat.phase + (sx0 - x0)).rem_euclid(pat.period);
            }
            out.push(PaintedDeco::with_pattern(Deco { rect: [sx0, y, sw, quad_h], color, radius: 0.0 }, seg_pat, byte).with_text_range(fs, fe).with_line(line_idx));
        };
        if let Some(lv) = skip_view {
            super::skip_ink::for_each_skip_ink_segment(lv, origin, x0, x1, y, quad_h, pat.thickness, scale, emit);
        } else {
            emit(x0, x1);
        }
    } else {
        let mut push_row = |ry: f32| {
            let mut emit = |sx0: f32, sx1: f32| {
                let sw = if sx0 == x0 && sx1 == x1 { w } else { sx1 - sx0 };
                out.push(PaintedDeco::new(Deco { rect: [sx0, ry, sw, h], color, radius: 0.0 }, None, byte).with_text_range(fs, fe).with_line(line_idx).as_line());
            };
            if let Some(lv) = skip_view {
                super::skip_ink::for_each_skip_ink_segment(lv, origin, x0, x1, ry, h, h, scale, emit);
            } else {
                emit(x0, x1);
            }
        };
        push_row(y);
        if style == DecorationStyle::Double {
            push_row(y + h + gap);
        }
    }
}

#[inline]
fn visible_byte_span(layout: &BrokenParagraph, lo: usize, hi: usize) -> Option<(usize, usize)> {
    let byte_lo = (lo..hi).find_map(|i| {
        let lr = layout.get(i)?.text_range();
        if lr.start <= lr.end { Some(lr.start) } else { None }
    })?;
    let byte_hi = (lo..hi).rev().find_map(|i| {
        let lr = layout.get(i)?.text_range();
        if lr.start <= lr.end { Some(lr.end) } else { None }
    }).unwrap_or(byte_lo);
    Some((byte_lo, byte_hi))
}

/// Expands `vis_lo..vis_hi` so any non-empty raw range rejected by
/// `raw_b <= raw_lo || raw_a >= raw_hi` still misses `vis_lo..vis_hi` after
/// [`snap_range_to_clusters`] (including cluster gaps and `cluster_at_byte`'s EOF clamp).
fn snapped_cull_window(layout: &BrokenParagraph, vis_lo: usize, vis_hi: usize) -> (usize, usize) {
    let shaped = &layout.shaped;
    let n = shaped.clusters.len();
    if n == 0 { return (vis_lo, vis_hi); }
    let raw_lo = if vis_lo == 0 { 0 } else {
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if shaped.cluster_byte_range(mid).end <= vis_lo { lo = mid + 1; } else { hi = mid; }
        }
        if lo == 0 { 0 } else if lo == n { vis_lo } else { shaped.cluster_byte_range(lo - 1).end }
    };
    let raw_hi = if shaped.cluster_byte_range(n - 1).start < vis_hi {
        usize::MAX
    } else {
        layout.cluster_at_byte(vis_hi).map_or(vis_hi, |c| {
            let r = c.text_range();
            if r.start < vis_hi { r.end.max(vis_hi) } else { vis_hi }
        })
    };
    (raw_lo, raw_hi)
}

impl TextSystem {
    /// Emits painted geometry for styled [`TextDecoration`] ranges in device px.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn styled_decorations(
        &self,
        layout: &BrokenParagraph,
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
        layout: &BrokenParagraph,
        lines: std::ops::Range<usize>,
        spans: &[Span],
        decorations: &[TextDecoration],
        default_color: Color,
        scale: f32,
        origin: [f32; 2],
        out: &mut Vec<PaintedDeco>,
    ) {
        let line_count = layout.len();
        let vis = lines.start.min(line_count)..lines.end.min(line_count);
        if decorations.is_empty() || vis.is_empty() {
            return;
        }
        let vis_bytes = if vis.start > 0 || vis.end < line_count {
            let Some((lo, hi)) = visible_byte_span(layout, vis.start, vis.end) else {
                return;
            };
            Some(snapped_cull_window(layout, lo, hi))
        } else {
            None
        };
        let multi = decorations.len() > 1;
        scratch::with_styled_scratch(|scratch| {
            let mut span_index: Option<StrikeSpanIndex> = None;
            let mut ul_bounds: FxHashMap<usize, super::super::underline::UnderlineBounds> = FxHashMap::default();
            for deco in decorations {
                let (raw_a, raw_b) = (deco.start as usize, deco.end as usize);
                if raw_a >= raw_b {
                    continue;
                }
                if let Some((vis_lo, vis_hi)) = vis_bytes
                    && (raw_b <= vis_lo || raw_a >= vis_hi)
                {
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
                if multi {
                    scratch.boxes.range_boxes_into(layout, 0, a, b, &mut scratch.rects);
                } else {
                    range_boxes_into(layout, a, b, false, &mut scratch.rects, &mut scratch.intervals);
                }
                let use_cache = multi || scratch.rects.len() > 1;
                for (bi, &(bb, line_idx)) in scratch.rects.iter().enumerate() {
                    if !vis.contains(&line_idx) {
                        continue;
                    }
                    let w = bb.x1 - bb.x0;
                    if w <= 0.0 {
                        continue;
                    }
                    let Some(line) = layout.get(line_idx) else { continue };
                    let (bx0, bx1) = if deco.decoration_line() == DecorationLine::Underline {
                        let Some(t) = super::super::underline::trim_wrapped_cached(&mut ul_bounds, line_idx, &line, bb.x0, bb.x1) else { continue };
                        t
                    } else {
                        (bb.x0, bb.x1)
                    };
                    let w = bx1 - bx0;
                    let m = line.metrics();
                    let rm = if use_cache {
                        scratch.lines.best(line_idx, &line, a, b, bx0, bx1)
                    } else {
                        best_run_metrics(&line, a, b, bx0, bx1)
                    }
                    .unwrap_or(RunMetrics {
                        baseline: m.baseline,
                        font_size: 0.0,
                        ascent: m.line_height * 0.8,
                        underline_size: 0.0,
                        strike_offset: m.line_height * 0.25,
                        strike_size: 0.0,
                    });
                    let lr = line.text_range();
                    let byte = lr.end.min(raw_b).saturating_sub(1) as u32;
                    let multi_frag = (bi > 0 && scratch.rects[bi - 1].1 == line_idx) || (bi + 1 < scratch.rects.len() && scratch.rects[bi + 1].1 == line_idx);
                    let text_range = multi_frag
                        .then(|| line_fragment_byte_range(layout, &line, a, b, bb.x0, bb.x1))
                        .flatten()
                        .map_or_else(|| { let s = lr.start.max(a).min(b); (s as u32, lr.end.min(b).max(s) as u32) }, |r| (r.start as u32, r.end as u32));
                    let line_origin = if self.calibrate_baseline { [origin[0], origin[1] + crate::atlas::baseline_cal::line_shift(&line)] } else { origin };
                    emit_styled_box(deco, rm, Some(&line), origin[0] + bx0, w, color, scale, line_origin, byte, text_range, line_idx as u32, out);
                }
            }
        });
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
        scratch::with_styled_scratch(|scratch| {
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
                custom.range_boxes_with_lines_into(a, b, &mut scratch.custom_boxes, &mut scratch.custom_intervals);
                let boxes = &scratch.custom_boxes;
                for (bi, &(bb, base_px, line_idx)) in boxes.iter().enumerate() {
                    if max_lines > 0 && line_idx >= max_lines {
                        continue;
                    }
                    let w = bb.x1 - bb.x0;
                    if w <= 0.0 {
                        continue;
                    }
                    if (bb.y1) < rows.start || (bb.y0) > rows.end {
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
                        font_size: 0.0,
                        ascent,
                        underline_size: 0.0,
                        strike_offset: line_h_px * 0.25,
                        strike_size: 0.0,
                    };
                    let byte = line.bytes.end.min(raw_b).saturating_sub(1) as u32;
                    let multi_frag = (bi > 0 && boxes[bi - 1].2 == line_idx) || (bi + 1 < boxes.len() && boxes[bi + 1].2 == line_idx);
                    let text_range = if multi_frag {
                        let r = custom_fragment_byte_range(custom, line_idx, a, b, bb.x0, bb.x1);
                        (r.start as u32, r.end as u32)
                    } else {
                        let s = line.bytes.start.max(a).min(b);
                        (s as u32, line.bytes.end.min(b).max(s) as u32)
                    };
                    emit_styled_box(
                        deco,
                        rm,
                        None,
                        origin[0] + bb.x0,
                        w,
                        color,
                        scale,
                        origin,
                        byte,
                        text_range,
                        line_idx as u32,
                        out,
                    );
                }
            }
        });
    }
}

#[cfg(test)]
#[path = "styled_tests.rs"]
mod tests;

#[cfg(test)]
mod cull_tests {
    use super::*;
    use crate::PaintedDecoKind;
    use crate::layout::cursor::{take_range_box_cluster_visits, take_range_box_line_visits};
    use crate::layout::decorations::take_styled_run_visits;
    use rune_core::tok::TextStyle;

    #[derive(Debug, PartialEq, Eq)]
    struct DecoBits {
        rect: [u32; 4],
        color: [u32; 4],
        radius: u32,
        pattern: Option<[u32; 5]>,
        byte: u32,
        start_byte: u32,
        end_byte: u32,
        line_index: u32,
        kind: PaintedDecoKind,
    }

    fn deco_bits(d: &PaintedDeco) -> DecoBits {
        DecoBits {
            rect: d.rect.map(f32::to_bits),
            color: [d.color.r.to_bits(), d.color.g.to_bits(), d.color.b.to_bits(), d.color.a.to_bits()],
            radius: d.radius.to_bits(),
            pattern: d.pattern.map(|p| {
                [p.mode.to_bits(), p.thickness.to_bits(), p.period.to_bits(), p.aux.to_bits(), p.phase.to_bits()]
            }),
            byte: d.byte,
            start_byte: d.start_byte,
            end_byte: d.end_byte,
            line_index: d.line_index,
            kind: d.kind,
        }
    }

    #[test]
    fn styled_in_lines_matches_full_and_culls_offscreen() {
        let mut ts = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0).lh(22.0);
        let scale = 2.0;
        let origin = [6.0, 12.0];
        let red = Color { r: 0.95, g: 0.18, b: 0.18, a: 1.0 };
        let blue = Color { r: 0.2, g: 0.45, b: 0.95, a: 1.0 };
        let green = Color { r: 0.18, g: 0.8, b: 0.35, a: 1.0 };
        let src = "first tok0 alpha\nsecond tok1 beta\n\u{00e9} مرحبا بالعالم e\u{0301} gamma\nfourth tok3 delta\nfifth tok4 omega";
        let find = |needle: &str| {
            let a = src.find(needle).unwrap();
            (a, a + needle.len())
        };
        let (t0, t1, t3, t4) = (find("tok0"), find("tok1"), find("tok3"), find("tok4"));
        let e2 = src.find('\u{00e9}').unwrap();
        let ec = src.find("e\u{0301}").unwrap();
        let l1 = src.find("second").unwrap();
        let bidi_end = src.find("مرحبا").unwrap() + "مرحبا".len();
        let l3_end = src.find("delta").unwrap() + "delta".len();
        let spans = [Span::new(0, t1.1).color(blue), Span::new(t3.0, t3.1).color(green)];
        let layout = ts.layout_rich(src, &spans, style, scale, None);
        let n = layout.len();
        assert_eq!(n, 5);
        // Unsorted, overlapping, straddling, BiDi-splitting, mid-cluster, and past-EOF ranges.
        let decos = [
            TextDecoration::underline(t4.0..t4.1).wavy().color(red),
            TextDecoration::underline(t0.0..t0.1).double().color(blue),
            TextDecoration::underline(t1.0..t1.1),
            TextDecoration::strikethrough(t0.0..t4.1).dashed().color(green),
            TextDecoration::overline(l1..l3_end).dotted().color(red),
            TextDecoration::underline(e2..bidi_end).color(blue),
            TextDecoration::underline(e2..e2 + 1).color(red),
            TextDecoration::underline(e2 - 1..e2 + 1).color(green),
            TextDecoration::underline(e2 + 1..e2 + 2).color(blue),
            TextDecoration::underline(ec..ec + 1).color(red),
            TextDecoration::underline(t3.0..t3.1).color(Color::TRANSPARENT),
            TextDecoration::underline(t1.0..t1.0).color(red),
            TextDecoration::underline(t1.1..t1.0).color(red),
            TextDecoration::underline(src.len()..src.len() + 4).color(green),
            TextDecoration::underline(t3.0..t3.1),
        ];
        let mut full = Vec::new();
        ts.styled_decorations(&layout, &spans, &decos, Color::WHITE, scale, origin, &mut full);
        assert!(!full.is_empty());
        for lo in 0..=n {
            for hi in lo..=(n + 2) {
                let mut got = Vec::new();
                ts.styled_decorations_in_lines(&layout, lo..hi, &spans, &decos, Color::WHITE, scale, origin, &mut got);
                let got_bits: Vec<DecoBits> = got.iter().map(deco_bits).collect();
                let want_bits: Vec<DecoBits> = full
                    .iter()
                    .filter(|d| (d.line_index as usize) >= lo && (d.line_index as usize) < hi)
                    .map(deco_bits)
                    .collect();
                assert_eq!(got_bits, want_bits, "lines {lo}..{hi}");
            }
        }
        // Empty, reversed, out-of-bounds, and all-offscreen queries touch zero range-box or styled runs.
        let offscreen = [TextDecoration::underline(t0.0..t0.1), TextDecoration::underline(t4.0..t4.1)];
        let rev_hi = n - 1;
        for (slice, range) in [
            (&decos[..], 2..2),
            (&decos[..], rev_hi..1),
            (&decos[..], n..(n + 3)),
            (&offscreen[..], 2..3),
            (&offscreen[..1], 4..5),
            (&offscreen[1..], 0..1),
        ] {
            take_range_box_line_visits();
            take_range_box_cluster_visits();
            take_styled_run_visits();
            let mut out = Vec::new();
            ts.styled_decorations_in_lines(&layout, range.clone(), &spans, slice, Color::WHITE, scale, origin, &mut out);
            assert!(out.is_empty(), "expected empty for {range:?}");
            assert_eq!(take_range_box_line_visits(), 0, "{range:?}");
            assert_eq!(take_range_box_cluster_visits(), 0, "{range:?}");
            assert_eq!(take_styled_run_visits(), 0, "{range:?}");
        }
        // Single visible decoration exercises the uncached `range_boxes_into` path.
        let mut single_full = Vec::new();
        ts.styled_decorations(&layout, &spans, std::slice::from_ref(&decos[2]), Color::WHITE, scale, origin, &mut single_full);
        let mut single_sub = Vec::new();
        ts.styled_decorations_in_lines(&layout, 1..2, &spans, std::slice::from_ref(&decos[2]), Color::WHITE, scale, origin, &mut single_sub);
        assert!(!single_sub.is_empty());
        let sf: Vec<DecoBits> = single_full.iter().map(deco_bits).collect();
        let ss: Vec<DecoBits> = single_sub.iter().map(deco_bits).collect();
        assert_eq!(ss, sf);
    }
}
