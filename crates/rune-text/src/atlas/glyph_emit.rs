//! Glyph emission: walking a laid-out paragraph's glyphs into atlas quads.
use super::fill::Residency;
use crate::raster::synthetic_bold;
use crate::*;

/// Positions a device pixel that the glyphs of a gliding box draw at down the screen
/// ([`TextSystem::set_glide`]): a glyph has at most this many masks for each x phase.
pub const GLIDE_PHASES: u8 = 4;

pub(super) fn first_line_in_band(layout: &Layout<Ink>, band_start: f32) -> usize {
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

impl TextSystem {
    /// Glyph quads for single-line `text` with its layout box's top-left at `origin` (device px).
    pub fn glyphs(&mut self, text: &str, style: TextStyle, scale: f32, origin: [f32; 2], out: &mut Vec<GlyphQuad>) {
        self.ink_spans.clear();
        let l = self.layout_rich(text, &[], style, scale, None);
        self.glyphs_for_layout(&l, scale, origin, false, out);
    }

    /// The 1-based span index whose colour applies at `byte` (0 for the element's own colour).
    /// `ink_spans` holds sorted, non-overlapping intervals (`set_ink_spans`), so forward glyph
    /// walks step `cursor` in O(1) and jumps fall back to binary search.
    #[inline]
    pub(super) fn ink_at(&self, byte: u32, cursor: &mut usize) -> u32 {
        let spans = self.ink_spans.as_slice();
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
        let spans = self.ink_spans.as_slice();
        let i = spans.partition_point(|&(a, _, _)| a <= byte);
        if i == 0 {
            *cursor = 0;
            return 0;
        }
        *cursor = i - 1;
        let (_, b, ink) = spans[i - 1];
        if byte < b { ink } else { 0 }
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
        band: std::ops::Range<f32>,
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
        &mut self, layout: &Layout<Ink>, line_range: std::ops::Range<usize>, origin: [f32; 2],
        k: f32, bytes: bool, out: &mut Vec<GlyphQuad>,
    ) {
        self.glyphs_in_lines_with_offsets(layout, line_range, origin, k, bytes, out, None);
    }

    /// Translate each cluster by `offset(line, byte)` layout px after positioning
    /// its resting pen. `place` splits the combined motion into pixels and mask
    /// phases; translating a finished mask would lose the fraction.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_lines_with_offsets(
        &mut self, layout: &Layout<Ink>, line_range: std::ops::Range<usize>, origin: [f32; 2], k: f32,
        bytes: bool, out: &mut Vec<GlyphQuad>, offset: Option<&dyn Fn(&parley::Line<'_, Ink>, u32) -> [f32; 2]>,
    ) {
        let glide = self.glide;
        let end = line_range.end.min(layout.len());
        let start = line_range.start.min(end);
        if start >= end { return; }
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
                    if platform { return ([at[0] + dx, at[1] + dy], glide); }
                    (at, [glide[0] + dx, glide[1] + dy])
                };
                #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
                if self.glyph_effect.is_none() && platform {
                    let mut pre_rel = glyph_run.offset();
                    let mut pre_reqs: Vec<(u32, f32)> = Vec::new();
                    for (index, g) in glyph_run.glyphs().enumerate() {
                        let byte = table.get(gi + index).copied().unwrap_or(0);
                        let (pen, _) = position([pen_x(pre_rel, g.x), baseline], byte);
                        pre_reqs.push((g.id, pen[0]));
                        pre_rel += g.advance;
                    }
                    self.prewarm_platform_glyphs(&face, k, &pre_reqs);
                }
                let mut rel = glyph_run.offset();
                for g in glyph_run.glyphs() {
                    let cluster_byte = if need_bytes {
                        let b = table.get(gi).copied().unwrap_or(0);
                        gi += 1;
                        b
                    } else { 0 };
                    let ink = if self.ink_spans.is_empty() { 0 } else { self.ink_at(cluster_byte, &mut cursor) };
                    let byte = if bytes { cluster_byte } else { 0 };
                    let gy = mark_y.next_y(&glyph_run, g);
                    let (at, motion) = position([pen_x(rel, g.x), baseline + gy * k], cluster_byte);
                    if offset.is_some() { self.glide = motion; }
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
            let ink = if self.ink_spans.is_empty() { 0 } else { self.ink_at(slot.byte, &mut cursor) };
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
        let ink = if self.ink_spans.is_empty() { 0 } else { self.ink_at(0, &mut cursor) };
        for g in &run.glyphs[glyphs] {
            let face = &run.faces[g.face as usize];
            let baseline = (origin[1] + face.face.baseline * k).round();
            let pen =
                if k == 1.0 { [origin[0] + g.x, baseline + g.y] } else { [origin[0] + g.x * k, baseline + g.y * k] };
            self.push_glyph(&face.face, &face.coords, g.id, pen, k, ink, at as u32, out);
        }
    }

    /// Rasterizes (once) and appends one glyph at device position `at`, `k` times its size.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_glyph(
        &mut self,
        face: &Face,
        coords: &[i16],
        glyph: u32,
        at: [f32; 2],
        k: f32,
        ink: u32,
        byte: u32,
        out: &mut Vec<GlyphQuad>,
    ) -> Placed {
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        if crate::fonts::platform_face::is(&face.font) {
            if let Some(effect) = self.glyph_effect {
                return self.push_platform_effect_glyph(face, glyph, at, k, ink, byte, effect, out);
            }
            return self.push_platform_glyph(face, glyph, at, k, ink, byte, out);
        }
        if let Some(effect) = self.glyph_effect {
            return self.push_effect_glyph(face, coords, glyph, at, k, ink, byte, effect, out);
        }
        if self.emit == outline::Emit::Outline
            && let Some(placed) = self.push_outline(face, coords, glyph, at, k, ink, byte, out)
        {
            return placed;
        }
        let [gx, gy] = at;
        let glide = self.glide;
        let (font, font_size, skew) = (&face.font, face.size * k, face.skew);
        let direct_write = self.direct_write();
        let windfoil = self.smoothing.look().is_some();
        let radius = if direct_write {
            0.0
        } else {
            self.apple.radius(ink, font_size) * if windfoil { outline::TEXT_WEIGHT } else { 1.0 }
        };
        let gamma = self.windows.bucket(ink);
        let ([fx, fy], [subpx, subpy]) = place(at, font_size, self.glide, direct_write || windfoil);
        let key = GlyphKey::new(
            font.data.id(),
            font.index,
            glyph,
            font_size.to_bits(),
            face.coords_key,
            subpx,
            subpy,
            if direct_write { gamma as u32 } else { (radius as f32).to_bits() },
            self.glyph_key_tag(direct_write),
            skew,
            face.bold,
        );
        let miss = rune_core::marks::counting() && !self.atlas.map.contains_key(&key);
        if miss {
            rune_core::marks::add("text.glyphs", 1);
        }
        let _raster = rune_core::marks::Timed::start("text.raster_ns", miss);
        let entry = match self.atlas.map.get(&key) {
            Some(e) => {
                let mask = e.mask();
                if let Some(a) = mask {
                    self.atlas.touch_mask(a);
                }
                mask
            }
            None => {
                let _glyph_atlas = crate::profile::TextStageScope::enter(crate::profile::TextStage::GlyphAtlas);
                // Colour glyphs sit on whole pixels and ignore emboldening and obliques.
                let color_key = key.for_color();
                #[cfg(test)]
                {
                    self.color_lookups += 1;
                }
                if let Some(c) = self.color_glyphs.get_mut(&color_key) {
                    c.used = true;
                    let c = *c;
                    out.push(c.quad(gx, gy, glide, ink, byte));
                    return Placed::Color(c);
                }
                let landed = |placed: Rasterized, out: &mut Vec<GlyphQuad>| match placed {
                    Rasterized::Placed(a) => {
                        out.push(atlas_quad(a, fx, fy, ink, byte));
                        Placed::Atlas(a, [subpx, subpy])
                    }
                    Rasterized::Empty => Placed::Empty([subpx, subpy]),
                    Rasterized::Unplaced => {
                        rune_core::marks::text_missed();
                        Placed::Other
                    }
                };
                // A mask an earlier launch saved: no colour check, outline or fill.
                if windfoil && let Some(placed) = self.cached_mask(&key, face) {
                    return landed(placed, out);
                }
                let Ok(font_ref) = FontRef::from_index(font.data.as_ref(), font.index) else {
                    return Placed::Other;
                };
                // A colour glyph an earlier launch saved: no paint.
                let has_table = |t: &[u8; 4]| font_ref.table_data(skrifa::Tag::new(t)).is_some();
                let has_colr = has_table(b"COLR");
                let has_bitmap = has_table(b"CBDT") || has_table(b"sbix");
                let color_font = has_colr || has_bitmap;
                if color_font && let Some((pixels, at)) = self.cached_color(&color_key, face) {
                    let c = self.add_color_glyph(color_key, face, pixels, at);
                    out.push(c.quad(gx, gy, glide, ink, byte));
                    return Placed::Color(c);
                }
                // COLR v1 / v0 first, then embedded colour bitmaps (`sbix` / `CBDT`), and last
                // an embedded `sbix` image only the platform's text system decodes (iOS's `emjc`
                // emoji). A font without bitmaps is asked nothing more.
                let color_image =
                    if has_colr { crate::raster::colr::rasterize(&font_ref, glyph, font_size, coords) } else { None }
                        .or_else(|| {
                            has_bitmap
                                .then(|| crate::raster::bitmap::rasterize_color(&font_ref, glyph, font_size))
                                .flatten()
                        })
                        .or_else(|| {
                            has_bitmap
                                .then(|| {
                                    crate::raster::color_glyph::platform(
                                        &mut self.color_faces,
                                        font,
                                        &font_ref,
                                        glyph,
                                        font_size,
                                    )
                                })
                                .flatten()
                        });
                if let Some((pixels, at)) = color_image {
                    let c = self.add_color_glyph(color_key, face, pixels, at);
                    out.push(c.quad(gx, gy, glide, ink, byte));
                    return Placed::Color(c);
                }
                // Windfoil masks place their own entries (GPU-filled ones are queued, not uploaded).
                if windfoil {
                    self.note_mask_font(face);
                    if let Some(placed) = self.windfoil_mask(key, face, coords, font_size, ink, [subpx, subpy]) {
                        return landed(placed, out);
                    }
                }
                let (phase_x, shift_y) = (subpx as f32 / coretext_match::PHASES, subpy as f32 / GLIDE_PHASES as f32);
                #[cfg(target_os = "windows")]
                let bgr = self.subpixel_order().is_bgr();
                #[cfg(target_os = "windows")]
                let placed = (direct_write && !face.bold)
                    .then(|| {
                        self.windows.rasterize(
                            &mut self.atlas,
                            &windows::Job {
                                font: &font_ref,
                                blob: &font.data,
                                key: (key.font, key.index(), key.coords),
                                coords,
                                glyph: glyph as u16,
                                ppem: font_size,
                                phase_x,
                                shift_y,
                                skew,
                                lum: gamma,
                                lcd: self.smoothing == FontSmoothing::ClearType,
                                bgr,
                            },
                        )
                    })
                    .flatten();
                #[cfg(not(target_os = "windows"))]
                let placed = None;
                let placed = match placed {
                    Some(p) => p,
                    // Off Windfoil, synthetic bold draws from Skia's stroked outline, through its text gamma.
                    None if face.bold => {
                        let lum = direct_write.then_some(gamma);
                        match synthetic_bold::mask(&font_ref, coords, glyph as u16, font_size, phase_x, shift_y, skew) {
                            Some((mut data, at)) if at.width > 0 && at.height > 0 && data.iter().any(|&c| c != 0) => {
                                if let Some(lum) = lum {
                                    let table = windows::skia_gamma::table(lum);
                                    data.iter_mut().for_each(|c| *c = table[*c as usize]);
                                }
                                match self.atlas.put(at.width, at.height, &data, at.left, at.top) {
                                    Some(g) => Rasterized::Placed(g),
                                    None => Rasterized::Unplaced,
                                }
                            }
                            _ => Rasterized::Empty,
                        }
                    }
                    None => self.apple.rasterize(
                        &mut self.atlas,
                        macos::smoothing::Job {
                            font: &font_ref,
                            key: (key.font, key.index(), key.coords),
                            coords,
                            glyph: glyph as u16,
                            ppem: font_size,
                            phase_x,
                            shift_y,
                            radius,
                            skew,
                        },
                    ),
                };
                match placed {
                    Rasterized::Placed(g) => {
                        self.atlas.map.insert(key, Residency::Uploaded(g));
                        Some(g)
                    }
                    Rasterized::Empty => {
                        self.atlas.map.insert(key, Residency::Blank);
                        None
                    }
                    Rasterized::Unplaced => {
                        rune_core::marks::text_missed();
                        return Placed::Other;
                    }
                }
            }
        };
        match entry {
            Some(a) => {
                out.push(atlas_quad(a, fx, fy, ink, byte));
                Placed::Atlas(a, [subpx, subpy])
            }
            None => Placed::Empty([subpx, subpy]),
        }
    }

    /// Keeps colour glyph `key`'s image, painted now or saved by an earlier launch, and notes its
    /// font so the cross-launch cache can name it by its bytes.
    fn add_color_glyph(
        &mut self,
        key: GlyphKey,
        face: &Face,
        pixels: rune_image::pixels::Pixels,
        at: zeno::Placement,
    ) -> ColorGlyph {
        self.note_mask_font(face);
        self.color_bytes = self.color_bytes.saturating_add((at.width as usize) * (at.height as usize) * 4);
        self.sync_color_gauge();
        self.color_pixels.push(pixels);
        self.color_used.push(true);
        self.color_placed += 1;
        let index = self.color_pixels.len() as u32;
        let c = ColorGlyph { index, used: true, left: at.left, top: at.top, w: at.width, h: at.height };
        self.color_glyphs.insert(key, c);
        c
    }

    /// Pre-warms uncached browser fallback glyphs in a single batched canvas-strip readback
    /// (`platform_face::rasterize_batch`) so multi-glyph runs pay one `getImageData` instead of N.
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    pub(super) fn prewarm_platform_glyphs(&mut self, face: &Face, k: f32, reqs: &[(u32, f32)]) {
        const MAX_BATCH_GLYPHS: usize = 128;
        const MAX_BATCH_BYTES: usize = 2 * 1024 * 1024;
        if reqs.len() < 2 {
            return;
        }
        let size = face.size * k;
        let est_glyph_bytes = ((size.ceil().max(1.0) as usize + 4).saturating_pow(2)).saturating_mul(4);
        let max_per_chunk = (MAX_BATCH_BYTES / est_glyph_bytes.max(1)).clamp(1, MAX_BATCH_GLYPHS);
        let size_bits = size.to_bits();
        let font_id = face.font.data.id();
        let font_index = face.font.index;
        let mut seen: FxHashSet<GlyphKey> = FxHashSet::default();
        let mut keys: Vec<GlyphKey> = Vec::new();
        let mut batch: Vec<(u32, f32, f32)> = Vec::new();
        for &(glyph, x) in reqs {
            let quarters = (x * 4.0).round();
            let fx = (quarters / 4.0).floor();
            let phase = ((quarters - fx * 4.0) as u8).min(3);
            let key = GlyphKey::new(font_id, font_index, glyph & GlyphKey::MAX_GLYPH, size_bits, u64::from(glyph >> 24), phase, 0, 0, 0, 0, false);
            if self.color_glyphs.contains_key(&key) || self.atlas.map.contains_key(&key) || !seen.insert(key) {
                continue;
            }
            keys.push(key);
            batch.push((glyph, size, f32::from(phase) / 4.0));
            if batch.len() >= max_per_chunk {
                for (k, img) in keys.drain(..).zip(crate::fonts::platform_face::rasterize_batch(&batch)) {
                    let _ = self.store_platform_image(k, img);
                }
                batch.clear();
            }
        }
        if batch.len() >= 2 {
            for (k, img) in keys.into_iter().zip(crate::fonts::platform_face::rasterize_batch(&batch)) {
                let _ = self.store_platform_image(k, img);
            }
        }
    }

    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    fn store_platform_image(
        &mut self,
        key: GlyphKey,
        img: Option<crate::fonts::platform_face::Image>,
    ) -> Option<Result<AtlasGlyph, ColorGlyph>> {
        let Some(image) = img else {
            self.atlas.map.insert(key, Residency::Blank);
            return None;
        };
        if image.color {
            self.color_bytes = self.color_bytes.saturating_add(image.data.len());
            self.sync_color_gauge();
            let pixels = rune_image::pixels::Pixels::new();
            pixels.set(image.w, image.h, image.data);
            self.color_pixels.push(pixels);
            self.color_used.push(true);
            self.color_placed += 1;
            let c = ColorGlyph {
                index: self.color_pixels.len() as u32,
                used: true,
                left: image.left,
                top: image.top,
                w: image.w,
                h: image.h,
            };
            self.color_glyphs.insert(key, c);
            return Some(Err(c));
        }
        match self.atlas.put(image.w, image.h, &image.data, image.left, image.top) {
            Some(a) => {
                self.atlas.map.insert(key, Residency::Uploaded(a));
                Some(Ok(a))
            }
            None => {
                rune_core::marks::text_missed();
                None
            }
        }
    }

    /// A glyph of the browser's face (`platform_face`): the unit it carries drawn on the page's
    /// canvas once per size and quarter-pixel phase, into the atlas (text) or as a colour image
    /// (emoji). Asked for again each frame, as the glyph cache's phases are CoreGraphics'.
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    #[allow(clippy::too_many_arguments)]
    fn push_platform_glyph(
        &mut self,
        face: &Face,
        glyph: u32,
        at: [f32; 2],
        k: f32,
        ink: u32,
        byte: u32,
        out: &mut Vec<GlyphQuad>,
    ) -> Placed {
        let size = face.size * k;
        let quarters = (at[0] * 4.0).round();
        let fx = (quarters / 4.0).floor();
        let phase = ((quarters - fx * 4.0) as u8).min(3);
        let fy = at[1].round();
        // Browser platform glyphs have no variation coords; stash bits 24..32 in `coords` so IDs past 2^24 never alias.
        let key = GlyphKey::new(
            face.font.data.id(),
            face.font.index,
            glyph & GlyphKey::MAX_GLYPH,
            size.to_bits(),
            u64::from(glyph >> 24),
            phase,
            0,
            0,
            0,
            0,
            false,
        );
        if let Some(c) = self.color_glyphs.get_mut(&key) {
            c.used = true;
            out.push(c.quad(fx, fy, self.glide, ink, byte));
            return Placed::Other;
        }
        if let Some(entry) = self.atlas.map.get(&key) {
            if let Some(a) = entry.mask() {
                self.atlas.touch_mask(a);
                out.push(atlas_quad(a, fx, fy, ink, byte));
            }
            return Placed::Other;
        }
        let img = crate::fonts::platform_face::image(glyph, size, f32::from(phase) / 4.0);
        match self.store_platform_image(key, img) {
            Some(Ok(a)) => out.push(atlas_quad(a, fx, fy, ink, byte)),
            Some(Err(c)) => out.push(c.quad(fx, fy, self.glide, ink, byte)),
            None => {}
        }
        Placed::Other
    }

    /// Moves the glyphs placed from here on by `glide` device px (`[x, y]`, each within half a
    /// pixel), in at least [`GLIDE_PHASES`] steps a pixel on any gliding axis. Pixel snapping
    /// glides a moving box between pixels; its text lays out from the box's nearest whole pixel on
    /// `y` and passes the rest here, so the words move with the box instead of a pixel at a time.
    /// `[0.0; 2]`, the default, places glyphs as text at rest.
    #[doc(hidden)]
    pub fn set_glide(&mut self, glide: [f32; 2]) {
        self.glide = glide;
    }
}

/// The glyph key tag of a DirectWrite mask (CoreGraphics' pipelines use the low bits).
pub(crate) const DIRECT_WRITE_KEY: u8 = 0x80;
/// The glyph key tag of a Windfoil mask (`windfoil.rs`), with the mode's number in its low bits
/// (`FontSmoothing::outline_key`).
pub(crate) const WINDFOIL_KEY: u8 = 0x40;
/// Bit ORed into `GlyphKey::apple` (and `GlyphCache` keys) for BGR LCD masks so RGB and BGR
/// subpixel masks stay cached separately in the atlas, glyph run cache, and on-disk mask cache.
pub(crate) const SUBPIXEL_BGR_KEY: u8 = 0x20;

/// Where a glyph with its resting pen at `at` draws at `ppem` device px, gliding by `glide`: its
/// quad's whole-pixel pen and its x phase (sixtieths, [`coretext_match::PHASES`]) and y phase
/// ([`GLIDE_PHASES`] a pixel). Pens sit on CoreGraphics' subpixel steps, or on Skia's quarters
/// when `skia` (DirectWrite). Adding the quantised glide on top of the resting pen keeps each
/// glyph continuous at glide start/end and visits at most [`GLIDE_PHASES`] phases per axis.
pub(crate) fn place(at: [f32; 2], ppem: f32, glide: [f32; 2], skia: bool) -> ([f32; 2], [u8; 2]) {
    let (rx, r_subpx) = if skia { windows::glyph_x(at[0]) } else { coretext_match::glyph_x(at[0], ppem) };
    let n = GLIDE_PHASES as f32;
    let gx = rx * coretext_match::PHASES + r_subpx as f32 + (glide[0] * n).round() * (coretext_match::PHASES / n);
    let fx = (gx / coretext_match::PHASES).floor();
    let subpx = ((gx - fx * coretext_match::PHASES) as u8).min(GlyphKey::MAX_SUBPX);
    // Canonicalize `-0.0` to `+0.0` so negative sub-half pens (`-0.25`) under `-0.05` vs `0.0`
    // glides emit bit-identical `+0.0` coordinates across fresh and cached paths.
    let y = (at[1].round() * n + (glide[1] * n).round()) + 0.0;
    let fy = (y / n).floor();
    let subpy = ((y - fy * n) as u8).min(GlyphKey::MAX_SUBPY);
    ([fx, fy], [subpx, subpy])
}

/// What [`TextSystem::push_glyph`] drew: an atlas mask or nothing at an x and y phase, a colour
/// glyph slot valid while `TextSystem::color_epoch` holds, or a quad it must ask for again.
pub(crate) enum Placed {
    Atlas(AtlasGlyph, [u8; 2]),
    Empty([u8; 2]),
    Color(ColorGlyph),
    Other,
}

/// The quad of atlas mask `a` for a pen at whole-pixel x `fx` and baseline `gy`.
pub(crate) fn atlas_quad(a: AtlasGlyph, fx: f32, gy: f32, ink: u32, byte: u32) -> GlyphQuad {
    // A subpixel mask is three texels a pixel.
    let w = if a.lcd { u32::from(a.w) / 3 } else { u32::from(a.w) };
    GlyphQuad {
        rect: [fx + f32::from(a.left), (gy.round() - f32::from(a.top)) + 0.0, w as f32, f32::from(a.h)],
        uv: [f32::from(a.x), (u32::from(a.page) * ATLAS_SIZE + u32::from(a.y)) as f32],
        ink,
        byte,
        color: 0,
        outline: None,
        lcd: a.lcd,
    }
}

/// Records coloured spans from `spans` into `out` as sorted, non-overlapping `(start, end, ink)`
/// intervals where later spans win. Spans from `El` are already sorted and disjoint, so the
/// common case is one linear pass with no allocation or sort.
pub(crate) fn set_ink_spans(out: &mut Vec<(u32, u32, u32)>, spans: &[Span]) {
    out.clear();
    let mut disjoint = true;
    let mut last_end = 0u32;
    for (i, s) in spans.iter().enumerate() {
        if s.start < s.end && s.color.is_some() {
            let Some(ink) = i.checked_add(1).and_then(|n| u32::try_from(n).ok()) else {
                break;
            };
            if s.start < last_end {
                disjoint = false;
            }
            last_end = last_end.max(s.end);
            out.push((s.start, s.end, ink));
        }
    }
    if disjoint || out.len() <= 1 {
        return;
    }
    let input = std::mem::take(out);
    crate::layout::span_map::flatten_into(&input, out);
}

/// For each glyph that `line.items()`'s `GlyphRun`s yield on `line`, in visual order, the
/// start byte of the cluster it was shaped in (the first byte of a ligature).
pub(super) fn line_glyph_bytes<B: parley::Brush>(line: &parley::Line<'_, B>, out: &mut Vec<u32>) {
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

/// One glyph run's face, as the rasterizer needs it.
pub(crate) struct Face {
    pub(crate) font: parley::FontData,
    pub(crate) size: f32,
    pub(crate) coords_key: u64,
    /// A face without italics leans by a fixed angle instead of fontique's 14°.
    pub(crate) skew: u8,
    /// Drawn in synthetic bold ([`synthetic_bold`]).
    pub(crate) bold: bool,
    pub(crate) baseline: f32,
}

impl Face {
    /// The face of `glyph_run`; its normalized coordinates go to `coords`.
    pub(crate) fn of(glyph_run: &parley::GlyphRun<'_, Ink>, coords: &mut Vec<i16>) -> Face {
        let run = glyph_run.run();
        coords.clear();
        coords.extend(run.normalized_coords().iter().map(|c| c.to_bits()));
        Face {
            font: run.font().clone(),
            size: run.font_size(),
            coords_key: coords.iter().fold(0u64, |h, &c| h.wrapping_mul(31).wrapping_add(c as u16 as u64)),
            skew: if run.synthesis().skew().is_some() { SYNTHETIC_OBLIQUE } else { 0 },
            bold: glyph_run.style().brush.0 & synthetic_bold::SYNTHETIC_BOLD != 0,
            baseline: glyph_run.baseline(),
        }
    }
}

#[cfg(test)]
#[path = "glyph_emit_tests.rs"]
mod tests;
