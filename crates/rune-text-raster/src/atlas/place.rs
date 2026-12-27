//! Single-glyph placement, atlas key tags, quad emission, and ink-span flattening.

use rune_font::tags;

use super::fill::Residency;
use crate::raster::synthetic_bold;
use crate::raster::windfoil::{FaceKind, face_kind, resolve_font_ref};
use crate::*;

/// Positions a device pixel that the glyphs of a gliding box draw at down the screen
/// ([`TextSystem::set_glide`]): a glyph has at most this many masks for each x phase.
pub const GLIDE_PHASES: u8 = 4;

/// Owned, run-invariant resting-atlas state hoisted out of per-glyph emission loops
/// ([`crate::raster::RasterState::prepare_atlas_run`],
/// [`crate::raster::RasterState::push_glyph_atlas_run`]).
#[doc(hidden)]
pub struct ResolvedAtlasRun {
    smoothing: FontSmoothing,
    font_id: u64,
    font_index: u32,
    coords_key: u64,
    font_size: f32,
    size_bits: u32,
    key_tag: u8,
    skew: u8,
    bold: bool,
    direct_write: bool,
    windfoil: bool,
    cached_ink: Option<u32>,
    gamma: u8,
    dilation: u32,
    radius: f64,
    face_kind: Option<FaceKind>,
}

impl ResolvedAtlasRun {
    /// Scaled glyph size (`face.size * k`) in device pixels.
    #[inline]
    pub fn font_size(&self) -> f32 { self.font_size }

    /// Whether resting pens snap to Skia quarter pixels (`direct_write || windfoil`).
    #[inline]
    pub fn quarter_pens(&self) -> bool { self.direct_write || self.windfoil }
}

impl crate::raster::RasterState {
    /// Rasterizes (once) and appends one glyph at device position `at`, `k` times its size.
    #[allow(clippy::too_many_arguments)]
    pub fn push_glyph(
        &mut self,
        atlas: &mut Atlas,
        smoothing: FontSmoothing,
        face: &Face,
        coords: &[i16],
        glyph: u32,
        at: [f32; 2],
        k: f32,
        ink: u32,
        byte: u32,
        out: &mut Vec<GlyphQuad>,
    ) -> Placed {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        if crate::fonts::WEB_PLATFORM_TEXT || crate::fonts::platform_face::is(&face.font) {
            if let Some(effect) = self.glyph_effect {
                return self.push_platform_effect_glyph(atlas, face, glyph, at, k, ink, byte, effect, out);
            }
            return self.push_platform_glyph(atlas, face, glyph, at, k, ink, byte, out);
        }
        if let Some(effect) = self.glyph_effect {
            return self.push_effect_glyph(atlas, smoothing, face, coords, glyph, at, k, ink, byte, effect, out);
        }
        if self.emit == outline::Emit::Outline
            && let Some(placed) = self.push_outline(atlas, smoothing, face, coords, glyph, at, k, ink, byte, out)
        {
            return placed;
        }
        self.push_glyph_atlas(atlas, smoothing, face, coords, glyph, at, k, ink, byte, out)
    }

    /// Resolves run-invariant resting-atlas state once per glyph run for
    /// [`Self::push_glyph_atlas_run`]. Per-ink dilation/gamma buckets and `face_kinds` are populated
    /// lazily on first use (and refreshed whenever `ink` changes) so warm runs pay no extra lookups.
    #[doc(hidden)]
    #[inline]
    pub fn prepare_atlas_run(&mut self, smoothing: FontSmoothing, face: &Face, k: f32) -> ResolvedAtlasRun {
        let (font_id, font_index, font_size) = (face.font.data.id(), face.font.index, face.size * k);
        let direct_write = self.direct_write(smoothing);
        let windfoil = smoothing.look().is_some();
        let key_tag = self.glyph_key_tag(smoothing, direct_write);
        ResolvedAtlasRun {
            smoothing, font_id, font_index, coords_key: face.coords_key, font_size,
            size_bits: font_size.to_bits(), key_tag, skew: face.skew, bold: face.bold,
            direct_write, windfoil, cached_ink: None, gamma: 0, dilation: 0, radius: 0.0, face_kind: None,
        }
    }

    /// Atlas and colour-glyph placement path of [`Self::push_glyph`] after platform-face,
    /// `glyph_effect`, and `Emit::Outline` checks have already run.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn push_glyph_atlas(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, face: &Face, coords: &[i16], glyph: u32, at: [f32; 2], k: f32, ink: u32, byte: u32, out: &mut Vec<GlyphQuad>) -> Placed {
        let mut run = self.prepare_atlas_run(smoothing, face, k);
        let pen = place(at, run.font_size, self.glide, run.quarter_pens());
        self.push_glyph_atlas_run(atlas, &mut run, face, coords, glyph, at, pen, ink, byte, out)
    }

    /// Like [`Self::push_glyph_atlas`], reusing run-invariant state from [`Self::prepare_atlas_run`]
    /// and a precomputed `pen` (`([fx, fy], [subpx, subpy])`) matching [`place`] for `at`.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn push_glyph_atlas_run(&mut self, atlas: &mut Atlas, run: &mut ResolvedAtlasRun, face: &Face, coords: &[i16], glyph: u32, at: [f32; 2], pen: ([f32; 2], [u8; 2]), ink: u32, byte: u32, out: &mut Vec<GlyphQuad>) -> Placed {
        if crate::fonts::WEB_PLATFORM_TEXT {
            return Placed::Empty(pen.1);
        }
        let [gx, gy] = at;
        let ([fx, fy], [subpx, subpy]) = pen;
        let glide = self.glide;
        let (font, font_size, skew) = (&face.font, run.font_size, run.skew);
        let (direct_write, windfoil) = (run.direct_write, run.windfoil);
        if run.cached_ink != Some(ink) {
            run.cached_ink = Some(ink);
            if direct_write {
                run.gamma = self.windows.bucket(ink);
                run.dilation = u32::from(run.gamma) | (u32::from(self.tuning.contrast_key()) << 8);
            } else {
                let radius = self.apple.radius(ink, font_size) * self.dilation_weight(windfoil);
                run.radius = radius;
                run.dilation = (radius as f32).to_bits();
            }
        }
        let (radius, gamma) = (run.radius, run.gamma);
        let key = GlyphKey::new(
            run.font_id, run.font_index, glyph, run.size_bits, run.coords_key,
            subpx, subpy, run.dilation, run.key_tag, skew, run.bold,
        );
        let miss = rune_core::marks::counting() && !atlas.map.contains_key(&key);
        if miss {
            rune_core::marks::add("text.glyphs", 1);
        }
        let _raster = rune_core::marks::Timed::start("text.raster_ns", miss);
        let entry = match atlas.map.get(&key) {
            Some(e) => {
                let mask = e.mask();
                if let Some(a) = mask {
                    atlas.touch_mask(a);
                }
                mask
            }
            None => {
                let _glyph_atlas = crate::profile::TextStageScope::enter(crate::profile::TextStage::GlyphAtlas);
                // Colour glyphs sit on whole pixels and ignore emboldening and obliques.
                let color_key = key.for_color();
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.color_lookups += 1;
                }
                if !self.color_glyphs.is_empty() && let Some(c) = self.color_glyphs.get_mut(&color_key) {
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
                if windfoil && let Some(placed) = self.cached_mask(atlas, &key, face) {
                    return landed(placed, out);
                }
                let data = font.data.as_ref();
                let mut font_ref = None;
                let kind = match run.face_kind {
                    Some(kind) => kind,
                    None => {
                        let kind = match self.face_kinds.entry((run.font_id, run.font_index)) {
                            std::collections::hash_map::Entry::Occupied(occ) => *occ.get(),
                            std::collections::hash_map::Entry::Vacant(vac) => {
                                let Some(fr) = resolve_font_ref(&mut font_ref, data, run.font_index) else {
                                    return Placed::Other;
                                };
                                *vac.insert(face_kind(&fr))
                            }
                        };
                        run.face_kind = Some(kind);
                        kind
                    }
                };
                // `face_kind` returns `FaceKind::Color` whenever any of `COLR`/`CBDT`/`sbix`/`SVG `
                // is present; non-colour faces skip SFNT table probing and `FontRef` parsing here.
                if kind == FaceKind::Color {
                    let Some(fr) = resolve_font_ref(&mut font_ref, data, run.font_index) else {
                        return Placed::Other;
                    };
                    // A colour glyph an earlier launch saved: no paint.
                    let has_colr = fr.table_data(tags::COLR).is_some();
                    let has_bitmap = fr.table_data(tags::CBDT).is_some() || fr.table_data(tags::SBIX).is_some();
                    if (has_colr || has_bitmap) && let Some((pixels, at)) = self.cached_color(&color_key, face) {
                        let c = self.add_color_glyph(color_key, face, pixels, at);
                        out.push(c.quad(gx, gy, glide, ink, byte));
                        return Placed::Color(c);
                    }
                    // COLR v1 / v0 first, then embedded colour bitmaps (`sbix` / `CBDT`), and last
                    // an embedded `sbix` image only the platform's text system decodes (iOS's `emjc`
                    // emoji). A font without bitmaps is asked nothing more.
                    let color_image =
                        if has_colr { crate::raster::colr::rasterize(&fr, glyph, font_size, coords) } else { None }
                            .or_else(|| has_bitmap.then(|| crate::raster::bitmap::rasterize_color(&fr, glyph, font_size)).flatten())
                            .or_else(|| has_bitmap.then(|| crate::raster::color_glyph::platform(&mut self.color_faces, font, &fr, glyph, font_size)).flatten());
                    if let Some((pixels, at)) = color_image {
                        let c = self.add_color_glyph(color_key, face, pixels, at);
                        out.push(c.quad(gx, gy, glide, ink, byte));
                        return Placed::Color(c);
                    }
                }
                // Windfoil masks place their own entries (GPU-filled ones are queued, not uploaded).
                if windfoil {
                    self.note_mask_font(face);
                    if !matches!(kind, FaceKind::Color | FaceKind::Platform)
                        && let Some(placed) = self.windfoil_mask(atlas, run.smoothing, key, face, coords, font_size, ink, [subpx, subpy])
                    {
                        return landed(placed, out);
                    }
                }
                let Some(font_ref) = resolve_font_ref(&mut font_ref, data, run.font_index) else {
                    return Placed::Other;
                };
                let (phase_x, shift_y) = (subpx as f32 / coretext_match::PHASES, subpy as f32 / GLIDE_PHASES as f32);
                #[cfg(target_os = "windows")]
                let bgr = self.subpixel_order().is_bgr();
                #[cfg(target_os = "windows")]
                let placed = (direct_write && !face.bold)
                    .then(|| {
                        self.windows.rasterize(
                            atlas,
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
                                lcd: run.smoothing == FontSmoothing::ClearType,
                                bgr,
                            },
                        )
                    })
                    .flatten();
                #[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
                let placed = crate::raster::apple_hvgl::is_hvgl_only(&font_ref).then(|| {
                    let dilate = self.apple.resolve().dilate;
                    let smooth = dilate || run.smoothing == FontSmoothing::Windfoil;
                    // `GlyphKey::dilation` separates luminance buckets only while `apple.radius`
                    // dilates; when pinned unsmoothed, all inks share one key so keep white.
                    let lum = if dilate {
                        self.apple.bucket(ink)
                    } else {
                        crate::raster::macos::WHITE_BUCKET
                    };
                    use crate::raster::apple_hvgl::{HvglRaster, Job, rasterize_alpha};
                    match rasterize_alpha(
                        &mut self.hvgl_faces,
                        &Job {
                            blob: &font.data,
                            index: font.index,
                            font: &font_ref,
                            coords,
                            glyph,
                            ppem: font_size,
                            phase_x,
                            shift_y,
                            skew,
                            bold: face.bold,
                            smooth,
                            lum,
                        },
                    ) {
                        HvglRaster::Bitmap(data, at) => match atlas.put(at.width, at.height, &data, at.left, at.top) {
                            Some(g) => Rasterized::Placed(g),
                            None => Rasterized::Unplaced,
                        },
                        HvglRaster::Empty => Rasterized::Empty,
                        HvglRaster::Failed => Rasterized::Unplaced,
                    }
                });
                #[cfg(not(any(target_os = "windows", all(target_vendor = "apple", not(target_family = "wasm")))))]
                let placed = None;
                let placed = match placed {
                    Some(p) => p,
                    // Off Windfoil, synthetic bold draws from Skia's stroked outline, through its text gamma.
                    None if face.bold => {
                        let lum = direct_write.then_some(gamma);
                        synthetic_bold::with_mask(&font_ref, coords, glyph as u16, font_size, phase_x, shift_y, skew, |res| {
                            match res {
                                Some((data, at)) if at.width > 0 && at.height > 0 && data.iter().any(|&c| c != 0) => {
                                    if let Some(lum) = lum {
                                        let table = windows::skia_gamma::table_with_contrast(lum, self.windows.contrast());
                                        data.iter_mut().for_each(|c| *c = table[*c as usize]);
                                    }
                                    match atlas.put(at.width, at.height, data, at.left, at.top) {
                                        Some(g) => Rasterized::Placed(g),
                                        None => Rasterized::Unplaced,
                                    }
                                }
                                _ => Rasterized::Empty,
                            }
                        })
                    }
                    None => self.apple.rasterize(
                        atlas,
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
                        atlas.map.insert(key, Residency::Uploaded(g));
                        Some(g)
                    }
                    Rasterized::Empty => {
                        atlas.map.insert(key, Residency::Blank);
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
        at: rune_svg::Placement,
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
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    pub fn prewarm_platform_glyphs(&mut self, atlas: &mut Atlas, face: &Face, k: f32, reqs: &[(u32, f32)]) {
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
            if self.color_glyphs.contains_key(&key) || atlas.map.contains_key(&key) || !seen.insert(key) {
                continue;
            }
            keys.push(key);
            batch.push((glyph, size, f32::from(phase) / 4.0));
            if batch.len() >= max_per_chunk {
                for (k, img) in keys.drain(..).zip(crate::fonts::platform_face::rasterize_batch(&batch)) {
                    let _ = self.store_platform_image(atlas, k, img);
                }
                batch.clear();
            }
        }
        if batch.len() >= 2 {
            for (k, img) in keys.into_iter().zip(crate::fonts::platform_face::rasterize_batch(&batch)) {
                let _ = self.store_platform_image(atlas, k, img);
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    fn store_platform_image(
        &mut self,
        atlas: &mut Atlas,
        key: GlyphKey,
        img: Option<crate::fonts::platform_face::Image>,
    ) -> Option<Result<AtlasGlyph, ColorGlyph>> {
        let Some(mut image) = img else {
            atlas.map.insert(key, Residency::Blank);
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
        coretext_match::unbake_platform_mask_in_place(&mut image.data);
        match atlas.put(image.w, image.h, &image.data, image.left, image.top) {
            Some(a) => {
                atlas.map.insert(key, Residency::Uploaded(a));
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
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    #[allow(clippy::too_many_arguments)]
    fn push_platform_glyph(
        &mut self,
        atlas: &mut Atlas,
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
        if let Some(entry) = atlas.map.get(&key) {
            if let Some(a) = entry.mask() {
                atlas.touch_mask(a);
                out.push(atlas_quad(a, fx, fy, ink, byte));
            }
            return Placed::Other;
        }
        let img = crate::fonts::platform_face::image(glyph, size, f32::from(phase) / 4.0);
        match self.store_platform_image(atlas, key, img) {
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
    pub fn set_glide(&mut self, glide: [f32; 2]) {
        self.glide = glide;
    }
}

/// The glyph key tag of a DirectWrite mask (CoreGraphics' pipelines use the low bits).
pub const DIRECT_WRITE_KEY: u8 = 0x80;
/// The glyph key tag of a Windfoil mask (`windfoil.rs`), with the mode's number in its low bits
/// (`FontSmoothing::outline_key`).
pub use rune_text_types::raster::WINDFOIL_KEY;
/// Bit ORed into `GlyphKey::apple` (and `MaskEpochStamp::apple`) for BGR LCD masks so RGB and BGR
/// subpixel masks stay cached separately in the atlas, glyph run cache, and on-disk mask cache.
pub const SUBPIXEL_BGR_KEY: u8 = 0x20;

/// Per-run invariants for [`place`], hoisted out of tight glyph-emission loops while keeping
/// 0-ULP bit-exact parity with [`place`].
#[derive(Clone, Copy, Debug)]
pub struct RunPlacePlan {
    baseline: f32,
    steps: f32,
    phase_scale: f32,
    glide_x: f32,
    glide_y: f32,
    fy0: f32,
    subpy0: u8,
    skia: bool,
}

#[inline]
fn place_y(y: f32, glide_y: f32) -> (f32, u8) {
    let n = GLIDE_PHASES as f32;
    // Canonicalize `-0.0` to `+0.0` so negative sub-half pens (`-0.25`) under `-0.05` vs `0.0`
    // glides emit bit-identical `+0.0` coordinates across fresh and cached paths.
    let y = (y.round() * n + glide_y) + 0.0;
    let fy = (y / n).floor();
    let subpy = ((y - fy * n) as u8).min(GlyphKey::MAX_SUBPY);
    (fy, subpy)
}

impl RunPlacePlan {
    /// Precomputes the quantisation, glide, and baseline (`g.y == 0.0`) placement terms shared by
    /// every glyph in a run at device-pixel `baseline`, `ppem`, `glide`, and pen-rounding mode.
    #[inline]
    pub fn new(baseline: f32, ppem: f32, glide: [f32; 2], skia: bool) -> Self {
        let n = GLIDE_PHASES as f32;
        let (steps, phase_scale) = if skia {
            (0.0, 0.0)
        } else {
            let steps = coretext_match::quantisation_steps(ppem);
            (steps, coretext_match::PHASES / steps)
        };
        let glide_x = (glide[0] * n).round() * (coretext_match::PHASES / n);
        let glide_y = (glide[1] * n).round();
        let (fy0, subpy0) = place_y(baseline, glide_y);
        Self {
            baseline,
            steps,
            phase_scale,
            glide_x,
            glide_y,
            fy0,
            subpy0,
            skia,
        }
    }

    /// Places a glyph at device-pixel pen `at`, reusing the precomputed baseline `(fy0, subpy0)`
    /// when `at[1] == baseline`, with 0-ULP bit-exact parity against [`place`].
    #[inline]
    pub fn place(self, at: [f32; 2]) -> ([f32; 2], [u8; 2]) {
        let (fy, subpy) = if at[1] == self.baseline {
            (self.fy0, self.subpy0)
        } else {
            place_y(at[1], self.glide_y)
        };
        self.place_with_y(at[0], fy, subpy)
    }

    /// Places a glyph sitting directly on this plan's `baseline` (`g.y == 0.0`), skipping the
    /// per-glyph vertical round and floor.
    #[inline]
    pub fn place_baseline(self, x: f32) -> ([f32; 2], [u8; 2]) {
        self.place_with_y(x, self.fy0, self.subpy0)
    }

    #[inline]
    fn place_with_y(self, x: f32, fy: f32, subpy: u8) -> ([f32; 2], [u8; 2]) {
        let (rx, r_subpx) = if self.skia {
            windows::glyph_x(x)
        } else {
            // Keep `/ self.steps` instead of `* (1.0 / self.steps)`: `1.0 / 3.0` and `1.0 / 5.0`
            // are inexact in IEEE-754 f32 and can diverge from `coretext_match::glyph_x`.
            let qx = ((x * 256.0).round() / 256.0 * self.steps).floor() / self.steps;
            let fx = qx.floor();
            let phase = ((qx - fx) * self.steps).round();
            if phase >= self.steps {
                (fx + 1.0, 0)
            } else {
                (fx, (phase * self.phase_scale) as u8)
            }
        };
        let gx = rx * coretext_match::PHASES + r_subpx as f32 + self.glide_x;
        let fx = (gx / coretext_match::PHASES).floor();
        let subpx = ((gx - fx * coretext_match::PHASES) as u8).min(GlyphKey::MAX_SUBPX);
        ([fx, fy], [subpx, subpy])
    }
}

/// Where a glyph with its resting pen at `at` draws at `ppem` device px, gliding by `glide`: its
/// quad's whole-pixel pen and its x phase (sixtieths, [`coretext_match::PHASES`]) and y phase
/// ([`GLIDE_PHASES`] a pixel). Pens sit on CoreGraphics' subpixel steps, or on Skia's quarters
/// when `skia` (DirectWrite). Adding the quantised glide on top of the resting pen keeps each
/// glyph continuous at glide start/end and visits at most [`GLIDE_PHASES`] phases per axis.
pub fn place(at: [f32; 2], ppem: f32, glide: [f32; 2], skia: bool) -> ([f32; 2], [u8; 2]) {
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
pub enum Placed {
    Atlas(AtlasGlyph, [u8; 2]),
    Empty([u8; 2]),
    Color(ColorGlyph),
    Other,
}

/// The quad of atlas mask `a` for a pen at whole-pixel x `fx` and baseline `gy`.
pub fn atlas_quad(a: AtlasGlyph, fx: f32, gy: f32, ink: u32, byte: u32) -> GlyphQuad {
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
pub fn set_ink_spans(out: &mut Vec<(u32, u32, u32)>, spans: &[Span]) {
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
    rune_text_types::span::map::flatten_into(&input, out);
}

/// One glyph run's face, as the rasterizer needs it.
pub struct Face {
    pub font: crate::fonts::blob::FontData,
    pub size: f32,
    pub coords_key: u64,
    /// A face without italics leans by a fixed angle instead of 14°.
    pub skew: u8,
    /// Drawn in synthetic bold ([`synthetic_bold`]).
    pub bold: bool,
    pub baseline: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline]
    fn assert_same_bits(
        actual: ([f32; 2], [u8; 2]),
        expected: ([f32; 2], [u8; 2]),
        label: &str,
        skia: bool,
        ppem: f32,
        glide: [f32; 2],
        at: [f32; 2],
    ) {
        if actual.0[0].to_bits() != expected.0[0].to_bits()
            || actual.0[1].to_bits() != expected.0[1].to_bits()
            || actual.1 != expected.1
        {
            panic!(
                "{label} mismatch for skia={skia} ppem={ppem} glide={glide:?} at={at:?}: \
                 actual=([{:#010x}, {:#010x}], {:?}) expected=([{:#010x}, {:#010x}], {:?})",
                actual.0[0].to_bits(),
                actual.0[1].to_bits(),
                actual.1,
                expected.0[0].to_bits(),
                expected.0[1].to_bits(),
                expected.1,
            );
        }
    }

    #[test]
    fn run_place_plan_matches_place_bit_for_bit() {
        // Covers every CoreGraphics quantisation bucket (5, 4, 3, 2, 1 steps/px), boundaries
        // around 33.33 / N, non-power-of-two sizes, zero, negative, and NaN ppem.
        let ppems: &[f32] = &[
            -1.0,
            0.0,
            6.0,
            8.3,
            8.34,
            10.0,
            11.1,
            11.12,
            13.0,
            16.66,
            16.67,
            20.0,
            33.33,
            33.34,
            48.0,
            f32::NAN,
        ];
        let scales: &[f32] = &[1.0, 1.1, 1.25, 1.333_333_4, 1.5, 1.75, 2.0];
        let glides: &[[f32; 2]] = &[
            [0.0, 0.0],
            [-0.0, -0.0],
            [-0.05, -0.05],
            [0.125, -0.125],
            [-0.25, 0.25],
            [0.375, -0.375],
            [-0.5, 0.5],
        ];
        let baselines: &[f32] = &[-1024.0, -0.0, 0.0, 16.0];
        let y_offsets: &[f32] = &[0.0, -0.0, 0.25, -0.25, 0.5, -0.5, 3.0, -3.5];
        let key_xs: &[f32] = &[
            -300_000.25,
            -353.0 - 1.0 / 256.0,
            -1.0 / 3.0,
            -1.0 / 5.0,
            -1.0 / 256.0,
            -0.0,
            0.0,
            1.0 / 256.0,
            1.0 / 5.0,
            1.0 / 3.0,
            0.5,
            0.999,
            353.0 - 1.0 / 256.0,
            262_144.25,
            300_000.25,
            1.0e7,
        ];

        for &skia in &[false, true] {
            // Broad matrix across ppem, scale, glide, baseline, and boundary x values.
            for &ppem_base in ppems {
                for &scale in scales {
                    let ppem = ppem_base * scale;
                    for &glide in glides {
                        for &baseline in baselines {
                            let plan = RunPlacePlan::new(baseline, ppem, glide, skia);
                            for &x in key_xs {
                                let at = [x, baseline];
                                let expected = place(at, ppem, glide, skia);
                                assert_same_bits(
                                    plan.place(at),
                                    expected,
                                    "place",
                                    skia,
                                    ppem,
                                    glide,
                                    at,
                                );
                                assert_same_bits(
                                    plan.place_baseline(x),
                                    expected,
                                    "place_baseline",
                                    skia,
                                    ppem,
                                    glide,
                                    at,
                                );
                            }
                        }
                    }
                }
            }

            // Dense 1/256-px sweep covering every quantisation step count (5, 4, 3, 2, 1).
            for &ppem in &[6.0, 10.0, 14.0, 20.0, 40.0] {
                for &glide in &[[0.0, 0.0], [-0.05, -0.05], [0.25, -0.375]] {
                    let baseline = 16.0;
                    let plan = RunPlacePlan::new(baseline, ppem, glide, skia);
                    for i in -512..=512 {
                        let x = i as f32 / 256.0;
                        let at = [x, baseline];
                        let expected = place(at, ppem, glide, skia);
                        assert_same_bits(plan.place(at), expected, "dense", skia, ppem, glide, at);
                        assert_same_bits(
                            plan.place_baseline(x),
                            expected,
                            "dense_base",
                            skia,
                            ppem,
                            glide,
                            at,
                        );
                    }
                }
            }

            // Vertical offset parity (`y == 0.0`, `-0.0`, and `y != 0.0`).
            for &baseline in baselines {
                for &glide in glides {
                    let plan = RunPlacePlan::new(baseline, 14.0, glide, skia);
                    for &dy in y_offsets {
                        for &x in &[-1.25, -0.0, 0.0, 1.0 / 3.0, 12.75] {
                            let at = [x, baseline + dy];
                            assert_same_bits(
                                plan.place(at),
                                place(at, 14.0, glide, skia),
                                "y_offset",
                                skia,
                                14.0,
                                glide,
                                at,
                            );
                        }
                    }
                }
            }

            // Non-finite vertical coordinate bypasses the baseline shortcut.
            let plan = RunPlacePlan::new(f32::NAN, 14.0, [0.0, 0.0], skia);
            let actual = plan.place([1.25, 16.0]);
            assert_same_bits(
                actual,
                place([1.25, 16.0], 14.0, [0.0, 0.0], skia),
                "nan_baseline",
                skia,
                14.0,
                [0.0, 0.0],
                [1.25, 16.0],
            );
            let nan_y = plan.place([1.25, f32::NAN]);
            assert!(nan_y.0[1].is_nan());
        }
    }
}
