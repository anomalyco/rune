//! Line, run, and horizontal-band glyph emission for [`TextSystem`].

use std::ops::Range;

use super::{Face, line_glyph_bytes};
use crate::*;

pub(in crate::atlas) fn first_line_in_band(layout: &Layout<Ink>, band_start: f32) -> usize {
    let mut lo = 0;
    if band_start > 0.0 {
        let mut hi = layout.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if layout.get(mid).is_some_and(|l| l.metrics().block_max_coord < band_start) {
                lo = mid + 1
            } else {
                hi = mid
            }
        }
    }
    lo
}

/// Returns `true` as soon as the non-hidden glyph count across `lines` exceeds `limit`, using
/// `GlyphRun::glyphs().size_hint()` as an O(1) fast path per run.
#[doc(hidden)]
pub fn band_glyphs_exceed(layout: &Layout<Ink>, lines: Range<usize>, limit: usize) -> bool {
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    let mut total = 0usize;
    for i in start..end {
        let Some(line) = layout.get(i) else { continue };
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            if crate::is_hidden_size(gr.run().font_size()) {
                continue;
            }
            let glyphs = gr.glyphs();
            match glyphs.size_hint() {
                (lo, Some(hi)) if lo == hi => {
                    total = total.saturating_add(lo);
                    if total > limit {
                        return true;
                    }
                }
                _ => {
                    for _ in glyphs {
                        total += 1;
                        if total > limit {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// Computes certified raster-space horizontal pen limits `(xb_lo, xb_hi)` for `glyph_run` from
/// its font's `head` table bounding box (`x_min`/`x_max`, scaled by `font_size * k / upem`,
/// plus oblique shear, synthetic bold, and `extra_pad`), so any glyph with `px < xb_lo || px > xb_hi`
/// cannot intersect `x_band`. Returns `None` for runs with active non-zero variation coordinates,
/// colour/bitmap tables (`COLR`, `SVG `, `CBDT`, `sbix`), or unavailable/non-finite `head`
/// bounds so the caller falls back cleanly to unculled emission.
#[doc(hidden)]
pub fn certified_run_x_limits(
    glyph_run: &parley::GlyphRun<'_, Ink>,
    k: f32,
    extra_pad: f32,
    x_band: &Range<f32>,
) -> Option<(f32, f32)> {
    use skrifa::raw::TableProvider;
    if !x_band.start.is_finite() || !x_band.end.is_finite() || !k.is_finite() || k <= 0.0 {
        return None;
    }
    let run = glyph_run.run();
    if run.normalized_coords().iter().any(|c| c.to_bits() != 0) {
        return None;
    }
    let font = run.font();
    let font_ref = FontRef::from_index(font.data.as_ref(), font.index).ok()?;
    if font_ref.colr().is_ok()
        || font_ref.svg().is_ok()
        || font_ref.cbdt().is_ok()
        || font_ref.sbix().is_ok()
    {
        return None;
    }
    let head = font_ref.head().ok()?;
    let upem = head.units_per_em();
    let (x_min, x_max) = (head.x_min(), head.x_max());
    if upem == 0 || x_min > x_max || (x_min == 0 && x_max == 0) {
        return None;
    }
    let ppem = run.font_size() * k;
    let scale = ppem / f32::from(upem);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let x_min_px = f32::from(x_min) * scale;
    let x_max_px = f32::from(x_max) * scale;
    let skew_pad = if run.synthesis().skew().is_some() {
        let y_ext = f32::from(head.y_min().unsigned_abs().max(head.y_max().unsigned_abs()));
        y_ext * scale * f32::from(SYNTHETIC_OBLIQUE).to_radians().tan().abs()
    } else {
        0.0
    };
    let bold_pad = if glyph_run.style().brush.0 & crate::raster::synthetic_bold::SYNTHETIC_BOLD != 0 {
        0.08 * ppem + 2.0
    } else {
        0.0
    };
    let pad = extra_pad.max(0.0) + skew_pad + bold_pad + 4.0;
    let right_overhang = x_max_px.max(0.0) + pad;
    let left_overhang = (-x_min_px).max(0.0) + pad;
    let xb_lo = x_band.start - right_overhang;
    let xb_hi = x_band.end + left_overhang;
    (xb_lo.is_finite() && xb_hi.is_finite()).then_some((xb_lo, xb_hi))
}

impl TextSystem {
    /// Drops any cached [`GlyphCache`](super::super::glyph_cache::GlyphCache) entry for `layout`
    /// so partially culled horizontal emission never leaves stale or half-flattened lines behind.
    #[doc(hidden)]
    pub fn forget_glyph_cache(&mut self, layout: &Rc<Layout<Ink>>) {
        self.glyph_cache.forget(layout);
    }

    /// Glyph quads for a cached [`Layout`] with its top-left at `origin` (device px). When
    /// `bytes` is set, each quad carries the byte offset of its cluster. The layout already
    /// holds its scale, so `_scale` is unused; it stays for source compatibility.
    pub fn glyphs_for_layout(
        &mut self,
        layout: &Layout<Ink>,
        _scale: f32,
        origin: [f32; 2],
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
    ) {
        self.glyphs_for_layout_scaled(layout, origin, 1.0, bytes, out);
    }

    /// [`Self::glyphs_for_layout`] with the layout magnified `k` times about `origin`: pen
    /// positions scale and each glyph rasterizes at `k` times its size, so it stays crisp.
    #[doc(hidden)]
    pub fn glyphs_for_layout_scaled(
        &mut self,
        layout: &Layout<Ink>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
    ) {
        self.glyphs_in_band(layout, origin, k, bytes, f32::NEG_INFINITY..f32::INFINITY, out);
    }

    /// [`Self::glyphs_for_layout_scaled`] for only the lines whose box meets `band`, a span of
    /// the layout's own y (device px, before `k`). Lines are found by binary search, so a long
    /// text in a scroll view costs its visible lines, not all of them.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_band(
        &mut self,
        layout: &Layout<Ink>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        band: Range<f32>,
        out: &mut Vec<GlyphQuad>,
    ) {
        let lo = first_line_in_band(layout, band.start);
        let mut hi = lo;
        while layout.get(hi).is_some_and(|l| l.metrics().block_min_coord <= band.end) {
            hi += 1;
        }
        self.glyphs_in_lines(layout, lo..hi, origin, k, bytes, out);
    }

    /// Like [`Self::glyphs_in_band`], emitting only the visual lines in `line_range`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_lines(
        &mut self,
        layout: &Layout<Ink>,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
    ) {
        self.emit_lines_inner(layout, line_range, origin, k, bytes, None, out, None);
    }

    /// Like [`Self::glyphs_in_lines`], skipping rasterization and quad emission for glyphs whose
    /// horizontal pen falls outside `x_band` expanded by a conservative per-run ink apron while
    /// preserving sequential `f32` pen accumulation and mark-stacking state.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_lines_in_x(
        &mut self,
        layout: &Layout<Ink>,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        x_band: Range<f32>,
        out: &mut Vec<GlyphQuad>,
    ) {
        self.emit_lines_inner(layout, line_range, origin, k, bytes, Some(x_band), out, None);
    }

    /// Translate each cluster by `offset(line, byte)` layout px after positioning
    /// its resting pen. `place` splits the combined motion into pixels and mask
    /// phases; translating a finished mask would lose the fraction.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_lines_with_offsets(
        &mut self,
        layout: &Layout<Ink>,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
        offset: Option<&dyn Fn(&parley::Line<'_, Ink>, u32) -> [f32; 2]>,
    ) {
        self.emit_lines_inner(layout, line_range, origin, k, bytes, None, out, offset);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_lines_inner(
        &mut self,
        layout: &Layout<Ink>,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        x_band: Option<Range<f32>>,
        out: &mut Vec<GlyphQuad>,
        offset: Option<&dyn Fn(&parley::Line<'_, Ink>, u32) -> [f32; 2]>,
    ) {
        let glide = self.glide;
        let end = line_range.end.min(layout.len());
        let start = line_range.start.min(end);
        if start >= end {
            return;
        }
        let x_band = x_band.filter(|xb| !xb.start.is_nan() && !xb.end.is_nan());
        let mut table = std::mem::take(&mut self.cluster_scratch);
        let mut coords = std::mem::take(&mut self.coords_scratch);
        let need_bytes = bytes || offset.is_some() || !self.ink_spans.is_empty();
        let mut cursor = 0usize;
        for li in start..end {
            let Some(line) = layout.get(li) else { break };
            if need_bytes {
                line_glyph_bytes(&line, &mut table);
            }
            let mut gi = 0usize;
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(glyph_run) = item else { continue };
                if crate::is_hidden_size(glyph_run.run().font_size()) {
                    gi += if need_bytes { glyph_run.glyphs().count() } else { 0 };
                    continue;
                }
                let face = Face::of(&glyph_run, &mut coords);
                let shift_x = crate::layout::mono_cells::center_shift_px(glyph_run.style().brush.0, face.size);
                let baseline = (origin[1] + face.baseline * k).round();
                let mut mark_y = crate::layout::symbol_spacing::RunMarkY::new(&glyph_run);
                let x_limits = x_band.as_ref().and_then(|xb| {
                    let fx_pad = match self.glyph_effect {
                        None => 0.0,
                        Some(GlyphEffect::Stroke { width_px }) => width_px.max(0.0) + 4.0,
                        Some(GlyphEffect::Shadow { stroke_px, blur_px }) => {
                            stroke_px.max(0.0) + blur_px.max(0.0) * 2.0 + 8.0
                        }
                    };
                    certified_run_x_limits(&glyph_run, k, fx_pad + glide[0].abs(), xb)
                });
                #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
                let platform = crate::fonts::platform_face::is(&face.font);
                let pen_x = |rel: f32, x: f32| {
                    if k == 1.0 { origin[0] + rel + (x + shift_x) } else { origin[0] + (rel + (x + shift_x)) * k }
                };
                let position = |at: [f32; 2], byte| {
                    let Some(offset) = offset else { return (at, glide) };
                    let [dx, dy] = offset(&line, byte).map(|d| d * k);
                    // Canvas fallback masks take their phase from the pen, not
                    // TextSystem::glide. Warm the same phase we'll actually draw.
                    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
                    if platform {
                        return ([at[0] + dx, at[1] + dy], glide);
                    }
                    (at, [glide[0] + dx, glide[1] + dy])
                };
                #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
                if self.glyph_effect.is_none() && platform {
                    let mut pre_rel = glyph_run.offset();
                    let mut pre_reqs: Vec<(u32, f32)> = Vec::new();
                    for (index, g) in glyph_run.glyphs().enumerate() {
                        let px = pen_x(pre_rel, g.x);
                        if let Some((xb_lo, xb_hi)) = x_limits
                            && (px < xb_lo || px > xb_hi)
                        {
                            pre_rel += g.advance;
                            continue;
                        }
                        let byte = table.get(gi + index).copied().unwrap_or(0);
                        let (pen, _) = position([px, baseline], byte);
                        pre_reqs.push((g.id, pen[0]));
                        pre_rel += g.advance;
                    }
                    self.prewarm_platform_glyphs(&face, k, &pre_reqs);
                }
                let mut rel = glyph_run.offset();
                for g in glyph_run.glyphs() {
                    let px = pen_x(rel, g.x);
                    if let Some((xb_lo, xb_hi)) = x_limits
                        && (px < xb_lo || px > xb_hi)
                    {
                        if need_bytes {
                            gi += 1;
                        }
                        mark_y.skip(&glyph_run, g);
                        rel += g.advance;
                        continue;
                    }
                    let cluster_byte = if need_bytes {
                        let b = table.get(gi).copied().unwrap_or(0);
                        gi += 1;
                        b
                    } else {
                        0
                    };
                    let ink = if self.ink_spans.is_empty() { 0 } else { self.ink_at(cluster_byte, &mut cursor) };
                    let byte = if bytes { cluster_byte } else { 0 };
                    let gy = mark_y.next_y(&glyph_run, g);
                    let (at, motion) = position([px, baseline + gy * k], cluster_byte);
                    if offset.is_some() {
                        self.glide = motion;
                    }
                    self.push_glyph(&face, &coords, g.id, at, k, ink, byte, out);
                    rel += g.advance;
                }
            }
            debug_assert!(!need_bytes || gi == table.len());
        }
        self.glide = glide;
        self.cluster_scratch = table;
        self.coords_scratch = coords;
    }
}
