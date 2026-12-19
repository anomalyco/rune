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

/// What a face is, for drawing it from outlines.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FaceKind {
    Plain,
    /// It has colour glyphs, which outlines can't draw.
    Color,
    /// Its `OS/2` ranges claim Han, kana or Hangul.
    Cjk,
    /// It carries TrueType hints (a font program, `fpgm`).
    Hinted,
}

/// Rest ppem up to which CJK faces draw their TrueType-hinted outlines.
const CJK_HINT_MAX: f32 = 24.0;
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

    /// `glyph`'s outline record at `ppem`, building it the first time. A CJK face at small sizes
    /// takes its TrueType-hinted outline (`SmoothLcd` in subpixel modes, `Mono` in grayscale modes
    /// so vertical stems snap alongside horizontal bars): dense ideographs blur without it. A mode
    /// that autohints takes the light-autohinted outline at `ppem` for every face.
    fn find_outline(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, face: &Face, coords: &[i16], glyph: u32, ppem: f32) -> (Found, outline::Hinting) {
        let (font, skew) = (&face.font, face.skew);
        let face_key = (font.data.id(), font.index);
        let Ok(font_ref) = FontRef::from_index(font.data.as_ref(), font.index) else {
            return (Found::Elsewhere, outline::Hinting::None);
        };
        let kind = *self.face_kinds.entry(face_key).or_insert_with(|| face_kind(&font_ref));
        if kind == FaceKind::Color {
            return (Found::Elsewhere, outline::Hinting::None);
        }
        let hint = outline_hinting(smoothing, kind, &font_ref, ppem);
        self.note_mask_font(face);
        if !coords.is_empty() {
            self.outline_coords
                .entry((face_key.0, face_key.1, face.coords_key))
                .or_insert_with(|| coords.into());
        }
        let key = outline::Key { font: face_key.0, index: face_key.1, glyph, coords: face.coords_key, skew, hinted: hint.key() };
        let found = match outline::extract_into_store(
            &mut atlas.outlines, key, &font_ref, face_key.0, face_key.1, coords, glyph as u16, skew, hint,
            || rune_core::marks::Timed::start("text.outline_ns", true),
        ) {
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
        if self.direct_write(smoothing) {
            return (0.0, 0, None);
        }
        let weight = if smoothing != FontSmoothing::Windfoil { 1.0 } else if tt_hinted { CJK_WEIGHT } else { outline::TEXT_WEIGHT };
        // Synthetic bold grows the outline by half Skia's stroke on every side (`synthetic_bold`).
        let bold = if face.bold { f64::from(synthetic_bold::stroke(ppem)) / 2.0 } else { 0.0 };
        let radius = self.apple.radius(ink, ppem) * weight + bold;
        let cg_hint = smoothing.look().is_none_or(|l| l.hint == coretext_match::OutlineHint::CoreGraphics);
        if face.skew != 0 || tt_hinted || !cg_hint {
            return (radius as f32, 0, None);
        }
        let font = &face.font;
        let Ok(font_ref) = FontRef::from_index(font.data.as_ref(), font.index) else { return (radius as f32, 0, None) };
        let hint = self.apple.hint(&font_ref, (font.data.id(), font.index, face.coords_key), coords, ppem as f64, radius);
        let values = hint.map(|t| t.values);
        (radius as f32, values.map_or(0, |v| atlas.outlines.hint(v)), values)
    }

    /// [`Self::push_glyph`] from the glyph's outline, on the pen its atlas mask would sit at.
    /// While translating (`self.glide != [0.0, 0.0]`), shifts both `o.pen` and the quad `rect`
    /// continuously by exact unquantized `f32` `self.glide` (bypassing `GLIDE_PHASES` quarter-
    /// pixel quantization) so Windfoil evaluates exact analytic coverage (`outline.wgsl`) and
    /// stays translation-invariant across frames. None for a glyph outlines can't draw, which
    /// takes the atlas.
    #[allow(clippy::too_many_arguments)]
    pub fn push_outline(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, face: &Face, coords: &[i16], glyph: u32, at: [f32; 2], k: f32, ink: u32, byte: u32, out: &mut Vec<GlyphQuad>) -> Option<Placed> {
        let ppem = face.size * k;
        let (g, tt_hinted) = match self.find_outline(atlas, smoothing, face, coords, glyph, ppem).0 {
            Found::Draws(g, tt_hinted) => (g, tt_hinted),
            Found::Blank => return Some(Placed::Other),
            Found::Elsewhere => return None,
        };
        let quarters = self.quarter_pens(smoothing);
        let (rx, r_subpx) = if quarters { windows::glyph_x(at[0]) } else { coretext_match::glyph_x(at[0], ppem) };
        let (radius, hint, _) = self.outline_look(atlas, smoothing, face, coords, ppem, ink, tt_hinted);
        let (phase_x, nudge) = pen_phase(self.whole_pens(smoothing, tt_hinted), r_subpx);
        let mut o = Outline { pen: [phase_x, 0.0], scale: ppem / g.upem, zoom: 1.0, record: g.record, hint, radius, coverage: self.coverage_fn(smoothing) };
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
        Some(Placed::Other)
    }

    /// A Windfoil atlas mask for `key` (`phase`: x in sixtieths, y in glide steps): queued for the
    /// renderer's GPU fill when it draws outlines, filled here on the CPU otherwise, from the same
    /// coverage. Its box doesn't move with the y phase, which moves the ink down inside it. None
    /// for a glyph outlines can't draw.
    pub fn windfoil_mask(&mut self, atlas: &mut Atlas, smoothing: FontSmoothing, key: GlyphKey, face: &Face, coords: &[i16], ppem: f32, ink: u32, phase: [u8; 2]) -> Option<Rasterized> {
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
        let support = atlas.outlines.support();
        if support == outline::Support::MasksOnly || (support.queues_fills() && !bgr) {
            // A subpixel mask is three texels a pixel, each one subpixel's box (coverage 3 RGB;
            // coverage 5 BGR under CPU `MasksOnly` so parallel `fill_masks` swaps R/B off-thread).
            let reserved = atlas.reserve(key, w as u32 * texels, h as u32, (left + nudge) as i32, -top as i32, fill);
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
        let raw_w = w as u32 * texels;
        let mut coverage = Vec::with_capacity((raw_w * h as u32) as usize);
        if atlas.outlines.has_cpu_record(fill.record, fill.hint) {
            outline::fill_mask(&atlas.outlines, &fill, [0, 0], raw_w, h as u32, &mut coverage);
        } else if let Some((local_store, local_fill)) =
            rebuild_outline_for_face(face, coords, key.glyph(), hinting, hint_values, &fill)
        {
            outline::fill_mask(&local_store, &local_fill, [0, 0], raw_w, h as u32, &mut coverage);
        } else {
            return None;
        }
        Some(match atlas.put(raw_w, h as u32, &coverage, (left + nudge) as i32, -top as i32) {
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
        let key = atlas.outlines.glyph_key_for_record(fill.record)?;
        let blob = self.mask_font_blob(fonts, key.font)?;
        let font_ref = FontRef::from_index(blob.as_ref(), key.index).ok()?;
        let coords: &[i16] = self
            .outline_coords
            .get(&(key.font, key.index, key.coords))
            .map_or(&[], |c| c.as_ref());
        let hinting = outline::Hinting::from_key(key.hinted);
        let mut store = outline::OutlineStore::default();
        let record = match outline::extract_into_store(&mut store, key, &font_ref, key.font, key.index, coords, key.glyph as u16, key.skew, hinting, || ()) {
            outline::Found::Outline(g) => g.record,
            _ => return None,
        };
        let hint = if fill.hint != 0 {
            let bits = atlas.outlines.hint_bits_for_record(fill.hint)?;
            store.push_hint_bits(bits)
        } else {
            0
        };
        Some((store, Fill { record, hint, ..*fill }))
    }

    /// Reconstructs raw `w × h` coverage bytes (`w` = 3× pixel width when `g.lcd`) on demand for
    /// a settled `Residency::GpuMask(g)` entry whose `OutlineStore` record was already released,
    /// using the retained font blob (`masks.fonts`) and variation coordinates (`outline_coords`).
    pub fn reconstruct_gpu_mask(&self, atlas: &Atlas, fonts: &Collection, key: &GlyphKey, g: crate::atlas::AtlasGlyph) -> Option<Vec<u8>> {
        self.reconstruct_gpu_mask_at(atlas, fonts, key, g, [0, 0])
    }

    pub fn reconstruct_gpu_mask_at(&self, atlas: &Atlas, fonts: &Collection, key: &GlyphKey, g: crate::atlas::AtlasGlyph, at: [u32; 2]) -> Option<Vec<u8>> {
        let cg_pipeline = if gpu_mask_needs_cg_hint(key.apple()) {
            Some(atlas.cg_hint_pipeline()?)
        } else {
            None
        };
        let blob = self.mask_font_blob(fonts, key.font)?;
        let coords: &[i16] = self
            .outline_coords
            .get(&(key.font, key.index(), key.coords))
            .map_or(&[], |c| c.as_ref());
        let mut scratch = GpuMaskScratch::unbounded();
        reconstruct_gpu_mask_inner(&mut scratch, key, at, u32::from(g.w), u32::from(g.h), g.lcd, blob.as_ref(), coords, CgHintSource::Live(&self.apple, cg_pipeline))
            .then_some(scratch.bytes)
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
        if let Some((fill, at, raw_w, h, lcd, w, need)) = atlas.outline_fill_for_quad(quad) {
            let (local_store, local_fill) = self.rebuild_outline_fill(atlas, fonts, &fill)?;
            if lcd {
                let mut raw = Vec::with_capacity((raw_w as usize).checked_mul(h as usize)?);
                outline::fill_mask(&local_store, &local_fill, at, raw_w, h, &mut raw);
                if raw.len() != need.checked_mul(3)? {
                    return None;
                }
                out.clear();
                out.reserve(need);
                for px in raw.as_chunks::<3>().0 {
                    out.push(((u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + 1) / 3) as u8);
                }
            } else {
                out.clear();
                out.reserve(need);
                outline::fill_mask(&local_store, &local_fill, at, raw_w, h, out);
                if out.len() != need {
                    return None;
                }
            }
            return Some((w, h));
        }
        let (key, g) = atlas.gpu_mask_for_quad(quad)?;
        let raw = self.reconstruct_gpu_mask(atlas, fonts, &key, g)?;
        let h = u32::from(g.h);
        let w = if g.lcd { u32::from(g.w) / 3 } else { u32::from(g.w) };
        let need = (w as usize).checked_mul(h as usize)?;
        if w == 0 || h == 0 {
            return None;
        }
        out.clear();
        out.reserve(need);
        if g.lcd {
            if raw.len() != need.checked_mul(3)? {
                return None;
            }
            for px in raw.as_chunks::<3>().0 {
                out.push(((u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + 1) / 3) as u8);
            }
        } else {
            if raw.len() != need {
                return None;
            }
            out.extend_from_slice(&raw);
        }
        Some((w, h))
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

/// Reusable scratch state for batch `Residency::GpuMask` reconstruction on the mask-cache worker
/// thread: shares one bounded [`outline::OutlineStore`], one coverage `Vec<u8>`, and small
/// per-face caches across all reconstructed masks.
pub struct GpuMaskScratch {
    store: outline::OutlineStore,
    texels: Vec<[u32; 4]>,
    face_kinds: FxHashMap<(u64, u32), FaceKind>,
    hint_metrics: FxHashMap<(u64, u32, u64), Option<super::macos::smoothing::HintMetrics>>,
    pub bytes: Vec<u8>,
}

impl GpuMaskScratch {
    /// Full-capacity (`MAX_ROWS = 2048`) one-shot scratch used by `TextSystem::reconstruct_gpu_mask`.
    fn unbounded() -> Self {
        Self {
            store: outline::OutlineStore::default(),
            texels: Vec::new(),
            face_kinds: FxHashMap::default(),
            hint_metrics: FxHashMap::default(),
            bytes: Vec::new(),
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn with_max_rows(rows: u32) -> Self {
        let mut scratch = Self::default();
        scratch.store.limit_rows(rows);
        scratch
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn store_generation(&self) -> u64 {
        self.store.generation()
    }
}

impl Default for GpuMaskScratch {
    fn default() -> Self {
        let mut store = outline::OutlineStore::default();
        // Cap scratch texels at 64 rows (1 MiB) and reset in place via `begin_frame(false)` if
        // filled (falling back to a one-shot full-capacity store for any single complex outline).
        store.limit_rows(64);
        Self {
            store,
            texels: Vec::new(),
            face_kinds: FxHashMap::default(),
            hint_metrics: FxHashMap::default(),
            bytes: Vec::new(),
        }
    }
}

/// Whether a Windfoil `GlyphKey::apple` tag uses CoreGraphics' small-size y autohint.
pub fn gpu_mask_needs_cg_hint(tag: u8) -> bool {
    smoothing_from_key_tag(tag)
        .and_then(FontSmoothing::look)
        .is_some_and(|l| l.hint == coretext_match::OutlineHint::CoreGraphics)
}

enum CgHintSource<'a> {
    Live(&'a super::macos::smoothing::Smoothing, Option<ApplePipeline>),
    OffThread(Option<ApplePipeline>),
}

/// Reconstructs raw `raw_w × h` coverage bytes (`raw_w` = 3× pixel width when `lcd`) for a
/// settled `Residency::GpuMask` entry into `scratch.bytes`, reusing `scratch.store`,
/// `scratch.bytes`, and per-face metadata caches across calls.
///
/// Returns `true` when `scratch.bytes` holds the exact `raw_w * h` mask bytes; returns `false`
/// when the glyph cannot be reconstructed.
#[allow(clippy::too_many_arguments)]
pub fn reconstruct_gpu_mask_with_scratch(
    scratch: &mut GpuMaskScratch,
    key: &GlyphKey,
    raw_w: u32,
    h: u32,
    lcd: bool,
    blob: &[u8],
    coords: &[i16],
    apple_pipeline: Option<ApplePipeline>,
) -> bool {
    reconstruct_gpu_mask_inner(
        scratch,
        key,
        [0, 0],
        raw_w,
        h,
        lcd,
        blob,
        coords,
        CgHintSource::OffThread(apple_pipeline),
    )
}

#[allow(clippy::too_many_arguments)]
fn reconstruct_gpu_mask_inner(
    scratch: &mut GpuMaskScratch,
    key: &GlyphKey,
    at: [u32; 2],
    raw_w: u32,
    h: u32,
    lcd: bool,
    blob: &[u8],
    coords: &[i16],
    cg_hint: CgHintSource<'_>,
) -> bool {
    let Some(smoothing) = smoothing_from_key_tag(key.apple()) else {
        return false;
    };
    let Some(look) = smoothing.look() else {
        return false;
    };
    let Some(need) = (raw_w as usize).checked_mul(h as usize) else {
        return false;
    };
    let index = key.index();
    let glyph = key.glyph();
    let skew = key.skew();
    let Ok(font_ref) = FontRef::from_index(blob, index) else {
        return false;
    };
    let kind = *scratch
        .face_kinds
        .entry((key.font, index))
        .or_insert_with(|| face_kind(&font_ref));
    if kind == FaceKind::Color {
        return false;
    }
    let ppem = f32::from_bits(key.size);
    let hinting = outline_hinting(smoothing, kind, &font_ref, ppem);
    let tt_hinted = is_tt_hinted(hinting);
    let dilated = f64::from(f32::from_bits(key.dilation));
    let base_dilate = if smoothing == FontSmoothing::Windfoil && tt_hinted {
        dilated * (CJK_WEIGHT / outline::TEXT_WEIGHT)
    } else {
        dilated
    };
    let bold = if key.bold() {
        f64::from(synthetic_bold::stroke(ppem)) / 2.0
    } else {
        0.0
    };
    let radius = base_dilate + bold;
    let hint_values = if skew != 0 || tt_hinted || look.hint != coretext_match::OutlineHint::CoreGraphics {
        None
    } else {
        match cg_hint {
            CgHintSource::Live(apple, Some(pipeline)) => apple
                .hint_readonly(pipeline, &font_ref, (key.font, index, key.coords), coords, f64::from(ppem), radius)
                .map(|t| t.values),
            CgHintSource::Live(_, None) | CgHintSource::OffThread(None) => None,
            CgHintSource::OffThread(Some(pipeline)) => {
                let ppem_f64 = f64::from(ppem);
                if pipeline.hint && super::macos::smoothing::hint_eligible(ppem_f64) {
                    let metrics = *scratch
                        .hint_metrics
                        .entry((key.font, index, key.coords))
                        .or_insert_with(|| super::macos::smoothing::truetype_metrics(&font_ref, coords));
                    metrics.and_then(|m| {
                        super::macos::smoothing::autohint(
                            m,
                            ppem_f64,
                            if pipeline.dilate { radius } else { 0.0 },
                        )
                        .map(|t| t.values)
                    })
                } else {
                    None
                }
            }
        }
    };
    let okey = outline::Key {
        font: key.font,
        index,
        glyph,
        coords: key.coords,
        skew,
        hinted: hinting.key(),
    };
    let hint_need = if hint_values.is_some() { 3 } else { 0 };
    let mut extracted_meta = None;
    let first_og = match scratch.store.glyph_with(okey, &mut scratch.texels, |buf| {
        let meta = outline::extract_into(&font_ref, key.font, index, coords, glyph as u16, skew, hinting, buf)?;
        extracted_meta = Some(meta);
        Some(meta)
    }) {
        outline::Found::Outline(og) => Some(og),
        outline::Found::Empty => return false,
        outline::Found::Full => None,
    };
    let mut fallback_store: Option<outline::OutlineStore> = None;
    let resolved = if let Some(og) = first_og {
        match hint_values {
            None => Some((og, 0)),
            Some(values) => {
                let h_rec = scratch.store.hint(values);
                (h_rec != 0).then_some((og, h_rec))
            }
        }
    } else {
        None
    };
    let (og, hint_rec) = if let Some(pair) = resolved {
        pair
    } else {
        // Either the outline or its 3-texel hint overflowed `scratch.store`. Reset in place
        // (preserving its allocated buffer) so `scratch.store` stays clean (`full = false`) for
        // subsequent glyphs, then fit into the reset store or a one-shot full-capacity fallback.
        scratch.store.begin_frame(false);
        let Some(meta) = extracted_meta.or_else(|| {
            outline::extract_into(&font_ref, key.font, index, coords, glyph as u16, skew, hinting, &mut scratch.texels)
        }) else {
            return false;
        };
        if scratch.texels.len().saturating_add(hint_need) <= scratch.store.remaining_texels() {
            let outline::Found::Outline(og) =
                scratch.store.insert_glyph_texels(okey, &scratch.texels, meta.bbox, meta.upem)
            else {
                scratch.store.begin_frame(false);
                return false;
            };
            let h_rec = match hint_values {
                None => 0,
                Some(values) => {
                    let h = scratch.store.hint(values);
                    if h == 0 {
                        scratch.store.begin_frame(false);
                        return false;
                    }
                    h
                }
            };
            (og, h_rec)
        } else {
            // Single complex glyph (plus optional hint) exceeds the steady row cap: reconstruct
            // once in a full-capacity `OutlineStore::default()` without polluting `scratch.store`.
            let mut full = outline::OutlineStore::default();
            let outline::Found::Outline(og) =
                full.insert_glyph_texels(okey, &scratch.texels, meta.bbox, meta.upem)
            else {
                return false;
            };
            let h_rec = match hint_values {
                None => 0,
                Some(values) => {
                    let h = full.hint(values);
                    if h == 0 {
                        return false;
                    }
                    h
                }
            };
            fallback_store = Some(full);
            (og, h_rec)
        }
    };
    let store = fallback_store.as_ref().unwrap_or(&scratch.store);
    let (phase_x, _) = pen_phase(tt_hinted || look.whole_pens, key.subpx());
    let shift_y = key.subpy() as f32 / GLIDE_PHASES as f32;
    let o = Outline {
        pen: [phase_x, 0.0],
        scale: ppem / og.upem,
        zoom: 1.0,
        record: og.record,
        hint: hint_rec,
        radius: radius as f32,
        coverage: look.coverage as u32,
    };
    let [left, top, _, _] = mask_box(&o, og.bbox);
    let mut fill = Fill {
        record: og.record,
        hint: hint_rec,
        scale: o.scale,
        radius: o.radius,
        pen: [phase_x - left, shift_y - top],
        coverage: o.coverage,
    };
    if lcd {
        fill.pen[0] *= 3.0;
        fill.coverage = if key.apple() & crate::atlas::place::SUBPIXEL_BGR_KEY != 0 {
            crate::atlas::fill::COVERAGE_LCD_BGR
        } else {
            crate::atlas::fill::COVERAGE_LCD_RGB
        };
    }
    scratch.bytes.clear();
    scratch.bytes.reserve(need);
    outline::fill_mask(store, &fill, at, raw_w, h, &mut scratch.bytes);
    scratch.bytes.len() == need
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

/// Whether `font` draws colour glyphs or claims CJK scripts.
fn face_kind(font: &FontRef<'_>) -> FaceKind {
    if [tags::COLR, tags::CBDT, tags::SBIX, tags::SVG].iter().any(|&tag| font.table_data(tag).is_some()) {
        return FaceKind::Color;
    }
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
/// Re-extracts one glyph outline directly from an in-scope [`Face`] into a scratch
/// [`outline::OutlineStore`] (O(1), without scanning `OutlineStore::glyphs` or `hints`).
fn rebuild_outline_for_face(
    face: &Face,
    coords: &[i16],
    glyph: u32,
    hinting: outline::Hinting,
    hint_values: Option<[f64; 11]>,
    fill: &Fill,
) -> Option<(outline::OutlineStore, Fill)> {
    let font_ref = FontRef::from_index(face.font.data.as_ref(), face.font.index).ok()?;
    let key = outline::Key {
        font: face.font.data.id(),
        index: face.font.index,
        glyph,
        coords: face.coords_key,
        skew: face.skew,
        hinted: hinting.key(),
    };
    let mut store = outline::OutlineStore::default();
    let record = match outline::extract_into_store(&mut store, key, &font_ref, key.font, key.index, coords, glyph as u16, face.skew, hinting, || ()) {
        outline::Found::Outline(g) => g.record,
        _ => return None,
    };
    let hint = match hint_values {
        Some(v) => store.hint(v),
        None if fill.hint == 0 => 0,
        None => return None,
    };
    Some((store, Fill { record, hint, ..*fill }))
}

/// Selects the outline hinting policy for a non-colour face under `smoothing` at `ppem`.
///
/// Small CJK faces (`ppem <= CJK_HINT_MAX`) use TrueType bytecode hinting: `SmoothLcd`
/// ([`outline::Hinting::TrueType`]) when horizontal subpixels are available, and full X+Y
/// [`outline::Hinting::Mono`] in grayscale modes so vertical stems snap alongside horizontal bars.
fn outline_hinting(
    smoothing: FontSmoothing,
    kind: FaceKind,
    font_ref: &FontRef<'_>,
    ppem: f32,
) -> outline::Hinting {
    let look = smoothing.look().map(|l| l.hint);
    if look == Some(coretext_match::OutlineHint::Auto) {
        outline::Hinting::Auto(ppem)
    } else if kind == FaceKind::Cjk && ppem <= CJK_HINT_MAX {
        if smoothing.lcd() {
            outline::Hinting::TrueType(ppem)
        } else {
            outline::Hinting::Mono(ppem)
        }
    // iOS takes this branch with the other platforms: the macOS exception is unmeasured there.
    } else if cfg!(not(target_os = "macos"))
        && look == Some(coretext_match::OutlineHint::DirectWrite)
        && kind == FaceKind::Hinted
        && gasp_grid_fits(font_ref, ppem)
    {
        outline::Hinting::Vertical(ppem)
    } else {
        outline::Hinting::None
    }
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