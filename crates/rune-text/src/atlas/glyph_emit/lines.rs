//! Line, run, and horizontal-band glyph emission for [`TextSystem`].

use std::ops::Range;

use rune_font::{FontRef, tags};

use super::line_glyph_bytes;
use crate::atlas::place::{ResolvedAtlasRun, RunPlacePlan, place};
use crate::*;

pub(in crate::atlas) fn first_line_in_band(layout: &BrokenParagraph, band_start: f32) -> usize {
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
pub fn band_glyphs_exceed(layout: &BrokenParagraph, lines: Range<usize>, limit: usize) -> bool {
    let end = lines.end.min(layout.len());
    let start = lines.start.min(end);
    let mut total = 0usize;
    for i in start..end {
        let Some(line) = layout.get(i) else { continue };
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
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

/// Precomputed `f32::from(SYNTHETIC_OBLIQUE).to_radians().tan().abs()` (`0x3e59_a86e` for `12°`).
pub(super) const SYNTHETIC_OBLIQUE_TAN: f32 = 0.21255657;
const _: () = assert!(SYNTHETIC_OBLIQUE == 12);

const RUN_X_LIMIT_SLOTS: usize = 32;

#[derive(Clone, Copy)]
struct RunXLimitEntry {
    blob_id: u64,
    index: u32,
    upem: u16,
    x_min: i16,
    x_max: i16,
    y_ext: u16,
    valid: bool,
    eligible: bool,
}

impl RunXLimitEntry {
    const EMPTY: Self = Self {
        blob_id: 0,
        index: 0,
        upem: 0,
        x_min: 0,
        x_max: 0,
        y_ext: 0,
        valid: false,
        eligible: false,
    };
}

rune_core::tls::thread_local! {
    static RUN_X_LIMIT_CACHE: std::cell::RefCell<[RunXLimitEntry; RUN_X_LIMIT_SLOTS]> =
        const { std::cell::RefCell::new([RunXLimitEntry::EMPTY; RUN_X_LIMIT_SLOTS]) };
}

#[inline]
pub(super) fn run_x_limit_slot(blob_id: u64, index: u32) -> usize {
    (blob_id.wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(index)) as usize
        & (RUN_X_LIMIT_SLOTS - 1)
}

#[inline]
pub(super) fn run_x_limit_meta(
    blob_id: u64,
    index: u32,
    bytes: &[u8],
) -> Option<(u16, i16, i16, u16)> {
    let slot = run_x_limit_slot(blob_id, index);
    let entry = match RUN_X_LIMIT_CACHE.with_borrow(|cache| {
        let entry = cache[slot];
        (entry.valid && entry.blob_id == blob_id && entry.index == index).then_some(entry)
    }) {
        Some(entry) => entry,
        None => {
            let entry = parse_run_x_limit_entry(blob_id, index, bytes);
            RUN_X_LIMIT_CACHE.with_borrow_mut(|cache| cache[slot] = entry);
            entry
        }
    };
    entry
        .eligible
        .then_some((entry.upem, entry.x_min, entry.x_max, entry.y_ext))
}

#[cold]
#[inline(never)]
fn parse_run_x_limit_entry(blob_id: u64, index: u32, bytes: &[u8]) -> RunXLimitEntry {
    let ineligible = RunXLimitEntry { blob_id, index, valid: true, ..RunXLimitEntry::EMPTY };
    if crate::fonts::WEB_PLATFORM_TEXT {
        return ineligible;
    }
    let Ok(font_ref) = FontRef::from_index(bytes, index) else {
        return ineligible;
    };
    if font_ref.table_data(tags::COLR).is_some()
        || font_ref.table_data(tags::SVG).is_some()
        || font_ref.table_data(tags::CBDT).is_some()
        || font_ref.table_data(tags::SBIX).is_some()
    {
        return ineligible;
    }
    let Ok(head) = font_ref.head() else {
        return ineligible;
    };
    let upem = head.units_per_em;
    let (x_min, x_max) = (head.x_min, head.x_max);
    if upem == 0 || x_min > x_max || (x_min == 0 && x_max == 0) {
        return ineligible;
    }
    RunXLimitEntry {
        blob_id,
        index,
        upem,
        x_min,
        x_max,
        y_ext: head.y_min.unsigned_abs().max(head.y_max.unsigned_abs()),
        valid: true,
        eligible: true,
    }
}

/// Computes certified raster-space horizontal pen limits `(xb_lo, xb_hi)` for `glyph_run` from
/// its font's `head` table bounding box (`x_min`/`x_max`, scaled by `font_size * k / upem`,
/// plus oblique shear, synthetic bold, and `extra_pad`), so any glyph with `px < xb_lo || px > xb_hi`
/// cannot intersect `x_band`. Returns `None` for runs with active non-zero variation coordinates,
/// colour/bitmap tables (`COLR`, `SVG `, `CBDT`, `sbix`), or unavailable/non-finite `head`
/// bounds so the caller falls back cleanly to unculled emission.
#[doc(hidden)]
pub fn certified_run_x_limits(
    glyph_run: &GlyphRunView<'_>,
    k: f32,
    extra_pad: f32,
    x_band: &Range<f32>,
) -> Option<(f32, f32)> {
    if !x_band.start.is_finite() || !x_band.end.is_finite() || !k.is_finite() || k <= 0.0 {
        return None;
    }
    let run = glyph_run.run();
    if run.normalized_coords().iter().any(|&c| c != 0) {
        return None;
    }
    let font = run.font();
    let (upem, x_min, x_max, y_ext) =
        run_x_limit_meta(font.blob.id(), font.index, font.blob.as_ref())?;
    let ppem = run.font_size() * k;
    let scale = ppem / f32::from(upem);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let x_min_px = f32::from(x_min) * scale;
    let x_max_px = f32::from(x_max) * scale;
    let skew_pad = if run.synthesis().skew().is_some() {
        f32::from(y_ext) * scale * SYNTHETIC_OBLIQUE_TAN
    } else {
        0.0
    };
    let bold_pad = if glyph_run.synth_bold() {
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

    /// Glyph quads for a cached [`Layout`] with its top-left at `origin` (device px). When
    /// `bytes` is set, each quad carries the byte offset of its cluster. The layout already
    /// holds its scale, so `_scale` is unused; it stays for source compatibility.
    pub fn glyphs_for_layout(
        &mut self,
        layout: &BrokenParagraph,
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
        layout: &BrokenParagraph,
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
        layout: &BrokenParagraph,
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
        layout: &BrokenParagraph,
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
        layout: &BrokenParagraph,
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
        layout: &BrokenParagraph,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
        offset: Option<&dyn Fn(&LineView<'_>, u32) -> [f32; 2]>,
    ) {
        self.emit_lines_inner(layout, line_range, origin, k, bytes, None, out, offset);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_lines_inner(
        &mut self,
        layout: &BrokenParagraph,
        line_range: Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        x_band: Option<Range<f32>>,
        out: &mut Vec<GlyphQuad>,
        offset: Option<&dyn Fn(&LineView<'_>, u32) -> [f32; 2]>,
    ) {
        let glide = self.raster.glide;
        let end = line_range.end.min(layout.len());
        let start = line_range.start.min(end);
        if start >= end {
            return;
        }
        let x_band = x_band.filter(|xb| !xb.start.is_nan() && !xb.end.is_nan());
        let mut table = std::mem::take(&mut self.cluster_scratch);
        let mut coords = std::mem::take(&mut self.coords_scratch);
        let need_bytes = bytes || offset.is_some() || !self.raster.ink_spans.is_empty();
        let mut cursor = 0usize;
        for li in start..end {
            let Some(line) = layout.get(li) else { break };
            if need_bytes {
                line_glyph_bytes(&line, &mut table);
            }
            let mut gi = 0usize;
            for item in line.items() {
                let PositionedItem::GlyphRun(glyph_run) = item else { continue };
                if crate::is_hidden_size(glyph_run.run().font_size()) {
                    gi += if need_bytes { glyph_run.glyphs().count() } else { 0 };
                    continue;
                }
                let face = super::face_of(&glyph_run, &mut coords);
                let shift_x = glyph_run.mono_shift_px();
                let run_base = if self.calibrate_baseline {
                    face.baseline + crate::atlas::baseline_cal::run_shift(&line, &glyph_run, &face, &coords)
                } else {
                    face.baseline
                };
                let baseline = (origin[1] + run_base * k).round();
                let mut mark_y = crate::layout::symbol_spacing::RunMarkY::new(&glyph_run);
                let x_limits = x_band.as_ref().and_then(|xb| {
                    let fx_pad = match self.raster.glyph_effect {
                        None => 0.0,
                        Some(GlyphEffect::Stroke { width_px }) => width_px.max(0.0) + 4.0,
                        Some(GlyphEffect::Shadow { stroke_px, blur_px }) => {
                            stroke_px.max(0.0) + blur_px.max(0.0) * 2.0 + 8.0
                        }
                    };
                    certified_run_x_limits(&glyph_run, k, fx_pad + glide[0].abs(), xb)
                });
                #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
                let platform = crate::fonts::WEB_PLATFORM_TEXT || crate::fonts::platform_face::is(&face.font);
                let pen_x = |rel: f32, x: f32| {
                    if k == 1.0 { origin[0] + (rel + (x + shift_x)) } else { origin[0] + (rel + (x + shift_x)) * k }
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
                if self.raster.glyph_effect.is_none() && platform {
                    let mut pre_glyphs = glyph_run.positioned_glyphs();
                    let mut pre_reqs: Vec<(u32, f32)> = Vec::new();
                    let mut index = 0usize;
                    while let Some((pre_rel, g)) = pre_glyphs.next_with_pen() {
                        let px = pen_x(pre_rel, g.x);
                        if let Some((xb_lo, xb_hi)) = x_limits
                            && (px < xb_lo || px > xb_hi)
                        {
                            index += 1;
                            continue;
                        }
                        let byte = table.get(gi + index).copied().unwrap_or(0);
                        let (pen, _) = position([px, baseline], byte);
                        pre_reqs.push((g.id, pen[0]));
                        index += 1;
                    }
                    self.prewarm_platform_glyphs(&face, k, &pre_reqs);
                }
                #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
                let skip_run = self.raster.glyph_effect.is_some() || platform;
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
                let skip_run = self.raster.glyph_effect.is_some();
                let mut outline_run = if skip_run {
                    OutlineRunState::Skip
                } else if self.raster.emit == outline::Emit::Outline {
                    OutlineRunState::Pending
                } else {
                    OutlineRunState::AtlasPending
                };
                let mut glyphs = glyph_run.positioned_glyphs();
                while let Some((rel, g)) = glyphs.next_with_pen() {
                    let px = pen_x(rel, g.x);
                    if let Some((xb_lo, xb_hi)) = x_limits
                        && (px < xb_lo || px > xb_hi)
                    {
                        if need_bytes {
                            gi += 1;
                        }
                        mark_y.skip(&glyph_run, g);
                        continue;
                    }
                    let cluster_byte = if need_bytes {
                        let b = table.get(gi).copied().unwrap_or(0);
                        gi += 1;
                        b
                    } else {
                        0
                    };
                    let ink = if self.raster.ink_spans.is_empty() { 0 } else { self.ink_at(cluster_byte, &mut cursor) };
                    let byte = if bytes { cluster_byte } else { 0 };
                    let gy = mark_y.next_y(&glyph_run, g);
                    let (at, motion) = position([px, baseline + gy * k], cluster_byte);
                    if offset.is_some() {
                        self.raster.glide = motion;
                    }
                    match &mut outline_run {
                        OutlineRunState::Ready(run) => {
                            if self.raster.push_outline_run(&mut self.atlas, run, &face, &coords, g.id, at, ink, byte, out).is_none() {
                                self.raster.push_glyph_atlas(&mut self.atlas, self.smoothing, &face, &coords, g.id, at, k, ink, byte, out);
                            }
                        }
                        OutlineRunState::Skip => {
                            self.push_glyph(&face, &coords, g.id, at, k, ink, byte, out);
                        }
                        OutlineRunState::Atlas(run, plan) => {
                            let pen = plan.map_or_else(|| place(at, run.font_size(), motion, run.quarter_pens()), |p| p.place(at));
                            self.raster.push_glyph_atlas_run(&mut self.atlas, run, &face, &coords, g.id, at, pen, ink, byte, out);
                        }
                        OutlineRunState::AtlasPending => {
                            let mut run = self.raster.prepare_atlas_run(self.smoothing, &face, k);
                            let plan = offset.is_none().then(|| RunPlacePlan::new(baseline, run.font_size(), glide, run.quarter_pens()));
                            let pen = plan.map_or_else(|| place(at, run.font_size(), motion, run.quarter_pens()), |p| p.place(at));
                            self.raster.push_glyph_atlas_run(&mut self.atlas, &mut run, &face, &coords, g.id, at, pen, ink, byte, out);
                            outline_run = OutlineRunState::Atlas(run, plan);
                        }
                        OutlineRunState::Pending => {
                            match self.raster.prepare_outline_run(self.smoothing, &face, &coords, k, ink) {
                                Some(mut run) => {
                                    if self.raster.push_outline_run(&mut self.atlas, &mut run, &face, &coords, g.id, at, ink, byte, out).is_none() {
                                        self.raster.push_glyph_atlas(&mut self.atlas, self.smoothing, &face, &coords, g.id, at, k, ink, byte, out);
                                    }
                                    outline_run = OutlineRunState::Ready(run);
                                }
                                None => {
                                    let mut run = self.raster.prepare_atlas_run(self.smoothing, &face, k);
                                    let plan = offset.is_none().then(|| RunPlacePlan::new(baseline, run.font_size(), glide, run.quarter_pens()));
                                    let pen = plan.map_or_else(|| place(at, run.font_size(), motion, run.quarter_pens()), |p| p.place(at));
                                    self.raster.push_glyph_atlas_run(&mut self.atlas, &mut run, &face, &coords, g.id, at, pen, ink, byte, out);
                                    outline_run = OutlineRunState::Atlas(run, plan);
                                }
                            }
                        }
                    }
                }
            }
            debug_assert!(!need_bytes || gi == table.len());
        }
        self.raster.glide = glide;
        self.cluster_scratch = table;
        self.coords_scratch = coords;
    }
}

enum OutlineRunState {
    Pending,
    Ready(crate::raster::windfoil::ResolvedOutlineRun),
    AtlasPending,
    Atlas(ResolvedAtlasRun, Option<RunPlacePlan>),
    Skip,
}

#[cfg(test)]
#[path = "atlas_run_fast_tests.rs"]
mod atlas_run_fast_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use rune_core::color::Color;

    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

    #[allow(clippy::type_complexity)]
    fn quad_bits(q: &GlyphQuad) -> ([u32; 4], [u32; 2], u32, u32, u32, Option<([u32; 2], u32, u32, u32, u32, u32, u32)>, bool) {
        (
            q.rect.map(f32::to_bits),
            q.uv.map(f32::to_bits),
            q.ink,
            q.byte,
            q.color,
            q.outline.map(|o| (
                o.pen.map(f32::to_bits),
                o.scale.to_bits(),
                o.zoom.to_bits(),
                o.record,
                o.hint,
                o.radius.to_bits(),
                o.coverage,
            )),
            q.lcd,
        )
    }

    fn setup_outline_ts(mode: FontSmoothing, spans: &[Span]) -> TextSystem {
        let mut ts = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
        ts.raster.respect_user_smoothing = false;
        ts.set_font_smoothing(mode);
        ts.atlas.outlines.set_support(outline::Support::Drawn);
        ts.set_emit(outline::Emit::Outline);
        ts.set_glide([0.37, -0.25]);
        ts.set_glyph_inks(Color::BLACK, spans);
        ts
    }

    #[test]
    fn outline_run_emission_matches_push_outline_cold_and_warm() {
        let text = "Hello world! Hello";
        let spans = [
            Span::new(0, 5).color(Color::WHITE),
            Span::new(6, 11).bold(),
            Span::new(13, 18).color(Color { r: 0.4, g: 0.4, b: 0.4, a: 1.0 }),
        ];
        let origin = [3.2, 5.4];
        let k = 1.0;

        for mode in [FontSmoothing::WindfoilChromium, FontSmoothing::Windfoil] {
            let mut ts_run = setup_outline_ts(mode, &spans);
            let mut ts_ref = setup_outline_ts(mode, &spans);
            let layout = ts_run.layout_rich(text, &spans, TextStyle::new(14.0, 400.0), 1.0, None);
            ts_run.set_glyph_inks(Color::BLACK, &spans);
            ts_ref.set_glyph_inks(Color::BLACK, &spans);

            let mut cold = Vec::new();
            ts_run.glyphs_for_layout_scaled(&layout, origin, k, true, &mut cold);
            let glyphs_after_cold = ts_run.atlas.outlines.glyphs.len();
            let used_after_cold = ts_run.atlas.outlines.used;
            assert!(!cold.is_empty());
            assert!(cold.iter().all(|q| q.outline.is_some()));
            assert!(glyphs_after_cold > 0 && used_after_cold > 0);

            let mut warm = Vec::new();
            ts_run.glyphs_for_layout_scaled(&layout, origin, k, true, &mut warm);
            assert_eq!(ts_run.atlas.outlines.glyphs.len(), glyphs_after_cold);
            assert_eq!(ts_run.atlas.outlines.used, used_after_cold);

            let mut expected = Vec::new();
            let mut table = Vec::new();
            let mut coords = Vec::new();
            let mut cursor = 0usize;
            for line in layout.lines() {
                line_glyph_bytes(&line, &mut table);
                let mut gi = 0usize;
                for item in line.items() {
                    let PositionedItem::GlyphRun(gr) = item else { continue };
                    let face = super::super::face_of(&gr, &mut coords);
                    let shift_x = gr.mono_shift_px();
                    let baseline = (origin[1] + face.baseline * k).round();
                    let mut mark_y = crate::layout::symbol_spacing::RunMarkY::new(&gr);
                    let mut glyphs = gr.positioned_glyphs();
                    while let Some((rel, g)) = glyphs.next_with_pen() {
                        let byte = table[gi];
                        gi += 1;
                        let ink = ts_ref.ink_at(byte, &mut cursor);
                        let px = origin[0] + (rel + (g.x + shift_x));
                        let gy = mark_y.next_y(&gr, g);
                        let placed = ts_ref.raster.push_outline(
                            &mut ts_ref.atlas, ts_ref.smoothing, &face, &coords, g.id, [px, baseline + gy * k], k, ink, byte, &mut expected,
                        );
                        assert!(placed.is_some());
                    }
                }
            }
            let exp_bits: Vec<_> = expected.iter().map(quad_bits).collect();
            assert_eq!(cold.iter().map(quad_bits).collect::<Vec<_>>(), exp_bits);
            assert_eq!(warm.iter().map(quad_bits).collect::<Vec<_>>(), exp_bits);
            assert_eq!(ts_run.atlas.outlines.used, ts_ref.atlas.outlines.used);
        }

        // Completely x-culled runs and blank-only runs leave the outline store untouched.
        let mut ts_culled = setup_outline_ts(FontSmoothing::Windfoil, &[]);
        let layout = ts_culled.layout_rich("Hello", &[], TextStyle::new(14.0, 400.0), 1.0, None);
        let mut out = Vec::new();
        ts_culled.glyphs_in_lines_in_x(&layout, 0..layout.len(), origin, 1.0, false, 10_000.0..10_100.0, &mut out);
        assert!(out.is_empty());
        assert_eq!(ts_culled.atlas.outlines.used, 0);

        let mut ts_blank = setup_outline_ts(FontSmoothing::Windfoil, &[]);
        let blank = ts_blank.layout_rich("   ", &[], TextStyle::new(14.0, 400.0), 1.0, None);
        ts_blank.glyphs_for_layout(&blank, 1.0, origin, false, &mut out);
        assert!(out.is_empty());
        assert_eq!(ts_blank.atlas.outlines.used, 0);
    }
}
