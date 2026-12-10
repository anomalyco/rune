//! Rects drawn under or over text: span backgrounds, underlines, strikethroughs, highlights
//! and link rings.

use crate::*;
use rune_core::HashMap as FxHashMap;

/// The corner radius in points of a span's rounded background unless its text element sets
/// another (`El::span_radius`).
pub const SPAN_RADIUS: f32 = 4.0;

/// A rect drawn under or over text: span backgrounds and underlines (device px).
#[derive(Clone, Copy, Debug)]
pub struct Deco {
    pub rect: [f32; 4],
    pub color: Color,
    pub radius: f32,
}

mod styled;

/// Analytic pattern encoded onto `KIND_DASHED` (`uv.w > 0.5`) for 1-quad styled text decorations.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecoPattern {
    /// Shader mode: [`Self::DOTTED`], [`Self::DASHED`], or [`Self::WAVY`].
    pub mode: f32,
    /// Stroke thickness in device px (`params.x`).
    pub thickness: f32,
    /// Repeating horizontal period in device px (`uv.x`).
    pub period: f32,
    /// Mode parameter in device px (`uv.y`): `0.0` dotted, dash length dashed, amplitude wavy.
    pub aux: f32,
    /// Horizontal phase offset in device px (`uv.z`).
    pub phase: f32,
}

impl DecoPattern {
    pub const DOTTED: f32 = 1.0;
    pub const DASHED: f32 = 2.0;
    pub const WAVY: f32 = 3.0;
}

/// Internal paint metadata: keep the public `Deco` literal unchanged.
#[doc(hidden)]
pub struct PaintedDeco {
    pub deco: Deco,
    pub ring: Option<(Color, f32)>,
    /// Optional per-corner radii `[tl, tr, br, bl]` in device px (takes precedence over `deco.radius`).
    pub corners: Option<[f32; 4]>,
    /// Optional analytic 1-quad line pattern (dotted/dashed/wavy) in device px.
    pub pattern: Option<DecoPattern>,
    pub byte: u32,
}

impl PaintedDeco {
    #[doc(hidden)]
    pub fn with_corners(deco: Deco, ring: Option<(Color, f32)>, corners: [f32; 4], byte: u32) -> Self {
        Self { deco, ring, corners: Some(corners), pattern: None, byte }
    }

    #[doc(hidden)]
    pub fn with_pattern(deco: Deco, pattern: DecoPattern, byte: u32) -> Self {
        Self { deco, ring: None, corners: None, pattern: Some(pattern), byte }
    }
}

impl std::ops::Deref for PaintedDeco {
    type Target = Deco;
    fn deref(&self) -> &Deco { &self.deco }
}
impl std::ops::DerefMut for PaintedDeco {
    fn deref_mut(&mut self) -> &mut Deco { &mut self.deco }
}

pub(crate) trait Decoration {
    fn new(deco: Deco, ring: Option<(Color, f32)>, byte: u32) -> Self;
    fn paint(&mut self) -> (&mut Deco, Option<(Color, f32)>);
    fn extend_to(&mut self, _byte: u32) {}
}
impl Decoration for Deco {
    fn new(deco: Deco, _: Option<(Color, f32)>, _: u32) -> Self { deco }
    fn paint(&mut self) -> (&mut Deco, Option<(Color, f32)>) { (self, None) }
}
impl Decoration for PaintedDeco {
    fn new(deco: Deco, ring: Option<(Color, f32)>, byte: u32) -> Self { Self { deco, ring, corners: None, pattern: None, byte } }
    fn paint(&mut self) -> (&mut Deco, Option<(Color, f32)>) { (&mut self.deco, self.ring) }
    fn extend_to(&mut self, byte: u32) { self.byte = self.byte.max(byte); }
}

impl TextSystem {
    /// Backgrounds and underlines for `spans` (device px, layout top-left at `origin`). Touching
    /// runs with the same background merge into one rect rounded by [`SPAN_RADIUS`].
    pub fn decorations(&self, layout: &Layout<Ink>, spans: &[Span], scale: f32, origin: [f32; 2], out: &mut Vec<Deco>) {
        self.decorations_into(layout, 0..layout.len(), spans, &[], SPAN_RADIUS, scale, origin, out);
    }

    /// [`Self::decorations`] with backgrounds rounded by `radius` points, plus inset border
    /// `rings` (`(start_byte, end_byte, color, width_pt)`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn decorations_with_rings(
        &self,
        layout: &Layout<Ink>,
        spans: &[Span],
        rings: &[(u32, u32, Color, f32)],
        radius: f32,
        scale: f32,
        origin: [f32; 2],
        out: &mut Vec<PaintedDeco>,
    ) {
        self.decorations_into(layout, 0..layout.len(), spans, rings, radius, scale, origin, out);
    }

    /// Like [`Self::decorations_with_rings`], restricted to visual lines inside `lines`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn decorations_with_rings_in_lines(
        &self,
        layout: &Layout<Ink>,
        lines: std::ops::Range<usize>,
        spans: &[Span],
        rings: &[(u32, u32, Color, f32)],
        radius: f32,
        scale: f32,
        origin: [f32; 2],
        out: &mut Vec<PaintedDeco>,
    ) {
        self.decorations_into(layout, lines, spans, rings, radius, scale, origin, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn decorations_into<D: Decoration>(
        &self, layout: &Layout<Ink>, lines: std::ops::Range<usize>, spans: &[Span], rings: &[(u32, u32, Color, f32)],
        radius: f32, scale: f32, origin: [f32; 2], out: &mut Vec<D>,
    ) {
        if lines.is_empty() || spans.iter().all(|s| s.bg.is_none() && s.underline.is_none()) {
            return;
        }
        let layout_spans: Vec<&Span> = super::span::layout_spans(spans).collect();
        let mut ring_lookup = RingLookup::new(rings);
        let radius = radius * scale;
        let mut last_bg: Option<(usize, f32)> = None;
        for li in lines.start..lines.end.min(layout.len()) {
            let Some(line) = layout.get(li) else { continue };
            let mut line_end = None;
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let ink = gr.style().brush.0 & !crate::raster::synthetic_bold::SYNTHETIC_BOLD;
                if ink == 0 {
                    continue;
                }
                let Some(&s) = layout_spans.get(ink as usize - 1) else { continue };
                let x0 = origin[0] + gr.offset();
                let w = gr.advance();
                let run_base = gr.baseline();
                if let Some(bg) = s.bg {
                    let ring = ring_lookup.get(ink, s.start, s.end, scale);
                    let pad = s.bg_pad * scale;
                    // Inline code's box is its font's content area, as a browser paints an inline
                    // element's background: ascent over the baseline and descent under it, each
                    // rounded to device px. Other spans balance on the cap height. Whole device pixels.
                    let fm = gr.run().font_metrics();
                    let cap = fm.cap_height.unwrap_or(gr.run().font_size() * 0.7);
                    let base = origin[1] + run_base;
                    let (top, bot) = if s.mono {
                        (base.round() - fm.ascent.round(), base.round() + fm.descent.round())
                    } else {
                        ((base - cap * 1.35).round(), (base + cap * 0.55).round())
                    };
                    let (l, r) = ((x0 - pad).round(), (x0 + w + pad).round());
                    let rect = [l, top, r - l, bot - top];
                    // Touching runs with the same background, ring and baseline on one line (a span
                    // split by style, or inline code and its padding spaces in the body font) share
                    // one rect, as tall as its widest run, so a thin run in another font doesn't
                    // poke out as a sliver.
                    let byte = (gr.run().text_range().end as u32).min(s.end).saturating_sub(1);
                    let merge_idx = last_bg.and_then(|(i, last_base)| {
                        let (d, old_ring) = out[i].paint();
                        ((last_base - run_base).abs() < 0.5
                            && d.color == bg && old_ring == ring
                            && (d.radius - radius).abs() < 1e-3
                            && d.rect[1] < bot
                            && top < d.rect[1] + d.rect[3]
                            && (d.rect[0] + d.rect[2] - rect[0] - 2.0 * pad).abs() < 1.5)
                            .then_some(i)
                    });
                    if let Some(prev_idx) = merge_idx {
                        let painted = &mut out[prev_idx];
                        let (d, _) = painted.paint();
                        if rect[2] > d.rect[2] {
                            (d.rect[1], d.rect[3]) = (rect[1], rect[3]);
                        }
                        d.rect[2] = rect[0] + rect[2] - d.rect[0];
                        painted.extend_to(byte);
                    } else {
                        last_bg = Some((out.len(), run_base));
                        out.push(D::new(Deco { rect, color: bg, radius }, ring, byte));
                    }
                }
                if let Some(uc) = s.underline.filter(|c| c.a > 0.0) {
                    let y = (origin[1] + run_base + 2.0 * scale).round();
                    let end = *line_end.get_or_insert_with(|| super::underline::line_end(&line));
                    let (l, r) = super::underline::underline_edges_with_end(end, origin[0], gr.offset(), gr.offset() + w);
                    let byte = (gr.run().text_range().end as u32).min(s.end).saturating_sub(1);
                    out.push(D::new(Deco { rect: [l, y, r - l, scale.max(1.0)], color: uc, radius: 0.0 }, None, byte));
                }
            }
        }
    }

    /// Strikethrough lines for `strikes` (`(start_byte, end_byte, color)`) in device px.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn strike_decorations(
        &self, layout: &Layout<Ink>, spans: &[Span], strikes: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, 0..layout.len(), spans, strikes, default_color, scale, origin, LineDecoKind::Strike, out);
    }

    /// Like [`Self::strike_decorations`], restricted to visual lines inside `lines`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn strike_decorations_in_lines(
        &self, layout: &Layout<Ink>, lines: std::ops::Range<usize>, spans: &[Span], strikes: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, lines, spans, strikes, default_color, scale, origin, LineDecoKind::Strike, out);
    }

    /// Double strikethrough pairs for `strikes` (`(start_byte, end_byte, color)`) in device px,
    /// centered around the font's strikethrough midpoint on whole device pixels.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn double_strike_decorations(
        &self, layout: &Layout<Ink>, spans: &[Span], strikes: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, 0..layout.len(), spans, strikes, default_color, scale, origin, LineDecoKind::DoubleStrike, out);
    }

    /// Like [`Self::double_strike_decorations`], restricted to visual lines inside `lines`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn double_strike_decorations_in_lines(
        &self, layout: &Layout<Ink>, lines: std::ops::Range<usize>, spans: &[Span], strikes: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, lines, spans, strikes, default_color, scale, origin, LineDecoKind::DoubleStrike, out);
    }

    /// Double underline pairs for `underlines` (`(start_byte, end_byte, color)`) in device px,
    /// starting at the font's underline offset below the baseline on whole device pixels.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn double_underline_decorations(
        &self, layout: &Layout<Ink>, spans: &[Span], underlines: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, 0..layout.len(), spans, underlines, default_color, scale, origin, LineDecoKind::DoubleUnderline, out);
    }

    /// Like [`Self::double_underline_decorations`], restricted to visual lines inside `lines`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn double_underline_decorations_in_lines(
        &self, layout: &Layout<Ink>, lines: std::ops::Range<usize>, spans: &[Span], underlines: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, lines, spans, underlines, default_color, scale, origin, LineDecoKind::DoubleUnderline, out);
    }

    /// Overline lines for `overlines` (`(start_byte, end_byte, color)`) in device px, drawn along
    /// the em-box top (`baseline - ascent`) with underline thickness (CSS Text Decoration Level 3
    /// / Blink `TextDecorationInfo`, ANSI SGR 53/55).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn overline_decorations(
        &self, layout: &Layout<Ink>, spans: &[Span], overlines: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, 0..layout.len(), spans, overlines, default_color, scale, origin, LineDecoKind::Overline, out);
    }

    /// Like [`Self::overline_decorations`], restricted to visual lines inside `lines`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn overline_decorations_in_lines(
        &self, layout: &Layout<Ink>, lines: std::ops::Range<usize>, spans: &[Span], overlines: &[(u32, u32, Option<Color>)],
        default_color: Color, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.line_decorations(layout, lines, spans, overlines, default_color, scale, origin, LineDecoKind::Overline, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn line_decorations(
        &self,
        layout: &Layout<Ink>,
        lines: std::ops::Range<usize>,
        spans: &[Span],
        ranges: &[(u32, u32, Option<Color>)],
        default_color: Color,
        scale: f32,
        origin: [f32; 2],
        kind: LineDecoKind,
        out: &mut Vec<PaintedDeco>,
    ) {
        if ranges.is_empty() || lines.is_empty() {
            return;
        }
        let mut span_index: Option<StrikeSpanIndex> = None;
        let mut line_cache: FxHashMap<usize, StrikeLine> = FxHashMap::default();
        let multi = ranges.len() > 1;
        for &(s_start, s_end, sc) in ranges {
            let (a, b) = (s_start as usize, s_end as usize);
            if a >= b {
                continue;
            }
            let span_color = sc.or_else(|| {
                if multi && spans.len() > 1 {
                    span_index.get_or_insert_with(|| StrikeSpanIndex::new(spans)).color_for(a, b)
                } else {
                    spans
                        .iter()
                        .find(|sp| {
                            count_visit(Visit::StrikeSpan);
                            (sp.start as usize) <= a && b <= (sp.end as usize) && sp.color.is_some()
                        })
                        .and_then(|sp| sp.color)
                }
            });
            let color = span_color.unwrap_or(default_color);
            let boxes = range_boxes(layout, a, b, false);
            let use_cache = multi || boxes.len() > 1;
            for (bb, line_idx) in boxes {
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
                let best = if use_cache {
                    line_cache
                        .entry(line_idx)
                        .or_insert_with(|| StrikeLine::new(&line, scale, kind))
                        .best(a, b, bx0, bx1)
                } else {
                    scan_line_deco(&line, a, b, bx0, bx1, scale, kind)
                };
                let fallback = match kind {
                    LineDecoKind::Strike => (m.line_height * 0.25, scale.round().max(1.0), 0.0),
                    LineDecoKind::Overline => (m.line_height * 0.8, scale.round().max(1.0), 0.0),
                    LineDecoKind::DoubleUnderline => {
                        let (h, gap) = double_stroke_and_gap(0.0, scale);
                        (-2.0 * scale, h, gap)
                    }
                    LineDecoKind::DoubleStrike => {
                        let (h, gap) = double_stroke_and_gap(0.0, scale);
                        let top_off = m.line_height * 0.25 - scale * 0.5 + (2.0 * h + gap) * 0.5;
                        (top_off, h, gap)
                    }
                };
                let (base, (off, h, gap)) = best.unwrap_or((m.baseline, fallback));
                let x0 = origin[0] + bb.x0 as f32;
                let y = (origin[1] + base - off).round();
                let byte = line.text_range().end.min(b).saturating_sub(1) as u32;
                out.push(PaintedDeco::new(Deco { rect: [x0, y, w, h], color, radius: 0.0 }, None, byte));
                if gap > 0.0 {
                    out.push(PaintedDeco::new(Deco { rect: [x0, y + h + gap, w, h], color, radius: 0.0 }, None, byte));
                }
            }
        }
    }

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
                    push_highlight_boxes(l, 0, cache.as_mut(), boxes, a..b, origin, pad, vpad, radius, h.bg, ring, byte, None, out);
                }
                TextFlow::Columns(cl) => {
                    let all_boxes = range_boxes(&cl.layout, a, b, false);
                    for (ci, col) in cl.columns.iter().enumerate() {
                        if col.height < rows.start || 0.0 > rows.end {
                            continue;
                        }
                        let col_boxes: Vec<_> = all_boxes
                            .iter()
                            .copied()
                            .filter(|&(_, li)| col.lines.contains(&li))
                            .collect();
                        if col_boxes.is_empty() {
                            continue;
                        }
                        push_highlight_boxes(
                            &cl.layout,
                            ci,
                            cache.as_mut(),
                            col_boxes,
                            a..b,
                            [origin[0] + col.x, origin[1] + col.y_offset],
                            pad,
                            vpad,
                            radius,
                            h.bg,
                            ring,
                            byte,
                            None,
                            out,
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
                        push_highlight_boxes(p.layout, p.index, cache.as_mut(), boxes, sa..sb, [origin[0], origin[1] + p.y], pad, vpad, radius, h.bg, ring, byte, Some(pl.blank_box), out);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_highlight_boxes(
    layout: &Layout<Ink>,
    para_idx: usize,
    mut cache: Option<&mut HighlightLineCache>,
    boxes: Vec<(parley::BoundingBox, usize)>,
    range: std::ops::Range<usize>,
    origin: [f32; 2],
    pad: f32,
    vpad: f32,
    radius: f32,
    color: Color,
    ring: Option<(Color, f32)>,
    byte: u32,
    blank: Option<[f32; 3]>,
    out: &mut Vec<PaintedDeco>,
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
        if let Some(l) = layout.get(line_idx) {
            let bx = (bb.x0 as f32, bb.x1 as f32);
            let span_y = if let Some((_, m)) = last_line_metrics.filter(|&(li, _)| li == line_idx) {
                m
            } else {
                let (m, has_shift) = match cache.as_deref_mut() {
                    Some(c) => c.metrics(layout, &l, para_idx, line_idx, range.clone(), bx),
                    None => scan_highlight_line(layout, &l, range.clone(), bx),
                };
                if !has_shift {
                    last_line_metrics = Some((line_idx, m));
                }
                m
            };
            if let Some((y0, y1)) = span_y {
                top = (origin[1] + y0 - vpad).round();
                bot = (origin[1] + y1 + vpad).round();
            } else if let Some(b) = blank {
                let bbase = origin[1] + b[0];
                top = (bbase - b[1] - vpad).round();
                bot = (bbase + b[2] + vpad).round();
            }
        } else if let Some(b) = blank {
            let bbase = origin[1] + b[0];
            top = (bbase - b[1] - vpad).round();
            bot = (bbase + b[2] + vpad).round();
        }
        let rect = [x0 - pad, top, w + 2.0 * pad, (bot - top).max(0.0)];
        let merge = last.filter(|&(li, _)| li == line_idx).is_some_and(|(_, idx)| {
            let (d, _) = out[idx].paint();
            (d.rect[0] + d.rect[2] - rect[0] - 2.0 * pad).abs() < 1.0
        });
        if merge {
            let (d, _) = out[last.unwrap().1].paint();
            if rect[3] > d.rect[3] {
                (d.rect[1], d.rect[3]) = (rect[1], rect[3]);
            }
            d.rect[2] = rect[0] + rect[2] - d.rect[0];
        } else {
            last = Some((line_idx, out.len()));
            out.push(PaintedDeco::new(Deco { rect, color, radius }, ring, byte));
        }
    }
}

/// First index in `slice` where `before(&slice[i])` is false, advancing `cursor` monotonically
/// when queries move forward and falling back to binary search otherwise.
fn seek_cursor<T>(slice: &[T], cursor: &mut usize, kind: Visit, before: impl Fn(&T) -> bool) -> usize {
    let mut i = *cursor;
    if i == 0 || before(&slice[i - 1]) {
        while i < slice.len() && before(&slice[i]) {
            count_visit(kind);
            i += 1;
        }
    } else {
        i = slice.partition_point(|e| {
            count_visit(kind);
            before(e)
        });
    }
    *cursor = i;
    i
}

/// Flattened, cursor-walked lookup for the last ring overlapping a span's byte range.
enum RingLookup<'a> {
    Empty,
    Single((u32, u32, Color, f32)),
    Indexed {
        rings: &'a [(u32, u32, Color, f32)],
        entries: Vec<(u32, u32, u32)>,
        degenerate: Vec<u32>,
        cursor: usize,
        by_ink: FxHashMap<u32, Option<(Color, f32)>>,
    },
}

impl<'a> RingLookup<'a> {
    fn new(rings: &'a [(u32, u32, Color, f32)]) -> Self {
        if rings.is_empty() { return Self::Empty; }
        if rings.len() == 1 { return Self::Single(rings[0]); }
        let mut raw = Vec::with_capacity(rings.len());
        let mut degenerate = Vec::new();
        let (mut disjoint, mut last_end) = (true, 0u32);
        for (i, &(ra, rb, _, rw)) in rings.iter().enumerate() {
            count_visit(Visit::DecoRing);
            if rw <= 0.0 { continue; }
            if ra >= rb {
                degenerate.push(i as u32);
                continue;
            }
            if ra < last_end { disjoint = false; }
            last_end = last_end.max(rb);
            raw.push((ra, rb, i as u32));
        }
        if raw.is_empty() && degenerate.is_empty() { return Self::Empty; }
        let entries = if disjoint || raw.len() <= 1 {
            raw
        } else {
            let mut out = Vec::new();
            #[cfg(test)]
            let _ = super::span_map::take_span_scan_steps();
            super::span_map::flatten_into(&raw, &mut out);
            #[cfg(test)]
            add_deco_ring_visits(super::span_map::take_span_scan_steps());
            out
        };
        Self::Indexed { rings, entries, degenerate, cursor: 0, by_ink: FxHashMap::default() }
    }

    fn get(&mut self, ink: u32, start: u32, end: u32, scale: f32) -> Option<(Color, f32)> {
        match self {
            Self::Empty => None,
            Self::Single((ra, rb, c, rw)) => {
                count_visit(Visit::DecoRing);
                (*rw > 0.0 && *ra < end && start < *rb).then_some((*c, *rw * scale))
            }
            Self::Indexed { rings, entries, degenerate, cursor, by_ink } => {
                if let Some(&cached) = by_ink.get(&ink) { return cached; }
                let lo = seek_cursor(entries, cursor, Visit::DecoRing, |e| e.1 <= start);
                let mut best: Option<u32> = None;
                for e in entries[lo..].iter().take_while(|e| e.0 < end) {
                    count_visit(Visit::DecoRing);
                    best = Some(best.map_or(e.2, |b| b.max(e.2)));
                }
                for &idx in degenerate.iter().rev() {
                    if best.is_some_and(|b| b >= idx) { break; }
                    count_visit(Visit::DecoRing);
                    let (ra, rb, _, _) = rings[idx as usize];
                    if ra < end && start < rb { best = Some(idx); break; }
                }
                let res = best.map(|idx| { let (_, _, c, rw) = rings[idx as usize]; (c, rw * scale) });
                by_ink.insert(ink, res);
                res
            }
        }
    }
}

#[derive(Clone, Copy)]
enum LineDecoKind { Strike, DoubleStrike, DoubleUnderline, Overline }

/// Whole device-pixel stroke thickness and inter-stroke gap (`>= 1.0` each) so double lines stay
/// crisp and separated across integer and fractional scales.
fn double_stroke_and_gap(raw_size: f32, scale: f32) -> (f32, f32) {
    let base = if raw_size > 0.0 { raw_size } else { scale };
    let h = base.max(scale * 0.75).round().max(1.0);
    let gap = h.max(scale.round()).max(1.0);
    (h, gap)
}

/// Returns `(offset_above_baseline, stroke_height, gap)` in device px (`gap == 0.0` for single
/// strokes; `gap >= 1.0` emits a second parallel stroke at `y + stroke_height + gap`).
fn line_deco_metrics(fm: &parley::FontMetrics, scale: f32, kind: LineDecoKind) -> (f32, f32, f32) {
    match kind {
        LineDecoKind::Strike => {
            let off = if fm.strikethrough_offset != 0.0 { fm.strikethrough_offset } else { fm.ascent * 0.32 };
            (off, fm.strikethrough_size.max(scale).round().max(1.0), 0.0)
        }
        LineDecoKind::DoubleStrike => {
            let raw_off = if fm.strikethrough_offset != 0.0 { fm.strikethrough_offset } else { fm.ascent * 0.32 };
            let raw_size = if fm.strikethrough_size > 0.0 { fm.strikethrough_size } else { scale };
            let (h, gap) = double_stroke_and_gap(fm.strikethrough_size, scale);
            // Center the two-stroke band on the single strikethrough's vertical midpoint.
            let top_off = raw_off - raw_size * 0.5 + (2.0 * h + gap) * 0.5;
            (top_off, h, gap)
        }
        LineDecoKind::DoubleUnderline => {
            // OpenType/Parley `underline_offset` is negative below the baseline; keep at least 1 px clear.
            let off = if fm.underline_offset < 0.0 { fm.underline_offset.min(-1.0) } else { -2.0 * scale };
            let (h, gap) = double_stroke_and_gap(fm.underline_size, scale);
            (off, h, gap)
        }
        LineDecoKind::Overline => {
            let h = if fm.underline_size > 0.0 { fm.underline_size } else { scale };
            (fm.ascent, h.max(scale).round().max(1.0), 0.0)
        }
    }
}

type LineDecoHit = (f32, (f32, f32, f32));

fn scan_line_deco(line: &parley::Line<'_, Ink>, a: usize, b: usize, bx0: f32, bx1: f32, scale: f32, kind: LineDecoKind) -> Option<LineDecoHit> {
    let mut best: Option<(f32, LineDecoHit)> = None;
    for item in line.items() {
        count_visit(Visit::StrikeItem);
        let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
        if is_hidden_size(gr.run().font_size()) { continue; }
        let run = gr.run().text_range();
        if run.end <= a || b <= run.start { continue; }
        let overlap = (gr.offset() + gr.advance()).min(bx1) - gr.offset().max(bx0);
        if best.is_none_or(|(prev, _)| overlap > prev) {
            best = Some((overlap, (gr.baseline(), line_deco_metrics(gr.run().font_metrics(), scale, kind))));
        }
    }
    best.map(|(_, hit)| hit)
}

struct StrikeRun { order: usize, start: usize, end: usize, x0: f32, x1: f32, max_x1: f32, baseline: f32, strike_off: f32, h: f32, gap: f32 }
struct StrikeLine { runs: Vec<StrikeRun>, cursor: usize }

impl StrikeLine {
    fn new(line: &parley::Line<'_, Ink>, scale: f32, kind: LineDecoKind) -> Self {
        let mut runs = Vec::new();
        let (mut sorted, mut prev_x0) = (true, f32::NEG_INFINITY);
        for (order, item) in line.items().enumerate() {
            count_visit(Visit::StrikeItem);
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            if is_hidden_size(gr.run().font_size()) { continue; }
            let r = gr.run().text_range();
            let (x0, x1) = (gr.offset(), gr.offset() + gr.advance());
            if x0 < prev_x0 { sorted = false; }
            prev_x0 = x0;
            let (strike_off, h, gap) = line_deco_metrics(gr.run().font_metrics(), scale, kind);
            runs.push(StrikeRun { order, start: r.start, end: r.end, x0, x1, max_x1: x1, baseline: gr.baseline(), strike_off, h, gap });
        }
        if !sorted {
            runs.sort_unstable_by(|a, b| a.x0.total_cmp(&b.x0).then_with(|| a.order.cmp(&b.order)));
        }
        let mut max_x1 = f32::NEG_INFINITY;
        for r in &mut runs { max_x1 = max_x1.max(r.x1); r.max_x1 = max_x1; }
        Self { runs, cursor: 0 }
    }

    fn best(&mut self, a: usize, b: usize, bx0: f32, bx1: f32) -> Option<LineDecoHit> {
        let first = seek_cursor(&self.runs, &mut self.cursor, Visit::StrikeItem, |r| r.max_x1 <= bx0);
        let mut best: Option<(f32, usize, LineDecoHit)> = None;
        for r in &self.runs[first..] {
            if r.x0 >= bx1 { break; }
            count_visit(Visit::StrikeItem);
            if r.end <= a || b <= r.start || r.x1 <= bx0 { continue; }
            let overlap = r.x1.min(bx1) - r.x0.max(bx0);
            if best.is_none_or(|(ov, ord, _)| overlap > ov || (overlap == ov && r.order < ord)) {
                best = Some((overlap, r.order, (r.baseline, (r.strike_off, r.h, r.gap))));
            }
        }
        if let Some((_, _, hit)) = best { return Some(hit); }
        for r in &self.runs {
            count_visit(Visit::StrikeItem);
            if r.end <= a || b <= r.start { continue; }
            let overlap = r.x1.min(bx1) - r.x0.max(bx0);
            if best.is_none_or(|(ov, ord, _)| overlap > ov || (overlap == ov && r.order < ord)) {
                best = Some((overlap, r.order, (r.baseline, (r.strike_off, r.h, r.gap))));
            }
        }
        best.map(|(_, _, hit)| hit)
    }
}

struct ColoredSpan { start: usize, end: usize, max_end: usize, order: usize, color: Color }
struct StrikeSpanIndex { spans: Vec<ColoredSpan>, cursor: usize }

impl StrikeSpanIndex {
    fn new(spans: &[Span]) -> Self {
        let mut colored = Vec::new();
        let (mut sorted, mut prev_start) = (true, 0usize);
        for sp in spans {
            count_visit(Visit::StrikeSpan);
            let Some(color) = sp.color else { continue };
            let (start, end) = (sp.start as usize, sp.end as usize);
            if start >= end { continue; }
            if start < prev_start { sorted = false; }
            prev_start = start;
            let order = colored.len();
            colored.push(ColoredSpan { start, end, max_end: end, order, color });
        }
        if !sorted { colored.sort_unstable_by_key(|s| (s.start, s.order)); }
        let mut max_end = 0usize;
        for s in &mut colored { max_end = max_end.max(s.end); s.max_end = max_end; }
        Self { spans: colored, cursor: 0 }
    }

    fn color_for(&mut self, a: usize, b: usize) -> Option<Color> {
        let first = seek_cursor(&self.spans, &mut self.cursor, Visit::StrikeSpan, |s| s.max_end < b);
        let mut best: Option<(usize, Color)> = None;
        for s in &self.spans[first..] {
            if s.start > a { break; }
            count_visit(Visit::StrikeSpan);
            if s.end >= b && best.is_none_or(|(ord, _)| s.order < ord) {
                best = Some((s.order, s.color));
                if s.order == 0 { break; }
            }
        }
        best.map(|(_, c)| c)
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
    super::cursor::for_each_pill_box(layout, l, true, |ib, start, end| {
        if let Some(end) = end && ((start < range.end && range.start < end) || (range.is_empty() && end == range.end)) {
            (out0, out1) = (out0.min(ib.y), out1.max(ib.y + ib.height));
        }
    });
    ((out0 <= out1).then_some((out0, out1)), has_shift)
}

struct HighlightRun { start: usize, end: usize, max_end: usize, x0: f32, x1: f32, y0: f32, y1: f32 }
struct HighlightLine { runs: Vec<HighlightRun>, cursor: usize, has_shift: bool }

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
            runs.push(HighlightRun { start: r.start, end: r.end, max_end: r.end, x0, x1, y0: base - fm.ascent, y1: base + fm.descent.abs() });
        }
        super::cursor::for_each_pill_box(layout, l, true, |ib, start, end| {
            if let Some(end) = end {
                if start < prev_start { sorted = false; }
                prev_start = start;
                runs.push(HighlightRun { start, end, max_end: end, x0: ib.x, x1: ib.x + ib.width, y0: ib.y, y1: ib.y + ib.height });
            }
        });
        if !sorted { runs.sort_unstable_by_key(|r| r.start); }
        let mut max_end = 0usize;
        for r in &mut runs { max_end = max_end.max(r.end); r.max_end = max_end; }
        Self { runs, cursor: 0, has_shift }
    }

    fn metrics(&mut self, range: std::ops::Range<usize>, bx: (f32, f32)) -> (Option<(f32, f32)>, bool) {
        let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
        if range.is_empty() {
            let pos = range.end;
            let first = self.runs.partition_point(|r| { count_visit(Visit::HighlightRun); r.max_end < pos });
            for r in &self.runs[first..] {
                if r.start > pos { break; }
                count_visit(Visit::HighlightRun);
                if r.end == pos { y0 = y0.min(r.y0); y1 = y1.max(r.y1); }
            }
            return ((y0 <= y1).then_some((y0, y1)), self.has_shift);
        }
        let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
        let first = seek_cursor(&self.runs, &mut self.cursor, Visit::HighlightRun, |r| r.max_end <= range.start);
        for r in &self.runs[first..] {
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

#[derive(Clone, Copy)]
enum Visit { DecoRing, StrikeItem, StrikeSpan, HighlightRun }

#[cfg(test)]
thread_local! {
    static VISITS: [std::cell::Cell<usize>; 4] = const { [
        std::cell::Cell::new(0), std::cell::Cell::new(0),
        std::cell::Cell::new(0), std::cell::Cell::new(0),
    ] };
}

#[cfg(test)]
#[inline]
fn count_visit(kind: Visit) { VISITS.with(|v| { let c = &v[kind as usize]; c.set(c.get() + 1); }); }
#[cfg(not(test))]
#[inline]
fn count_visit(_: Visit) {}

#[cfg(test)]
fn add_deco_ring_visits(n: usize) { VISITS.with(|v| v[0].set(v[0].get() + n)); }
#[cfg(test)]
fn take_deco_ring_visits() -> usize { VISITS.with(|v| v[0].replace(0)) }
#[cfg(test)]
fn take_strike_visits() -> (usize, usize) { VISITS.with(|v| (v[1].replace(0), v[2].replace(0))) }
#[cfg(test)]
fn take_highlight_run_visits() -> usize { VISITS.with(|v| v[3].replace(0)) }

#[cfg(test)]
#[path = "decorations_tests.rs"]
mod tests;
