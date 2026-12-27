//! `FontSmoothing::Windfoil` and the other modes drawn from outlines ([`FontSmoothing::look`]):
//! glyphs from their outlines. Text at rest draws atlas masks the GPU
//! fills with Windfoil's coverage (`atlas_fill.rs`; the CPU fills them the same way before a
//! renderer can), and text whose scale moves draws the same coverage straight from the outline
//! store, on the pen its mask would sit at, so the two meet exactly when it lands.

use rune_font::{FontRef, tags};

use super::{RasterState, synthetic_bold};
use crate::*;
use crate::atlas::fill::{Fill, Residency};
use crate::atlas::place::{GLIDE_PHASES, Placed};

mod cold;

pub use cold::{GpuMaskScratch, reconstruct_gpu_mask_with_scratch};

/// What a face is, for drawing it from outlines.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FaceKind {
    Plain,
    /// It has colour glyphs, which outlines can't draw.
    Color,
    /// It uses a platform-only glyph table (such as `hvgl`), which outlines can't draw.
    Platform,
    /// Its `OS/2` ranges claim Han, kana or Hangul.
    Cjk,
    /// It carries TrueType hints (a font program, `fpgm`).
    Hinted,
}

/// Rest ppem up to which CJK faces draw their TrueType-hinted outlines.
const CJK_HINT_MAX: f32 = 24.0;
/// 100% DPI (11-16 ppem) keeps `Mono` for #9281; 125%/150% HiDPI (16.5-24 ppem) uses ClearType `SmoothLcd` vertical hinting because `msyh.ttc` drops into 1-bit bi-level GDI `DELTAP` / 1 px stem mode without `GETINFO` ClearType flags.
const CJK_MONO_HINT_MAX: f32 = 16.0;
/// The text weight of hinted CJK: half CoreText's dilation. Hinted strokes sit on whole pixels,
/// and a full dilation spills each one into the next pixel, which greys dense ideographs.
const CJK_WEIGHT: f64 = 0.5;

/// What the outline store holds for a glyph.
enum Found {
    /// Its record, and whether its TrueType hints fitted it to the pixel grid.
    Draws(outline::Glyph, bool),
    /// Nothing to draw (a space).
    Blank,
    /// Outlines can't draw it (a colour face, a full store): it takes the other rasterisers.
    Elsewhere,
}

#[derive(Clone, Copy)]
enum RunLook {
    Ready { ink: u32, radius: f32, hint_id: u32 },
    /// CoreGraphics hint values computed from `FontRef` in `prepare_outline_run`, waiting to be
    /// interned into `atlas.outlines` on the first drawn glyph so blank-only runs leave it untouched.
    PendingCg { ink: u32, radius: f32, values: [f64; 11] },
}

/// Owned, run-invariant `Emit::Outline` state hoisted out of the per-glyph loop.
#[doc(hidden)]
pub struct ResolvedOutlineRun {
    smoothing: FontSmoothing,
    font_id: u64,
    index: u32,
    coords_key: u64,
    skew: u8,
    ppem: f32,
    hinting: outline::Hinting,
    hinted_key: u64,
    tt_hinted: bool,
    quarters: bool,
    whole_pens: bool,
    coverage: u32,
    look: RunLook,
}

impl RasterState {
    /// Whether moving text draws from its outlines: in a mode drawn from them, when the active
    /// renderer can evaluate per-pixel outlines (`Support::Untried` or `Support::Drawn`).
    pub fn draws_outlines(&self, atlas: &Atlas, smoothing: FontSmoothing) -> bool {
        smoothing.look().is_some() && atlas.outlines.support().draws_outlines()
    }

    /// Keeps `node` in `RasterPath::Moving` for this frame when `PaintKeep` reuses its
    /// outline-glyph instances without re-running [`Self::begin_text`].
    pub fn keep_outline_moving(&mut self, atlas: &Atlas, smoothing: FontSmoothing, node: u64) {
        if self.draws_outlines(atlas, smoothing) {
            self.paths.keep_moving(node);
        }
    }

    /// Whether pens sit on quarter pixels (Skia's) rather than CoreGraphics' steps.
    pub fn quarter_pens(&mut self, smoothing: FontSmoothing) -> bool {
        self.direct_write(smoothing) || smoothing.look().is_some()
    }

    /// Whether glyphs in this mode sit on whole-pixel pens: a TrueType-hinted outline's
    /// (`tt_hinted`), or every glyph's in a mode that keeps whole pens.
    fn whole_pens(&self, smoothing: FontSmoothing, tt_hinted: bool) -> bool {
        tt_hinted || smoothing.look().is_some_and(|l| l.whole_pens)
    }

    /// Steps text `node`'s raster path for this frame (`moving`: its scale moves) and draws the
    /// glyphs placed next its way; what the step asks the painter to do.
    pub fn begin_text(&mut self, atlas: &Atlas, smoothing: FontSmoothing, node: u64, moving: bool) -> rune_core::machine::Effects<outline::PathEffect> {
        let frame = if moving && self.draws_outlines(atlas, smoothing) { outline::Frame::Moving } else { outline::Frame::Resting };
        let (path, effects) = self.paths.step(node, frame);
        self.emit = if self.draws_outlines(atlas, smoothing) { path.emit() } else { outline::Emit::Atlas };
        effects
    }

    /// Draws the glyphs placed from here on `emit`'s way, until the next text.
    pub fn set_emit(&mut self, emit: outline::Emit) {
        self.emit = emit;
    }

    pub fn emit(&self) -> outline::Emit { self.emit }

    /// How glyphs that move outside a text's own path draw (a text flight's).
    pub fn moving_emit(&self, atlas: &Atlas, smoothing: FontSmoothing) -> outline::Emit {
        if self.draws_outlines(atlas, smoothing) { outline::Emit::Outline } else { outline::Emit::Atlas }
    }

    /// Resolves `outline::Hinting` for `(face_key, smoothing, ppem)`, parsing `FontRef` lazily into
    /// `font_ref` only on metadata cache misses (`face_kinds` or non-macOS `gasp`). Returns `None`
    /// for invalid fonts or [`FaceKind::Color`] / [`FaceKind::Platform`] faces.
    fn resolve_outline_hint<'a>(&mut self, font_ref: &mut Option<FontRef<'a>>, smoothing: FontSmoothing, data: &'a [u8], face_key: (u64, u32), ppem: f32) -> Option<outline::Hinting> {
        let kind = match self.face_kinds.entry(face_key) {
            std::collections::hash_map::Entry::Occupied(occ) => *occ.get(),
            std::collections::hash_map::Entry::Vacant(vac) => *vac.insert(face_kind(&resolve_font_ref(font_ref, data, face_key.1)?)),
        };
        if matches!(kind, FaceKind::Color | FaceKind::Platform) {
            return None;
        }
        outline_hinting_with(smoothing, kind, ppem, || {
            #[cfg(not(target_os = "macos"))]
            { gasp_cache::grid_fits(face_key, ppem, || resolve_font_ref(font_ref, data, face_key.1)) }
            #[cfg(target_os = "macos")]
            { Some(false) }
        })
    }

    /// `glyph`'s outline record at `ppem`, building it the first time. A CJK face at small sizes
    /// takes its TrueType-hinted outline (`SmoothLcd` in subpixel modes or above
    /// `CJK_MONO_HINT_MAX`, `Mono` at smaller grayscale sizes): dense ideographs blur without it.
    /// A mode that autohints takes the light-autohinted outline at `ppem` for every face.
    fn find_outline(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, face: &Face, coords: &[i16], glyph: u32, ppem: f32) -> (Found, outline::Hinting) {
        let (font, skew) = (&face.font, face.skew);
        let face_key = (font.data.id(), font.index);
        let data = font.data.as_ref();
        let mut font_ref = None;
        let Some(hint) = self.resolve_outline_hint(&mut font_ref, smoothing, data, face_key, ppem) else {
            return (Found::Elsewhere, outline::Hinting::None);
        };
        self.note_mask_font(face);
        if !coords.is_empty() {
            self.outline_coords
                .entry((face_key.0, face_key.1, face.coords_key))
                .or_insert_with(|| coords.into());
        }
        let key = outline::Key { font: face_key.0, index: face_key.1, glyph, coords: face.coords_key, skew, hinted: hint.key() };
        let raw = match atlas.outlines.cached_glyph(&key) {
            Some(found) => found,
            None => {
                let Some(fr) = resolve_font_ref(&mut font_ref, data, face_key.1) else {
                    return (Found::Elsewhere, outline::Hinting::None);
                };
                outline::extract_into_store(
                    &mut atlas.outlines, key, &fr, face_key.0, face_key.1, coords, glyph as u16, skew, hint,
                    || rune_core::marks::Timed::start("text.outline_ns", true),
                )
            }
        };
        let found = match raw {
            outline::Found::Outline(g) => Found::Draws(g, is_tt_hinted(hint)),
            outline::Found::Empty => Found::Blank,
            outline::Found::Full => Found::Elsewhere,
        };
        (found, hint)
    }

    /// The dilation radius (device px), hint record, and raw hint transform values a glyph of
    /// `face` at `ppem` draws with, widened for synthetic bold; a TrueType-hinted outline
    /// (`tt_hinted`) takes CoreGraphics' hint no further.
    fn outline_look(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, face: &Face, coords: &[i16], ppem: f32, ink: u32, tt_hinted: bool) -> (f32, u32, Option<[f64; 11]>) {
        let (radius, values) = self.outline_look_values(smoothing, face, coords, ppem, ink, tt_hinted, None);
        (radius, values.map_or(0, |v| atlas.outlines.hint(v)), values)
    }

    #[allow(clippy::too_many_arguments)]
    fn outline_look_values(&mut self, smoothing: FontSmoothing, face: &Face, coords: &[i16], ppem: f32, ink: u32, tt_hinted: bool, font_ref: Option<&FontRef<'_>>) -> (f32, Option<[f64; 11]>) {
        if self.direct_write(smoothing) {
            return (0.0, None);
        }
        let weight = if smoothing != FontSmoothing::Windfoil {
            self.dilation_weight(false)
        } else if tt_hinted {
            self.tuning.dilation_weight.map_or(CJK_WEIGHT, |w| f64::from(w) * (CJK_WEIGHT / outline::TEXT_WEIGHT))
        } else {
            self.dilation_weight(true)
        };
        // Synthetic bold grows the outline by half Skia's stroke on every side (`synthetic_bold`).
        let bold = if face.bold { f64::from(synthetic_bold::stroke(ppem)) / 2.0 } else { 0.0 };
        let radius = self.apple.radius(ink, ppem) * weight + bold;
        let cg_hint = smoothing.look().is_none_or(|l| l.hint == coretext_match::OutlineHint::CoreGraphics);
        let ppem_f64 = ppem as f64;
        if face.skew != 0 || tt_hinted || !cg_hint || !super::macos::smoothing::hint_eligible(ppem_f64) {
            return (radius as f32, None);
        }
        let pipeline = self.apple.resolve();
        if !pipeline.hint {
            return (radius as f32, None);
        }
        let font = &face.font;
        let key = (font.data.id(), font.index, face.coords_key);
        let hint = if let Some(metrics) = self.apple.metrics.get(&key).copied() {
            metrics.and_then(|m| {
                super::macos::smoothing::autohint(m, ppem_f64, if pipeline.dilate { radius } else { 0.0 })
            })
        } else {
            match font_ref {
                Some(fr) => self.apple.hint(fr, key, coords, ppem_f64, radius),
                None => {
                    let Ok(fr) = FontRef::from_index(font.data.as_ref(), font.index) else { return (radius as f32, None) };
                    self.apple.hint(&fr, key, coords, ppem_f64, radius)
                }
            }
        };
        (radius as f32, hint.map(|t| t.values))
    }

    /// Resolves all run-invariant `Emit::Outline` state once per glyph run so [`Self::push_outline_run`]
    /// probes `atlas.outlines.cached_glyph` directly. Both `prepare_outline_run` and
    /// `outline_look_values` parse `FontRef::from_index` lazily on metadata cache misses (face kind,
    /// non-macOS `gasp` grid-fitting, or CoreGraphics autohint metrics). Returns `None` for invalid
    /// fonts or [`FaceKind::Color`] / [`FaceKind::Platform`] faces, keeping the atlas fallback unchanged.
    #[doc(hidden)]
    pub fn prepare_outline_run(&mut self, smoothing: FontSmoothing, face: &Face, coords: &[i16], k: f32, ink: u32) -> Option<ResolvedOutlineRun> {
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        let (font, skew) = (&face.font, face.skew);
        let face_key = (font.data.id(), font.index);
        let ppem = face.size * k;
        let mut font_ref = None;
        let hinting = self.resolve_outline_hint(&mut font_ref, smoothing, font.data.as_ref(), face_key, ppem)?;
        self.note_mask_font(face);
        if !coords.is_empty() {
            self.outline_coords
                .entry((face_key.0, face_key.1, face.coords_key))
                .or_insert_with(|| coords.into());
        }
        let tt_hinted = is_tt_hinted(hinting);
        let quarters = self.quarter_pens(smoothing);
        let whole_pens = self.whole_pens(smoothing, tt_hinted);
        let coverage = self.coverage_fn(smoothing);
        let (radius, hint_values) = self.outline_look_values(smoothing, face, coords, ppem, ink, tt_hinted, font_ref.as_ref());
        let look = match hint_values {
            Some(values) => RunLook::PendingCg { ink, radius, values },
            None => RunLook::Ready { ink, radius, hint_id: 0 },
        };
        Some(ResolvedOutlineRun {
            smoothing,
            font_id: face_key.0,
            index: face_key.1,
            coords_key: face.coords_key,
            skew,
            ppem,
            hinting,
            hinted_key: hinting.key(),
            tt_hinted,
            quarters,
            whole_pens,
            coverage,
            look,
        })
    }

    /// Like [`Self::push_outline`], reusing run-invariant lookups from [`Self::prepare_outline_run`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn push_outline_run(&mut self, atlas: &mut Atlas, run: &mut ResolvedOutlineRun, face: &Face, coords: &[i16], glyph: u32, at: [f32; 2], ink: u32, byte: u32, out: &mut Vec<GlyphQuad>) -> Option<Placed> {
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        let key = outline::Key { font: run.font_id, index: run.index, glyph, coords: run.coords_key, skew: run.skew, hinted: run.hinted_key };
        let found = match atlas.outlines.cached_glyph(&key) {
            Some(found) => found,
            None => {
                let font_ref = FontRef::from_index(face.font.data.as_ref(), run.index).ok()?;
                outline::extract_into_store(
                    &mut atlas.outlines, key, &font_ref, run.font_id, run.index, coords, glyph as u16, run.skew, run.hinting,
                    || rune_core::marks::Timed::start("text.outline_ns", true),
                )
            }
        };
        let g = match found {
            outline::Found::Outline(g) => g,
            outline::Found::Empty => return Some(Placed::Other),
            outline::Found::Full => return None,
        };
        let (radius, hint) = match run.look {
            RunLook::Ready { ink: cached_ink, radius, hint_id } if cached_ink == ink => (radius, hint_id),
            RunLook::PendingCg { ink: cached_ink, radius, values } if cached_ink == ink => {
                let hint_id = atlas.outlines.hint(values);
                run.look = RunLook::Ready { ink, radius, hint_id };
                (radius, hint_id)
            }
            _ => {
                let (radius, hint_id, _) = self.outline_look(atlas, run.smoothing, face, coords, run.ppem, ink, run.tt_hinted);
                run.look = RunLook::Ready { ink, radius, hint_id };
                (radius, hint_id)
            }
        };
        Some(self.emit_outline_quad(g, run.ppem, run.quarters, run.whole_pens, run.coverage, radius, hint, at, ink, byte, out))
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn emit_outline_quad(&self, g: outline::Glyph, ppem: f32, quarters: bool, whole_pens: bool, coverage: u32, radius: f32, hint: u32, at: [f32; 2], ink: u32, byte: u32, out: &mut Vec<GlyphQuad>) -> Placed {
        let (rx, r_subpx) = if quarters { windows::glyph_x(at[0]) } else { coretext_match::glyph_x(at[0], ppem) };
        let (phase_x, nudge) = pen_phase(whole_pens, r_subpx);
        let mut o = Outline { pen: [phase_x, 0.0], scale: ppem / g.upem, zoom: 1.0, record: g.record, hint, radius, coverage };
        // The quad of the atlas mask it lands on, shifted continuously by `self.glide` while
        // translating so `rect` and `pen` stay exact and translation-invariant across frames.
        let [left, top, w, h] = mask_box(&o, g.bbox);
        let base_x = rx + nudge;
        let base_y = at[1].round();
        o.pen = [base_x + phase_x + self.glide[0], base_y + self.glide[1]];
        out.push(GlyphQuad {
            rect: [base_x + left + self.glide[0], base_y + top + self.glide[1], w, h],
            uv: [0.0; 2],
            ink,
            byte,
            color: 0,
            outline: Some(o),
            lcd: false,
        });
        Placed::Other
    }

    /// [`Self::push_glyph`] from the glyph's outline, on the pen its atlas mask would sit at.
    /// While translating (`self.glide != [0.0, 0.0]`), shifts both `o.pen` and the quad `rect`
    /// continuously by exact unquantized `f32` `self.glide` (bypassing `GLIDE_PHASES` quarter-
    /// pixel quantization) so Windfoil evaluates exact analytic coverage (`outline.wgsl`) and
    /// stays translation-invariant across frames. None for a glyph outlines can't draw, which
    /// takes the atlas.
    #[allow(clippy::too_many_arguments)]
    pub fn push_outline(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, face: &Face, coords: &[i16], glyph: u32, at: [f32; 2], k: f32, ink: u32, byte: u32, out: &mut Vec<GlyphQuad>) -> Option<Placed> {
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        let ppem = face.size * k;
        let (g, tt_hinted) = match self.find_outline(atlas, smoothing, face, coords, glyph, ppem).0 {
            Found::Draws(g, tt_hinted) => (g, tt_hinted),
            Found::Blank => return Some(Placed::Other),
            Found::Elsewhere => return None,
        };
        let quarters = self.quarter_pens(smoothing);
        let whole_pens = self.whole_pens(smoothing, tt_hinted);
        let coverage = self.coverage_fn(smoothing);
        let (radius, hint, _) = self.outline_look(atlas, smoothing, face, coords, ppem, ink, tt_hinted);
        Some(self.emit_outline_quad(g, ppem, quarters, whole_pens, coverage, radius, hint, at, ink, byte, out))
    }

    /// A Windfoil atlas mask for `key` (`phase`: x in sixtieths, y in glide steps): queued for the
    /// renderer's GPU fill when it draws outlines, filled here on the CPU otherwise, from the same
    /// coverage. Its box doesn't move with the y phase, which moves the ink down inside it. None
    /// for a glyph outlines can't draw.
    pub fn windfoil_mask(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, key: GlyphKey, face: &Face, coords: &[i16], ppem: f32, ink: u32, phase: [u8; 2]) -> Option<Rasterized> {
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        let (found, hinting) = self.find_outline(atlas, smoothing, face, coords, key.glyph(), ppem);
        let (g, tt_hinted) = match found {
            Found::Draws(g, tt_hinted) => (g, tt_hinted),
            Found::Blank => {
                atlas.map.insert(key, Residency::Blank);
                return Some(Rasterized::Empty);
            }
            Found::Elsewhere => return None,
        };
        let (radius, hint, hint_values) = self.outline_look(atlas, smoothing, face, coords, ppem, ink, tt_hinted);
        let (phase_x, nudge) = pen_phase(self.whole_pens(smoothing, tt_hinted), phase[0]);
        let shift_y = phase[1] as f32 / GLIDE_PHASES as f32;
        let o = Outline { pen: [phase_x, 0.0], scale: ppem / g.upem, zoom: 1.0, record: g.record, hint, radius, coverage: self.coverage_fn(smoothing) };
        let [left, top, w, h] = mask_box(&o, g.bbox);
        let fill = Fill { record: g.record, hint, scale: o.scale, radius, pen: [phase_x - left, shift_y - top], coverage: o.coverage };
        let lcd = smoothing.lcd();
        let bgr = lcd && self.subpixel_order().is_bgr();
        let (texels, fill) = if lcd {
            let coverage = if bgr {
                crate::atlas::fill::COVERAGE_LCD_BGR
            } else {
                crate::atlas::fill::COVERAGE_LCD_RGB
            };
            (3, Fill { pen: [fill.pen[0] * 3.0, fill.pen[1]], coverage, ..fill })
        } else {
            (1, fill)
        };
        if !left.is_finite() || !top.is_finite() {
            return Some(Rasterized::Unplaced);
        }
        let Some((raw_w, raw_h)) = checked_mask_dims(w, h, texels, ATLAS_SIZE.saturating_sub(2)) else {
            return Some(Rasterized::Unplaced);
        };
        let support = atlas.outlines.support();
        if support == outline::Support::MasksOnly || (support.queues_fills() && !bgr) {
            // A subpixel mask is three texels a pixel, each one subpixel's box (coverage 3 RGB;
            // coverage 5 BGR under CPU `MasksOnly` so parallel `fill_masks` swaps R/B off-thread).
            let reserved = atlas.reserve(key, raw_w, raw_h, (left + nudge) as i32, -top as i32, fill);
            if reserved.is_some() && gpu_mask_needs_cg_hint(key.apple()) {
                atlas.note_cg_hint_pipeline(self.apple.pipeline());
            }
            return Some(match reserved {
                Some(mask) => Rasterized::Placed(mask),
                None => Rasterized::Unplaced,
            });
        }
        // The CPU has Windfoil's box coverage only: a Slug mask filled here is Windfoil's. Under
        // GPU `Support::Drawn`, BGR subpixel masks fill here (`COVERAGE_LCD_BGR` swaps R/B inside
        // `outline::fill_mask`) so the shared GPU/CPU `lcd_mask` shader stays unchanged.
        let Some(len) = (raw_w as usize).checked_mul(raw_h as usize) else {
            return Some(Rasterized::Unplaced);
        };
        let mut coverage = Vec::new();
        if coverage.try_reserve_exact(len).is_err() {
            return Some(Rasterized::Unplaced);
        }
        if atlas.outlines.has_cpu_record(fill.record, fill.hint) {
            outline::fill_mask(&atlas.outlines, &fill, [0, 0], raw_w, raw_h, &mut coverage);
        } else if let Some((local_store, local_fill)) =
            cold::rebuild_outline_for_face(face, coords, key.glyph(), hinting, hint_values, &fill)
        {
            outline::fill_mask(&local_store, &local_fill, [0, 0], raw_w, raw_h, &mut coverage);
        } else {
            return None;
        }
        Some(match atlas.put(raw_w, raw_h, &coverage, (left + nudge) as i32, -top as i32) {
            Some(mask) => {
                let mask = AtlasGlyph { lcd, ..mask };
                atlas.map.insert(key, Residency::Uploaded(mask));
                Rasterized::Placed(mask)
            }
            None => Rasterized::Unplaced,
        })
    }

    /// Re-extracts a single outline record (plus optional hint transform) into a temporary
    /// [`outline::OutlineStore`] when [`outline::OutlineBacking::Gpu`] has dropped CPU texels.
    pub fn rebuild_outline_fill(&self, atlas: &Atlas, fonts: &Collection, fill: &Fill) -> Option<(outline::OutlineStore, Fill)> {
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        cold::rebuild_outline_fill(self, atlas, fonts, fill)
    }

    /// Reconstructs raw `w × h` coverage bytes (`w` = 3× pixel width when `g.lcd`) on demand for
    /// a settled `Residency::GpuMask(g)` entry whose `OutlineStore` record was already released,
    /// using the retained font blob (`masks.fonts`) and variation coordinates (`outline_coords`).
    pub fn reconstruct_gpu_mask(&self, atlas: &Atlas, fonts: &Collection, key: &GlyphKey, g: crate::atlas::AtlasGlyph) -> Option<Vec<u8>> {
        self.reconstruct_gpu_mask_at(atlas, fonts, key, g, [0, 0])
    }

    pub fn reconstruct_gpu_mask_at(&self, atlas: &Atlas, fonts: &Collection, key: &GlyphKey, g: crate::atlas::AtlasGlyph, at: [u32; 2]) -> Option<Vec<u8>> {
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        cold::reconstruct_gpu_mask_at(self, atlas, fonts, key, g, at)
    }

    /// Copies `quad`'s grayscale coverage mask (`w × h` bytes, `0..=255`, row-major) into `out`.
    ///
    /// Falls back to on-demand single-glyph outline re-extraction when
    /// [`outline::OutlineBacking::Gpu`] has already dropped CPU outline texels or a settled
    /// `Residency::GpuMask` entry has already released its `OutlineStore` record.
    pub fn copy_glyph_mask(&self, atlas: &Atlas, fonts: &Collection, quad: &GlyphQuad, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        if let Some(dims) = atlas.copy_glyph_mask(quad, out) {
            return Some(dims);
        }
        if crate::fonts::WEB_PLATFORM_TEXT { return None; }
        cold::copy_glyph_mask_slow(self, atlas, fonts, quad, out)
    }
}

impl RasterState {
    /// The coverage function the shader integrates for this mode's glyphs (`outline.wgsl`).
    fn coverage_fn(&self, smoothing: FontSmoothing) -> u32 {
        let cov = smoothing.look().map_or(0, |l| l.coverage as u32);
        // `outline.wgsl`'s `outline_rgb` supports RGB (mode 2: -1/3, 0, +1/3) and BGR
        // (mode 4: +1/3, 0, -1/3), keeping moving outline glyphs matched with BGR atlas masks.
        if cov == coretext_match::Coverage::Rgb as u32 && self.subpixel_order().is_bgr() {
            coretext_match::Coverage::Bgr as u32
        } else {
            cov
        }
    }
}

/// Whether a Windfoil `GlyphKey::apple` tag uses CoreGraphics' small-size y autohint.
pub fn gpu_mask_needs_cg_hint(tag: u8) -> bool {
    smoothing_from_key_tag(tag)
        .and_then(FontSmoothing::look)
        .is_some_and(|l| l.hint == coretext_match::OutlineHint::CoreGraphics)
}

/// Recovers the Windfoil [`FontSmoothing`] mode from `GlyphKey::apple`.
fn smoothing_from_key_tag(tag: u8) -> Option<FontSmoothing> {
    use crate::atlas::place::{DIRECT_WRITE_KEY, SUBPIXEL_BGR_KEY, WINDFOIL_KEY};
    if tag & (WINDFOIL_KEY | DIRECT_WRITE_KEY) != WINDFOIL_KEY {
        return None;
    }
    Some(match tag & !(WINDFOIL_KEY | SUBPIXEL_BGR_KEY) {
        0 => FontSmoothing::Windfoil,
        1 => FontSmoothing::WindfoilChromium,
        2 => FontSmoothing::Slug,
        3 => FontSmoothing::HintedGpu,
        4 => FontSmoothing::Hinted,
        5 => FontSmoothing::WindfoilRgb,
        _ => return None,
    })
}

/// A pen's x phase in px from its whole pixel (sixtieths `subpx`), and a whole pixel to move it by:
/// a TrueType-hinted outline keeps its strokes on the grid only from a whole-pixel pen, the
/// nearest, and a mode on whole pens (`whole`) takes it too.
fn pen_phase(whole: bool, subpx: u8) -> (f32, f32) {
    if whole { (0.0, (subpx as f32 >= coretext_match::PHASES / 2.0) as u8 as f32) } else { (subpx as f32 / coretext_match::PHASES, 0.0) }
}

/// The texels `[left, top, w, h]` of the mask of outline `o` (its pen at its x phase on the
/// baseline), from the pen's pixel: every pixel it touches, and one more row below for the ink a
/// glide moves down, so the box stays put across y phases.
fn mask_box(o: &Outline, bbox: [f32; 4]) -> [f32; 4] {
    let r = o.rect(bbox);
    let (left, top) = (r[0].floor(), r[1].floor());
    [left, top, (r[0] + r[2]).ceil() - left, (r[1] + r[3]).ceil() + 1.0 - top]
}

fn checked_mask_dims(w: f32, h: f32, texels: u32, max_dim: u32) -> Option<(u32, u32)> {
    if !w.is_finite() || !h.is_finite() || w < 1.0 || h < 1.0 {
        return None;
    }
    if w > max_dim as f32 || h > max_dim as f32 {
        return None;
    }
    let raw_w = (w as u32).checked_mul(texels)?;
    let raw_h = h as u32;
    (raw_w > 0 && raw_h > 0 && raw_w <= max_dim && raw_h <= max_dim).then_some((raw_w, raw_h))
}

/// Whether `font` draws colour glyphs or claims CJK scripts.
pub(crate) fn face_kind(font: &FontRef<'_>) -> FaceKind {
    if [tags::COLR, tags::CBDT, tags::SBIX, tags::SVG].iter().any(|&tag| font.table_data(tag).is_some()) {
        return FaceKind::Color;
    }
    if crate::raster::apple_hvgl::is_hvgl_only(font) { return FaceKind::Platform; }
    // ulUnicodeRange2: Hiragana (bit 49), Hangul syllables (56), CJK unified ideographs (59).
    let range2 = font.table_data(tags::OS2).and_then(|t| t.get(46..50)).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if range2 & (1 << 17 | 1 << 24 | 1 << 27) != 0 { return FaceKind::Cjk; }
    if font.table_data(tags::FPGM).is_some() { FaceKind::Hinted } else { FaceKind::Plain }
}

/// Whether `font`'s `gasp` table asks for grid fitting at `ppem` (`GASP_GRIDFIT` or
/// `GASP_SYMMETRIC_GRIDFIT`), as DirectWrite reads it; a face without one is grid fitted.
fn gasp_grid_fits(font: &FontRef<'_>, ppem: f32) -> bool {
    let Some(gasp) = font.table_data(tags::GASP) else { return true };
    let u16_at = |i: usize| gasp.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let count = u16_at(2).unwrap_or(0) as usize;
    let size = ppem.round() as u32;
    (0..count).filter_map(|k| Some((u16_at(4 + 4 * k)?, u16_at(6 + 4 * k)?))).find(|&(max, _)| size <= u32::from(max)).is_none_or(|(_, flags)| flags & (0x0001 | 0x0004) != 0)
}

#[inline]
pub(crate) fn resolve_font_ref<'a>(slot: &mut Option<FontRef<'a>>, data: &'a [u8], index: u32) -> Option<FontRef<'a>> {
    match *slot {
        Some(fr) => Some(fr),
        None => {
            let fr = FontRef::from_index(data, index).ok()?;
            *slot = Some(fr);
            Some(fr)
        }
    }
}

/// Fixed-size inline direct-mapped `gasp` cache (`32 × 32 B = 1 KiB`, zero heap alloc) keyed by
/// monotonic `(blob_id, index)` so warm non-macOS `DirectWrite` runs skip `FontRef::from_index`.
#[cfg(not(target_os = "macos"))]
mod gasp_cache {
    use std::cell::RefCell;

    use rune_font::{FontRef, tags};

    use super::gasp_grid_fits;

    const SLOTS: usize = 32;
    pub(super) const INLINE_MAX: usize = 8;

    #[derive(Clone, Copy)]
    struct Entry {
        blob_id: u64,
        index: u32,
        max_ppem: [u16; INLINE_MAX],
        count: u8,
        fits_mask: u8,
        valid: bool,
    }

    impl Entry {
        const EMPTY: Self = Self { blob_id: 0, index: 0, max_ppem: [0; INLINE_MAX], count: 0, fits_mask: 0, valid: false };

        #[inline]
        fn grid_fits(self, ppem: f32) -> bool {
            let size = ppem.round() as u32;
            for (i, &max) in self.max_ppem[..usize::from(self.count)].iter().enumerate() {
                if size <= u32::from(max) {
                    return self.fits_mask & (1u8 << i) != 0;
                }
            }
            true
        }
    }

    rune_core::tls::thread_local! {
        static CACHE: RefCell<[Entry; SLOTS]> = const { RefCell::new([Entry::EMPTY; SLOTS]) };
    }

    #[inline]
    pub(super) fn slot(blob_id: u64, index: u32) -> usize {
        (blob_id.wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(index)) as usize & (SLOTS - 1)
    }

    pub(super) fn grid_fits<'a>(
        (blob_id, index): (u64, u32),
        ppem: f32,
        font_ref: impl FnOnce() -> Option<FontRef<'a>>,
    ) -> Option<bool> {
        let idx = slot(blob_id, index);
        if let Some(fits) = CACHE.with_borrow(|cache| {
            let entry = cache[idx];
            (entry.valid && entry.blob_id == blob_id && entry.index == index).then(|| entry.grid_fits(ppem))
        }) {
            return Some(fits);
        }
        let fr = font_ref()?;
        let Some(gasp) = fr.table_data(tags::GASP) else {
            CACHE.with_borrow_mut(|cache| cache[idx] = Entry { blob_id, index, valid: true, ..Entry::EMPTY });
            return Some(true);
        };
        let u16_at = |i: usize| gasp.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        let count = usize::from(u16_at(2).unwrap_or(0)).min(gasp.len().saturating_sub(4) / 4);
        if count > INLINE_MAX {
            return Some(gasp_grid_fits(&fr, ppem));
        }
        let mut entry = Entry { blob_id, index, count: count as u8, valid: true, ..Entry::EMPTY };
        for (i, dst) in entry.max_ppem[..count].iter_mut().enumerate() {
            *dst = u16_at(4 + 4 * i).unwrap_or(0);
            if u16_at(6 + 4 * i).unwrap_or(0) & (0x0001 | 0x0004) != 0 {
                entry.fits_mask |= 1u8 << i;
            }
        }
        CACHE.with_borrow_mut(|cache| cache[idx] = entry);
        Some(entry.grid_fits(ppem))
    }
}

/// Selects the outline hinting policy for a non-colour face under `smoothing` at `ppem`.
/// Small CJK faces (`ppem <= CJK_HINT_MAX`) use `SmoothLcd` ([`outline::Hinting::TrueType`]) in
/// LCD modes or above `CJK_MONO_HINT_MAX`, and full X+Y [`outline::Hinting::Mono`] otherwise.
fn outline_hinting(
    smoothing: FontSmoothing,
    kind: FaceKind,
    font_ref: &FontRef<'_>,
    ppem: f32,
) -> outline::Hinting {
    outline_hinting_with(smoothing, kind, ppem, || Some(gasp_grid_fits(font_ref, ppem)))
        .unwrap_or(outline::Hinting::None)
}

fn outline_hinting_with(
    smoothing: FontSmoothing,
    kind: FaceKind,
    ppem: f32,
    gasp_fits: impl FnOnce() -> Option<bool>,
) -> Option<outline::Hinting> {
    let look = smoothing.look().map(|l| l.hint);
    let hint = if look == Some(coretext_match::OutlineHint::Auto) {
        outline::Hinting::Auto(ppem)
    } else if kind == FaceKind::Cjk && ppem <= CJK_HINT_MAX {
        if smoothing.lcd() || ppem > CJK_MONO_HINT_MAX {
            outline::Hinting::TrueType(ppem)
        } else {
            outline::Hinting::Mono(ppem)
        }
    // iOS takes this branch with the other platforms: the macOS exception is unmeasured there.
    } else if cfg!(not(target_os = "macos"))
        && look == Some(coretext_match::OutlineHint::DirectWrite)
        && kind == FaceKind::Hinted
        && gasp_fits()?
    {
        outline::Hinting::Vertical(ppem)
    } else {
        outline::Hinting::None
    };
    Some(hint)
}

/// Whether `hint` is a full TrueType-hinted CJK outline (LCD or monochrome), which keeps
/// whole-pixel pens, `CJK_WEIGHT` dilation in `FontSmoothing::Windfoil`, and no CoreGraphics
/// autohint transform.
#[inline]
fn is_tt_hinted(hint: outline::Hinting) -> bool {
    matches!(hint, outline::Hinting::TrueType(_) | outline::Hinting::Mono(_))
}

#[cfg(test)]
#[path = "windfoil_tests.rs"]
mod tests;

#[cfg(test)]
mod outline_run_tests {
    use super::*;
    use crate::fonts::blob::{FontBlob, FontData};
    use rune_core::color::Color;

    const EMPTY_SFNT: [u8; 12] = [0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];

    #[test]
    fn checked_mask_dims_rejects_oversized_and_non_finite_boxes() {
        let max_dim = ATLAS_SIZE - 2;
        assert_eq!(checked_mask_dims(16.0, 20.0, 1, max_dim), Some((16, 20)));
        assert_eq!(checked_mask_dims(100.0, 20.0, 3, max_dim), Some((300, 20)));
        assert_eq!(checked_mask_dims(max_dim as f32, max_dim as f32, 1, max_dim), Some((max_dim, max_dim)));
        assert_eq!(checked_mask_dims((max_dim + 1) as f32, 10.0, 1, max_dim), None);
        assert_eq!(checked_mask_dims(1000.0, 10.0, 3, max_dim), None);
        assert_eq!(checked_mask_dims(32770.0, 32771.0, 1, max_dim), None);
        assert_eq!(checked_mask_dims(0.0, 10.0, 1, max_dim), None);
        assert_eq!(checked_mask_dims(f32::NAN, 10.0, 1, max_dim), None);
        assert_eq!(checked_mask_dims(f32::INFINITY, 10.0, 3, max_dim), None);
    }

    fn sfnt_with_tables(tables: &[([u8; 4], &[u8])]) -> Vec<u8> {
        let mut sorted: Vec<([u8; 4], &[u8])> = tables.to_vec();
        sorted.sort_by_key(|(tag, _)| u32::from_be_bytes(*tag));
        let n = sorted.len() as u16;
        let mut out = Vec::new();
        out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        out.extend_from_slice(&n.to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let mut offset = (12 + sorted.len() * 16) as u32;
        for (tag, data) in &sorted {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&offset.to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offset += ((data.len() + 3) & !3) as u32;
        }
        for (_, data) in &sorted {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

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

    fn make_face(blob: FontBlob, coords_key: u64, skew: u8, bold: bool) -> Face {
        Face { font: FontData::new(blob, 0), size: 14.0, coords_key, skew, bold, baseline: 11.0 }
    }

    #[test]
    fn resolved_outline_run_matches_push_outline_across_inks_and_cache_transitions() {
        let plain_blob = FontBlob::from_static(&EMPTY_SFNT);
        // `fpgm` + `gasp` denying gridfit above 10 ppem (`gasp_grid_fits` is false at 21 ppem, true at 7 ppem).
        let gasp = [0, 0, 0, 2, 0, 10, 0, 1, 0xFF, 0xFF, 0, 0];
        let hinted_blob = FontBlob::from_vec(sfnt_with_tables(&[(*b"fpgm", &[0; 4]), (*b"gasp", &gasp)]));
        let spans = [
            Span::new(0, 1).color(Color::WHITE),
            Span::new(1, 2).color(Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 }),
        ];

        for blob in [&plain_blob, &hinted_blob] {
            for smoothing in [
                FontSmoothing::WindfoilChromium,
                FontSmoothing::Windfoil,
                FontSmoothing::Slug,
                FontSmoothing::WindfoilRgb,
            ] {
                for (skew, bold, coords, coords_key) in [
                    (0u8, false, &[][..], 0u64),
                    (12u8, true, &[400i16][..], 42u64),
                ] {
                    for k in [1.5f32, 0.5f32] {
                        let face = make_face(blob.clone(), coords_key, skew, bold);
                        let ppem = face.size * k;
                        let fr = FontRef::from_index(blob.as_ref(), 0).expect("valid sfnt");
                        let expected_hint = outline_hinting(smoothing, face_kind(&fr), &fr, ppem);
                        let pipeline = if smoothing == FontSmoothing::Windfoil {
                            ApplePipeline::SMOOTHED
                        } else {
                            ApplePipeline::UNSMOOTHED
                        };

                        let mut r_ref = RasterState::empty();
                        let mut r_run = RasterState::empty();
                        for r in [&mut r_ref, &mut r_run] {
                            r.respect_user_smoothing = false;
                            r.apple.set_pipeline(pipeline);
                            r.set_glyph_inks(Color::BLACK, &spans);
                            r.glide = [0.37, -0.25];
                        }
                        let mut a_ref = Atlas::new();
                        let mut a_run = Atlas::new();

                        let key_hit = outline::Key {
                            font: blob.id(),
                            index: 0,
                            glyph: 7,
                            coords: coords_key,
                            skew,
                            hinted: expected_hint.key(),
                        };
                        let texels = [[1u32, 2, 3, 4]; 4];
                        assert!(matches!(a_ref.outlines.insert_glyph_texels(key_hit, &texels, [1.0, -2.0, 9.0, 10.0], 1000.0), outline::Found::Outline(_)));
                        assert!(matches!(a_run.outlines.insert_glyph_texels(key_hit, &texels, [1.0, -2.0, 9.0, 10.0], 1000.0), outline::Found::Outline(_)));
                        assert!(a_run.outlines.cached_glyph(&key_hit).is_some());

                        let mut run = r_run
                            .prepare_outline_run(smoothing, &face, coords, k, 0)
                            .expect("non-color valid font prepares");
                        assert_eq!(run.ppem, ppem);
                        assert!(r_run.masks.font_hashes.contains_key(&blob.id()));
                        assert_eq!(r_run.outline_coords.contains_key(&(blob.id(), 0, coords_key)), !coords.is_empty());

                        let key_miss = outline::Key { glyph: 8, ..key_hit };
                        assert!(a_run.outlines.cached_glyph(&key_miss).is_none());

                        let mut out_ref = Vec::new();
                        let mut out_run = Vec::new();
                        let calls = [
                            (7u32, [2.1f32, 10.4], 0u32, 0u32),
                            (8, [9.3, 10.4], 0, 1), // miss -> recorded empty
                            (8, [12.3, 10.4], 0, 2), // hit empty
                            (7, [15.7, 10.4], 1, 3), // ink transition 0 -> 1
                            (7, [22.2, 10.4], 1, 4), // ink 1 hit
                            (7, [29.8, 10.4], 2, 5), // ink transition 1 -> 2
                            (7, [36.0, 10.4], 0, 6), // ink transition 2 -> 0
                        ];
                        for (glyph, at, ink, byte) in calls {
                            let p_ref = r_ref.push_outline(&mut a_ref, smoothing, &face, coords, glyph, at, k, ink, byte, &mut out_ref);
                            let p_run = r_run.push_outline_run(&mut a_run, &mut run, &face, coords, glyph, at, ink, byte, &mut out_run);
                            assert!(matches!(p_ref, Some(Placed::Other)));
                            assert!(matches!(p_run, Some(Placed::Other)));
                        }
                        assert!(matches!(a_run.outlines.cached_glyph(&key_miss), Some(outline::Found::Empty)));
                        assert_eq!(run.hinted_key, expected_hint.key());
                        let got: Vec<_> = out_run.iter().map(quad_bits).collect();
                        let exp: Vec<_> = out_ref.iter().map(quad_bits).collect();
                        assert_eq!(got, exp);
                    }
                }
            }
        }
    }

    #[test]
    fn resolved_outline_run_returns_none_for_color_and_invalid_fonts() {
        let mut r = RasterState::empty();
        r.respect_user_smoothing = false;
        let color_blob = FontBlob::from_vec(sfnt_with_tables(&[(*b"COLR", &[0; 16])]));
        let color_face = make_face(color_blob, 0, 0, false);
        assert!(r.prepare_outline_run(FontSmoothing::WindfoilChromium, &color_face, &[], 1.0, 0).is_none());

        let hvgl_blob = FontBlob::from_vec(sfnt_with_tables(&[(*b"hvgl", &[0; 16])]));
        let hvgl_face = make_face(hvgl_blob.clone(), 0, 0, false);
        let mut atlas = Atlas::new();
        let mut out = Vec::new();
        assert!(r.prepare_outline_run(FontSmoothing::Windfoil, &hvgl_face, &[], 1.0, 0).is_none());
        assert!(r.push_outline(&mut atlas, FontSmoothing::Windfoil, &hvgl_face, &[], 1, [0.0, 0.0], 1.0, 0, 0, &mut out).is_none());
        let hvgl_key = outline::Key { font: hvgl_blob.id(), index: 0, glyph: 1, coords: 0, skew: 0, hinted: 0 };
        assert!(atlas.outlines.cached_glyph(&hvgl_key).is_none());

        let bad_blob = FontBlob::from_static(&[0u8; 4]);
        let bad_face = make_face(bad_blob.clone(), 0, 0, false);
        assert!(r.prepare_outline_run(FontSmoothing::WindfoilChromium, &bad_face, &[], 1.0, 0).is_none());
        assert!(!r.face_kinds.contains_key(&(bad_blob.id(), 0)));
    }

    #[test]
    fn prepare_outline_run_skips_sfnt_parse_on_warm_hit_and_matches_cold() {
        let gasp = [0, 0, 0, 2, 0, 10, 0, 1, 0xFF, 0xFF, 0, 0];
        let plain_blob = FontBlob::from_static(&EMPTY_SFNT);
        let hinted_blob = FontBlob::from_vec(sfnt_with_tables(&[(*b"fpgm", &[0; 4]), (*b"gasp", &gasp)]));
        let spans = [Span::new(0, 1).color(Color::WHITE)];

        for blob in [&plain_blob, &hinted_blob] {
            for smoothing in [FontSmoothing::Windfoil, FontSmoothing::WindfoilChromium, FontSmoothing::WindfoilRgb] {
                for k in [0.5f32, 1.0f32, 1.5f32] {
                    let face = make_face(blob.clone(), 0, 0, false);
                    let mut r = RasterState::empty();
                    r.respect_user_smoothing = false;
                    r.apple.set_pipeline(ApplePipeline::SMOOTHED);
                    r.set_glyph_inks(Color::BLACK, &spans);
                    let mut a = Atlas::new();

                    let mut cold_run = r.prepare_outline_run(smoothing, &face, &[], k, 0).expect("cold");
                    let mut warm_run = r.prepare_outline_run(smoothing, &face, &[], k, 0).expect("warm");
                    assert_eq!(warm_run.ppem.to_bits(), cold_run.ppem.to_bits());
                    assert_eq!(warm_run.hinted_key, cold_run.hinted_key);
                    assert_eq!(warm_run.tt_hinted, cold_run.tt_hinted);
                    assert_eq!(warm_run.quarters, cold_run.quarters);
                    assert_eq!(warm_run.whole_pens, cold_run.whole_pens);
                    assert_eq!(warm_run.coverage, cold_run.coverage);

                    let key = outline::Key {
                        font: blob.id(),
                        index: 0,
                        glyph: 3,
                        coords: 0,
                        skew: 0,
                        hinted: cold_run.hinted_key,
                    };
                    let texels = [[1u32, 2, 3, 4]; 4];
                    assert!(matches!(a.outlines.insert_glyph_texels(key, &texels, [0.0, 0.0, 8.0, 8.0], 1000.0), outline::Found::Outline(_)));
                    let (mut out_cold, mut out_warm) = (Vec::new(), Vec::new());
                    assert!(matches!(r.push_outline_run(&mut a, &mut cold_run, &face, &[], 3, [4.2, 12.0], 0, 0, &mut out_cold), Some(Placed::Other)));
                    assert!(matches!(r.push_outline_run(&mut a, &mut warm_run, &face, &[], 3, [4.2, 12.0], 0, 0, &mut out_warm), Some(Placed::Other)));
                    assert_eq!(out_warm.iter().map(quad_bits).collect::<Vec<_>>(), out_cold.iter().map(quad_bits).collect::<Vec<_>>());
                }
            }
        }

        // Warm `face_kinds` + `apple.metrics` hit must not call `FontRef::from_index`.
        let cached_bad = FontBlob::from_static(&[0u8; 4]);
        let cached_bad_face = make_face(cached_bad.clone(), 0, 0, false);
        let mut r = RasterState::empty();
        r.respect_user_smoothing = false;
        r.apple.set_pipeline(ApplePipeline::SMOOTHED);
        r.face_kinds.insert((cached_bad.id(), 0), FaceKind::Plain);
        r.apple.metrics.insert((cached_bad.id(), 0, 0), None);
        assert!(r.prepare_outline_run(FontSmoothing::Windfoil, &cached_bad_face, &[], 1.0, 0).is_some());
        assert!(r.prepare_outline_run(FontSmoothing::WindfoilChromium, &cached_bad_face, &[], 1.0, 0).is_some());

        // Cold `apple.metrics` after `release()` with warm `face_kinds` lazily repopulates metrics.
        let plain_face = make_face(plain_blob.clone(), 0, 0, false);
        assert!(r.prepare_outline_run(FontSmoothing::Windfoil, &plain_face, &[], 1.0, 0).is_some());
        assert!(r.apple.metrics.contains_key(&(plain_blob.id(), 0, 0)));
        r.apple.release();
        assert!(!r.apple.metrics.contains_key(&(plain_blob.id(), 0, 0)));
        assert!(r.prepare_outline_run(FontSmoothing::Windfoil, &plain_face, &[], 1.0, 0).is_some());
        assert!(r.apple.metrics.contains_key(&(plain_blob.id(), 0, 0)));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn gasp_cache_hits_without_reparse_handles_collisions_and_overflow() {
        let gasp_fit_low = [0, 0, 0, 2, 0, 10, 0, 1, 0xFF, 0xFF, 0, 0];
        let gasp_fit_high = [0, 0, 0, 2, 0, 10, 0, 0, 0xFF, 0xFF, 0, 4];
        let low_bytes = sfnt_with_tables(&[(*b"gasp", &gasp_fit_low)]);
        let high_bytes = sfnt_with_tables(&[(*b"gasp", &gasp_fit_high)]);
        let low_fr = FontRef::from_index(&low_bytes, 0).expect("low");
        let high_fr = FontRef::from_index(&high_bytes, 0).expect("high");
        let empty_fr = FontRef::from_index(&EMPTY_SFNT, 0).expect("empty");

        let id_a = 0x2000_0001u64;
        let id_b = id_a + 32;
        assert_eq!(gasp_cache::slot(id_a, 0), gasp_cache::slot(id_b, 0));

        assert_eq!(gasp_cache::grid_fits((id_a, 0), 7.0, || Some(low_fr)), Some(true));
        // Warm hit at another ppem must not invoke `font_ref`.
        assert_eq!(gasp_cache::grid_fits((id_a, 0), 21.0, || panic!("unexpected reparse")), Some(false));
        assert_eq!(gasp_cache::grid_fits((id_a, 0), 10.0, || panic!("unexpected reparse")), Some(true));

        // Colliding key in the same slot replaces without stale results.
        assert_eq!(gasp_cache::grid_fits((id_b, 0), 21.0, || Some(high_fr)), Some(true));
        assert_eq!(gasp_cache::grid_fits((id_b, 0), 7.0, || panic!("unexpected reparse")), Some(false));
        assert_eq!(gasp_cache::grid_fits((id_a, 0), 21.0, || Some(low_fr)), Some(false));

        // Absent `gasp` caches as always grid-fitting.
        let id_empty = 0x2000_0003u64;
        assert_eq!(gasp_cache::grid_fits((id_empty, 0), 14.0, || Some(empty_fr)), Some(true));
        assert_eq!(gasp_cache::grid_fits((id_empty, 0), 99.0, || panic!("unexpected reparse")), Some(true));

        // Tables with more than `INLINE_MAX` ranges fall back directly to `gasp_grid_fits`.
        let n = gasp_cache::INLINE_MAX + 1;
        let mut big = Vec::with_capacity(4 + 4 * n);
        big.extend_from_slice(&[0, 0]);
        big.extend_from_slice(&(n as u16).to_be_bytes());
        for i in 0..n {
            big.extend_from_slice(&(((i + 1) * 4) as u16).to_be_bytes());
            big.extend_from_slice(&if i % 2 == 0 { 1u16 } else { 0u16 }.to_be_bytes());
        }
        let big_bytes = sfnt_with_tables(&[(*b"gasp", &big)]);
        let big_fr = FontRef::from_index(&big_bytes, 0).expect("big");
        let id_big = 0x2000_0005u64;
        for ppem in [4.0f32, 8.0, 12.0, 36.0, 64.0] {
            assert_eq!(gasp_cache::grid_fits((id_big, 0), ppem, || Some(big_fr)), Some(gasp_grid_fits(&big_fr, ppem)));
        }
    }
}
