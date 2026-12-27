//! Glyph emission: walking a laid-out paragraph's glyphs into atlas quads.
mod lines;
mod replay;

use crate::*;

#[doc(hidden)]
pub use lines::band_glyphs_exceed;
#[doc(hidden)]
pub use lines::certified_run_x_limits;
pub(super) use lines::first_line_in_band;
pub(crate) use replay::ZoomMaskCache;
pub use super::place::GLIDE_PHASES;
pub(crate) use super::place::{DIRECT_WRITE_KEY, Face, WINDFOIL_KEY};
#[cfg(test)]
pub(crate) use super::place::{atlas_quad, place, set_ink_spans};

impl TextSystem {
    /// Glyph quads for single-line `text` with its layout box's top-left at `origin` (device px).
    pub fn glyphs(&mut self, text: &str, style: TextStyle, scale: f32, origin: [f32; 2], out: &mut Vec<GlyphQuad>) {
        self.raster.ink_spans.clear();
        let l = self.layout_rich(text, &[], style, scale, None);
        self.glyphs_for_layout(&l, scale, origin, false, out);
    }

    /// The 1-based span index whose colour applies at `byte` (0 for the element's own colour).
    /// `ink_spans` holds sorted, non-overlapping intervals (`set_ink_spans`), so forward glyph
    /// walks step `cursor` in O(1) and jumps fall back to binary search.
    #[inline]
    pub(super) fn ink_at(&self, byte: u32, cursor: &mut usize) -> u32 {
        let spans = self.raster.ink_spans.as_slice();
        if let Some(&(a, b, ink)) = spans.get(*cursor)
            && byte >= a
        {
            if byte < b {
                return ink;
            }
            return match spans.get(*cursor + 1) {
                None => 0,
                Some(&(na, _, _)) if byte < na => 0,
                Some(&(_, nb, nink)) if byte < nb => {
                    *cursor += 1;
                    nink
                }
                Some(_) => self.ink_search(byte, cursor),
            };
        }
        self.ink_search(byte, cursor)
    }

    fn ink_search(&self, byte: u32, cursor: &mut usize) -> u32 {
        let spans = self.raster.ink_spans.as_slice();
        let i = spans.partition_point(|&(a, _, _)| a <= byte);
        if i == 0 {
            *cursor = 0;
            return 0;
        }
        *cursor = i - 1;
        let (_, b, ink) = spans[i - 1];
        if byte < b { ink } else { 0 }
    }

    /// Glyph quads for a shaper-verified tabular-digit `LiveText` value, matching
    /// [`Self::glyphs_in_band`] bit-for-bit without re-walking or reshaping Parley runs.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_for_tabular(
        &mut self,
        tabular: &TabularGlyphs,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        band: std::ops::Range<f32>,
        out: &mut Vec<GlyphQuad>,
    ) {
        let tpl = &tabular.template;
        if (band.start > 0.0 && tpl.block_max < band.start) || tpl.block_min > band.end {
            return;
        }
        let mut cursor = 0usize;
        for slot in &tpl.slots {
            let f = &tpl.faces[slot.face as usize];
            let baseline = (origin[1] + f.face.baseline * k).round();
            let ink = if self.raster.ink_spans.is_empty() { 0 } else { self.ink_at(slot.byte, &mut cursor) };
            let byte = if bytes { slot.byte } else { 0 };
            let at = if k == 1.0 {
                [origin[0] + slot.rel + slot.x, baseline + slot.y]
            } else {
                [origin[0] + (slot.rel + slot.x) * k, baseline + slot.y * k]
            };
            let id = if slot.digit_slot == u8::MAX {
                slot.glyph_id
            } else {
                let ds = slot.digit_slot as usize;
                tpl.digit_glyphs[ds][tabular.digits[ds] as usize]
            };
            self.push_glyph(&f.face, &f.coords, id, at, k, ink, byte, out);
        }
    }

    /// Glyph quads for the grapheme at byte `at` of a shaped run, with the run's top-left at
    /// `origin` (device px). Only that grapheme's glyphs are visited. `_scale` is unused (the
    /// run holds its scale); it stays for source compatibility.
    pub fn glyphs_in(&mut self, run: &RunLayout, at: usize, _scale: f32, origin: [f32; 2], out: &mut Vec<GlyphQuad>) {
        self.glyphs_in_scaled(run, at, origin, 1.0, out);
    }

    /// [`Self::glyphs_in`] with the run magnified `k` times about `origin`: pen positions scale
    /// and each glyph rasterizes at `k` times its size, as [`Self::glyphs_in_band`] does for a
    /// paragraph, so a cell under a zoom draws as crisply as the words beside it.
    #[doc(hidden)]
    pub fn glyphs_in_scaled(&mut self, run: &RunLayout, at: usize, origin: [f32; 2], k: f32, out: &mut Vec<GlyphQuad>) {
        let Some(i) = run.grapheme(at) else { return };
        let glyphs = run.graphemes[i].2 as usize..run.graphemes[i + 1].2 as usize;
        // `ink_spans` holds the cell's own spans, so byte 0 is the cell's grapheme.
        let mut cursor = 0usize;
        let ink = if self.raster.ink_spans.is_empty() { 0 } else { self.ink_at(0, &mut cursor) };
        for g in &run.glyphs[glyphs] {
            let face = &run.faces[g.face as usize];
            let baseline = (origin[1] + face.face.baseline * k).round();
            let pen =
                if k == 1.0 { [origin[0] + g.x, baseline + g.y] } else { [origin[0] + g.x * k, baseline + g.y * k] };
            self.push_glyph(&face.face, &face.coords, g.id, pen, k, ink, at as u32, out);
        }
    }

    /// Emits [`GlyphQuad`]s for an externally shaped, positioned glyph run directly into the
    /// glyph atlas without re-shaping.
    ///
    /// Each glyph's baseline pen position is placed at `[origin[0] + g.pos[0], origin[1] + g.pos[1]]`
    /// in device pixels, using the caller-supplied [`FontBlob`], face index, size, normalized
    /// variation coordinates, synthetic bold, and oblique skew. Non-finite or non-positive sizes,
    /// non-finite origins, empty font blobs, and individual glyphs with non-finite positions are
    /// ignored cleanly.
    pub fn glyphs_for_external_run(
        &mut self,
        run: &ExternalGlyphRun<'_>,
        origin: [f32; 2],
        out: &mut Vec<GlyphQuad>,
    ) {
        if !run.size_px.is_finite()
            || run.size_px <= 0.0
            || !origin[0].is_finite()
            || !origin[1].is_finite()
            || run.face_index > u32::from(u16::MAX)
            || run.font.is_empty()
            || run.glyphs.is_empty()
        {
            return;
        }
        let coords_key = run
            .normalized_coords
            .iter()
            .fold(0u64, |h, &c| h.wrapping_mul(31).wrapping_add(c as u16 as u64));
        let skew_deg = run.skew_degrees.min(crate::external_run::MAX_EXTERNAL_SKEW_DEGREES);
        let face = Face {
            font: crate::fonts::blob::FontData::new(run.font.clone(), run.face_index),
            size: run.size_px,
            coords_key,
            skew: skew_deg,
            bold: run.fake_bold,
            baseline: 0.0,
        };
        let use_unhinted = run.unhinted || run.subpixel_y || run.skew_x.is_some();
        let skew_x = run.skew_x.unwrap_or_else(|| {
            if skew_deg == 0 { 0.0 } else { -(f32::from(skew_deg)).to_radians().tan() }
        });
        for g in run.glyphs {
            let at = [origin[0] + g.pos[0], origin[1] + g.pos[1]];
            if !at[0].is_finite() || !at[1].is_finite() {
                continue;
            }
            if use_unhinted {
                self.raster.push_external_unhinted_glyph(
                    &mut self.atlas,
                    self.smoothing,
                    &face,
                    run.normalized_coords,
                    g.glyph_id,
                    at,
                    skew_x,
                    run.subpixel_y,
                    out,
                );
            } else {
                self.push_glyph(
                    &face,
                    run.normalized_coords,
                    u32::from(g.glyph_id),
                    at,
                    1.0,
                    0,
                    0,
                    out,
                );
            }
        }
    }
}

/// For each glyph that `line.items()`'s `GlyphRun`s yield on `line`, in visual order, the
/// start byte of the cluster it was shaped in (the first byte of a ligature).
pub(super) fn line_glyph_bytes(line: &LineView<'_>, out: &mut Vec<u32>) {
    out.clear();
    for run in line.runs() {
        for cl in run.visual_clusters() {
            let n = cl.glyphs().count();
            if n > 0 {
                out.resize(out.len() + n, cl.text_range().start as u32);
            }
        }
    }
}

/// The face of `glyph_run`; its normalized coordinates go to `coords`.
pub(crate) fn face_of(glyph_run: &GlyphRunView<'_>, coords: &mut Vec<i16>) -> Face {
    let run = glyph_run.run();
    coords.clear();
    coords.extend_from_slice(run.normalized_coords());
    let sf = run.face();
    let coords_key = coords.iter().fold(0u64, |h, &c| h.wrapping_mul(31).wrapping_add(c as u16 as u64));
    Face { font: crate::fonts::blob::FontData::new(sf.blob.clone(), sf.index), size: run.font_size(), coords_key, skew: if sf.synthesis.skew().is_some() { SYNTHETIC_OBLIQUE } else { 0 }, bold: glyph_run.synth_bold(), baseline: glyph_run.baseline() }
}

#[cfg(test)]
#[path = "glyph_emit_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "glyph_emit/horizontal_tests.rs"]
mod horizontal_tests;
