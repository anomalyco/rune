//! Glyph-quad emission and decoration methods on `TextSystem`.
//!
//! Under `feature = "text-system-core"`, rasterizes `R8Unorm` glyph alpha masks into [`crate::Atlas`]
//! via [`crate::system_text::SystemTextEngine`] and emits [`GlyphQuad`]s. Without `text-system-core`,
//! emission is a zero-allocation no-op.

use std::ops::Range;
use std::rc::Rc;

use rune_core::color::Color;
use rune_core::tok::TextStyle;

use super::atlas::{GlyphQuad, PathGlyph};
use super::deco::{Deco, PaintedDeco};
use super::engine::{Alignment, BrokenParagraph};
use super::flow::TextFlow;
use super::layout::{RunLayout, TabularGlyphs};
use super::measurer::CustomTextLayout;
use super::span::{Span, TextHighlight};
use super::styles::TextDecoration;
use super::system::TextSystem;
use super::views::LineView;

impl TextSystem {
    #[cfg(feature = "text-system-core")]
    fn ink_for_byte(&self, byte: u32) -> u32 {
        let mut ink = 0u32;
        for &(start, end, val) in &self.ink_spans {
            if byte >= start && byte < end {
                ink = val;
            }
        }
        ink
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_lines(
        &mut self,
        layout: &BrokenParagraph,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        y_band: Option<Range<f32>>,
        x_band: Option<Range<f32>>,
        out: &mut Vec<GlyphQuad>,
    ) {
        #[cfg(feature = "text-system-core")]
        {
            use super::atlas::SysGlyphKey;
            let k = if k.is_finite() && k > 0.0 { k } else { 1.0 };
            let end = line_range.end.min(layout.sys_lines.len()).min(layout.lines.len());
            for li in line_range.start.min(end)..end {
                let rec = layout.lines[li];
                if let Some(ref yb) = y_band {
                    let top = rec.top * k;
                    let bot = rec.bottom * k;
                    if bot < yb.start || top > yb.end {
                        continue;
                    }
                }
                let offset_x = layout
                    .line_extras
                    .iter()
                    .find(|e| e.line_index as usize == li)
                    .map_or(0.0, |e| e.offset);
                let line_x = origin[0] + offset_x * k;
                let base_y = origin[1] + rec.baseline * k;
                let sl = &layout.sys_lines[li];
                let line_base = sl.shaped.baseline_y;
                for g in &sl.shaped.glyphs {
                    let gx = offset_x * k + g.x * k;
                    if let Some(ref xb) = x_band {
                        if gx + g.advance * k < xb.start || gx > xb.end {
                            continue;
                        }
                    }
                    let em = if g.em_size.is_finite() && g.em_size > 0.0 { g.em_size } else { sl.font_size_px } * k;
                    let key = SysGlyphKey {
                        font_id: g.font_id,
                        glyph_id: g.glyph_id,
                        size_q: (em * 16.0).round().clamp(1.0, u32::MAX as f32) as u32,
                    };
                    let cached = match self.atlas.get_glyph(key) {
                        Some(entry) => entry,
                        None => {
                            let mask = self.engine.as_mut().and_then(|e| e.rasterize_alpha_mask(g.font_id, g.glyph_id, em));
                            match mask {
                                Some(m) => self.atlas.insert_glyph(key, &m),
                                None => None,
                            }
                        }
                    };
                    if let Some(cg) = cached {
                        let fx = (line_x + g.x * k).round();
                        // `GlyphPlacement::y` is y-down from layout top across all `system_text` backends.
                        let dy = if g.y.is_finite() && line_base.is_finite() { g.y - line_base } else { 0.0 };
                        let fy = (base_y + dy * k).round();
                        out.push(GlyphQuad {
                            rect: [
                                fx + f32::from(cg.left),
                                fy - f32::from(cg.top),
                                f32::from(cg.w),
                                f32::from(cg.h),
                            ],
                            uv: [f32::from(cg.x), f32::from(cg.y)],
                            ink: self.ink_for_byte(g.cluster),
                            byte: if bytes { g.cluster } else { 0 },
                            color: 0,
                            outline: None,
                            lcd: false,
                        });
                    }
                }
            }
        }
        #[cfg(not(feature = "text-system-core"))]
        {
            let _ = (layout, line_range, origin, k, bytes, y_band, x_band, out);
        }
    }

    pub fn glyphs(&mut self, text: &str, style: TextStyle, scale: f32, origin: [f32; 2], out: &mut Vec<GlyphQuad>) {
        let bp = self.shape_broken(text, style, scale, None, Alignment::Start);
        self.emit_lines(&bp, 0..bp.len(), origin, 1.0, false, None, None, out);
    }

    pub fn glyphs_for_layout(&mut self, layout: &BrokenParagraph, _scale: f32, origin: [f32; 2], bytes: bool, out: &mut Vec<GlyphQuad>) {
        self.emit_lines(layout, 0..layout.len(), origin, 1.0, bytes, None, None, out);
    }

    pub fn glyphs_for_layout_scaled(&mut self, layout: &BrokenParagraph, origin: [f32; 2], k: f32, bytes: bool, out: &mut Vec<GlyphQuad>) {
        self.emit_lines(layout, 0..layout.len(), origin, k, bytes, None, None, out);
    }

    pub fn glyphs_in_band(&mut self, layout: &BrokenParagraph, origin: [f32; 2], k: f32, bytes: bool, band: Range<f32>, out: &mut Vec<GlyphQuad>) {
        self.emit_lines(layout, 0..layout.len(), origin, k, bytes, Some(band), None, out);
    }

    pub fn glyphs_in_band_cached(&mut self, layout: &Rc<BrokenParagraph>, origin: [f32; 2], k: f32, bytes: bool, band: Range<f32>, out: &mut Vec<GlyphQuad>) {
        self.emit_lines(layout, 0..layout.len(), origin, k, bytes, Some(band), None, out);
    }

    pub fn glyphs_in_lines(&mut self, layout: &BrokenParagraph, line_range: Range<usize>, origin: [f32; 2], k: f32, bytes: bool, out: &mut Vec<GlyphQuad>) {
        self.emit_lines(layout, line_range, origin, k, bytes, None, None, out);
    }

    pub fn glyphs_in_lines_cached(&mut self, layout: &Rc<BrokenParagraph>, line_range: Range<usize>, origin: [f32; 2], k: f32, bytes: bool, out: &mut Vec<GlyphQuad>) {
        self.emit_lines(layout, line_range, origin, k, bytes, None, None, out);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn glyphs_in_lines_in_x(
        &mut self,
        layout: &BrokenParagraph,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        x_band: Range<f32>,
        out: &mut Vec<GlyphQuad>,
    ) {
        self.emit_lines(layout, line_range, origin, k, bytes, None, Some(x_band), out);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn glyphs_in_lines_with_offsets(
        &mut self,
        layout: &BrokenParagraph,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
        _offset: Option<&dyn Fn(&LineView<'_>, u32) -> [f32; 2]>,
    ) {
        self.emit_lines(layout, line_range, origin, k, bytes, None, None, out);
    }

    pub fn glyphs_for_tabular(
        &mut self,
        tabular: &TabularGlyphs,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        band: Range<f32>,
        out: &mut Vec<GlyphQuad>,
    ) {
        let bp = tabular.layout();
        self.emit_lines(bp, 0..bp.len(), origin, k, bytes, Some(band), None, out);
    }

    pub fn glyphs_in(&mut self, run: &RunLayout, _at: usize, _scale: f32, origin: [f32; 2], out: &mut Vec<GlyphQuad>) {
        self.emit_lines(&run.layout, 0..run.layout.len(), origin, 1.0, false, None, None, out);
    }

    pub fn glyphs_in_scaled(&mut self, run: &RunLayout, _at: usize, origin: [f32; 2], k: f32, out: &mut Vec<GlyphQuad>) {
        self.emit_lines(&run.layout, 0..run.layout.len(), origin, k, false, None, None, out);
    }

    pub fn glyphs_for_external_run(
        &mut self,
        _run: &crate::ExternalGlyphRun<'_>,
        _origin: [f32; 2],
        _out: &mut Vec<GlyphQuad>,
    ) {}

    pub fn path_glyphs_for_layout(&mut self, layout: &BrokenParagraph, k: f32, _out: &mut Vec<PathGlyph>) -> f32 {
        layout.width * k
    }

    pub fn decorations(&self, _layout: &BrokenParagraph, _spans: &[Span], _scale: f32, _origin: [f32; 2], _out: &mut Vec<Deco>) {}
    #[allow(clippy::too_many_arguments)]
    pub fn decorations_with_rings(
        &self, layout: &BrokenParagraph, spans: &[Span], rings: &[(u32, u32, Color, f32)],
        radius: f32, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        self.decorations_with_rings_in_lines(layout, 0..layout.len(), spans, rings, radius, scale, origin, out);
    }
    #[allow(clippy::too_many_arguments)]
    pub fn decorations_with_rings_in_lines(
        &self, layout: &BrokenParagraph, lines: Range<usize>, spans: &[Span], rings: &[(u32, u32, Color, f32)],
        radius: f32, scale: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>,
    ) {
        #[cfg(feature = "text-system-core")]
        {
            if lines.is_empty() || spans.iter().all(|s| s.bg.is_none() && s.underline.is_none()) {
                return;
            }
            let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let end = lines.end.min(layout.sys_lines.len()).min(layout.lines.len());
            let r_px = (radius * scale).max(0.0);
            for li in lines.start.min(end)..end {
                let rec = layout.lines[li];
                let sl = &layout.sys_lines[li];
                let offset_x = layout
                    .line_extras
                    .iter()
                    .find(|e| e.line_index as usize == li)
                    .map_or(0.0, |e| e.offset);
                let line_x = origin[0] + offset_x;
                let line_top = origin[1] + rec.top;
                let line_h = (rec.bottom - rec.top).max(sl.shaped.line_height).max(0.0);
                let ul_y = (origin[1] + rec.baseline + 1.5 * scale).round();
                let ul_h = scale.max(1.0).round();
                for sp in spans {
                    if sp.start >= sp.end || (sp.bg.is_none() && sp.underline.is_none()) {
                        continue;
                    }
                    let mut min_x = f32::INFINITY;
                    let mut max_x = f32::NEG_INFINITY;
                    for g in &sl.shaped.glyphs {
                        if g.cluster >= sp.start && g.cluster < sp.end {
                            let gx0 = line_x + g.x;
                            let gx1 = gx0 + g.advance.max(0.0);
                            min_x = min_x.min(gx0);
                            max_x = max_x.max(gx1);
                        }
                    }
                    if !(max_x > min_x && min_x.is_finite() && max_x.is_finite()) {
                        continue;
                    }
                    let byte = sp.end.saturating_sub(1);
                    if let Some(bg) = sp.bg && line_h > 0.0 {
                        let pad = (sp.bg_pad * scale).max(0.0);
                        let ring = rings
                            .iter()
                            .find(|&&(rs, re, _, _)| rs <= sp.start && sp.end <= re)
                            .map(|&(_, _, c, w)| (c, (w * scale).max(0.0)));
                        out.push(PaintedDeco {
                            deco: Deco {
                                rect: [min_x - pad, line_top, (max_x - min_x) + pad * 2.0, line_h],
                                color: bg,
                                radius: r_px,
                            },
                            ring,
                            ring_sides: None,
                            corners: None,
                            pattern: None,
                            byte,
                            start_byte: sp.start,
                            end_byte: sp.end,
                            line_index: li as u32,
                            kind: super::deco::PaintedDecoKind::SpanBackground,
                        });
                    }
                    if let Some(ul) = sp.underline {
                        out.push(PaintedDeco {
                            deco: Deco {
                                rect: [min_x, ul_y, max_x - min_x, ul_h],
                                color: ul,
                                radius: 0.0,
                            },
                            ring: None,
                            ring_sides: None,
                            corners: None,
                            pattern: None,
                            byte,
                            start_byte: sp.start,
                            end_byte: sp.end,
                            line_index: li as u32,
                            kind: super::deco::PaintedDecoKind::Line,
                        });
                    }
                }
            }
        }
        #[cfg(not(feature = "text-system-core"))]
        {
            let _ = (layout, lines, spans, rings, radius, scale, origin, out);
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn styled_decorations(
        &self, _layout: &BrokenParagraph, _spans: &[Span], _decorations: &[TextDecoration],
        _default_color: Color, _scale: f32, _origin: [f32; 2], _out: &mut Vec<PaintedDeco>,
    ) {}
    #[allow(clippy::too_many_arguments)]
    pub fn styled_decorations_in_lines(
        &self, _layout: &BrokenParagraph, _lines: Range<usize>, _spans: &[Span], _decorations: &[TextDecoration],
        _default_color: Color, _scale: f32, _origin: [f32; 2], _out: &mut Vec<PaintedDeco>,
    ) {}
    #[allow(clippy::too_many_arguments)]
    pub fn styled_decorations_custom(
        &self, _custom: &CustomTextLayout, _max_lines: usize, _decorations: &[TextDecoration],
        _default_color: Color, _scale: f32, _origin: [f32; 2], _rows: Range<f32>, _out: &mut Vec<PaintedDeco>,
    ) {}
    #[allow(clippy::too_many_arguments)]
    pub fn highlight_decorations_flow(
        &self, _flow: TextFlow<'_>, _highlights: &[TextHighlight], _len: usize,
        _scale: f32, _origin: [f32; 2], _rows: Range<f32>, _out: &mut Vec<PaintedDeco>,
    ) {}
}

macro_rules! impl_noop_line_deco_pair {
    ($full:ident, $in_lines:ident) => {
        impl TextSystem {
            #[allow(clippy::too_many_arguments)]
            #[doc(hidden)]
            pub fn $full(
                &self, _layout: &BrokenParagraph, _spans: &[Span], _ranges: &[(u32, u32, Option<Color>)],
                _default_color: Color, _scale: f32, _origin: [f32; 2], _out: &mut Vec<PaintedDeco>,
            ) {}
            #[allow(clippy::too_many_arguments)]
            #[doc(hidden)]
            pub fn $in_lines(
                &self, _layout: &BrokenParagraph, _lines: Range<usize>, _spans: &[Span],
                _ranges: &[(u32, u32, Option<Color>)], _default_color: Color, _scale: f32,
                _origin: [f32; 2], _out: &mut Vec<PaintedDeco>,
            ) {}
        }
    };
}

impl_noop_line_deco_pair!(strike_decorations, strike_decorations_in_lines);
impl_noop_line_deco_pair!(double_strike_decorations, double_strike_decorations_in_lines);
impl_noop_line_deco_pair!(double_underline_decorations, double_underline_decorations_in_lines);
impl_noop_line_deco_pair!(overline_decorations, overline_decorations_in_lines);
