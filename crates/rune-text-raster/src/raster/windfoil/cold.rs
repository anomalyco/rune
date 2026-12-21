//! Cold on-demand CPU readback and evicted-outline reconstruction helpers outlined from [`super`].

#![forbid(unsafe_code)]

use rune_core::HashMap as FxHashMap;
use rune_font::FontRef;
use rune_text_fonts::collection::FontCollection as Collection;

use super::{
    CJK_WEIGHT, FaceKind, face_kind, gpu_mask_needs_cg_hint, is_tt_hinted, mask_box,
    outline_hinting, pen_phase, smoothing_from_key_tag,
};
use crate::atlas::fill::{COVERAGE_LCD_BGR, COVERAGE_LCD_RGB, Fill};
use crate::atlas::place::{Face, GLIDE_PHASES, SUBPIXEL_BGR_KEY};
use crate::atlas::{Atlas, AtlasGlyph, GlyphKey, GlyphQuad};
use crate::outline::{self, Outline};
use crate::raster::coretext_match::{self, FontSmoothing};
use crate::raster::macos::{self, smoothing::ApplePipeline};
use crate::raster::{RasterState, synthetic_bold};

/// Reusable scratch state for batch `Residency::GpuMask` reconstruction on the mask-cache worker
/// thread: shares one bounded [`outline::OutlineStore`], one coverage `Vec<u8>`, and small
/// per-face caches across all reconstructed masks.
pub struct GpuMaskScratch {
    store: outline::OutlineStore,
    texels: Vec<[u32; 4]>,
    face_kinds: FxHashMap<(u64, u32), FaceKind>,
    hint_metrics: FxHashMap<(u64, u32, u64), Option<macos::smoothing::HintMetrics>>,
    pub bytes: Vec<u8>,
}

impl GpuMaskScratch {
    /// Full-capacity (`MAX_ROWS = 2048`) one-shot scratch used by `TextSystem::reconstruct_gpu_mask`.
    #[cold]
    #[inline(never)]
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
    #[cold]
    #[inline(never)]
    pub fn with_max_rows(rows: u32) -> Self {
        let mut scratch = Self::default();
        scratch.store.limit_rows(rows);
        scratch
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[cold]
    #[inline(never)]
    pub fn store_generation(&self) -> u64 {
        self.store.generation()
    }
}

impl Default for GpuMaskScratch {
    #[cold]
    #[inline(never)]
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

enum CgHintSource<'a> {
    Live(&'a macos::smoothing::Smoothing, Option<ApplePipeline>),
    OffThread(Option<ApplePipeline>),
}

struct MaskReadback<'a> {
    at: [u32; 2],
    raw_w: u32,
    h: u32,
    lcd: bool,
    blob: &'a [u8],
    coords: &'a [i16],
}

#[cold]
#[inline(never)]
pub(super) fn rebuild_outline_fill(
    raster: &RasterState,
    atlas: &Atlas,
    fonts: &Collection,
    fill: &Fill,
) -> Option<(outline::OutlineStore, Fill)> {
    let key = atlas.outlines.glyph_key_for_record(fill.record)?;
    let blob = raster.mask_font_blob(fonts, key.font)?;
    let font_ref = FontRef::from_index(blob.as_ref(), key.index).ok()?;
    let coords: &[i16] = raster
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

#[cold]
#[inline(never)]
pub(super) fn reconstruct_gpu_mask_at(
    raster: &RasterState,
    atlas: &Atlas,
    fonts: &Collection,
    key: &GlyphKey,
    g: AtlasGlyph,
    at: [u32; 2],
) -> Option<Vec<u8>> {
    let cg_pipeline = if gpu_mask_needs_cg_hint(key.apple()) {
        Some(atlas.cg_hint_pipeline()?)
    } else {
        None
    };
    let blob = raster.mask_font_blob(fonts, key.font)?;
    let coords: &[i16] = raster
        .outline_coords
        .get(&(key.font, key.index(), key.coords))
        .map_or(&[], |c| c.as_ref());
    let mut scratch = GpuMaskScratch::unbounded();
    let spec = MaskReadback {
        at,
        raw_w: u32::from(g.w),
        h: u32::from(g.h),
        lcd: g.lcd,
        blob: blob.as_ref(),
        coords,
    };
    reconstruct_gpu_mask_inner(&mut scratch, key, spec, CgHintSource::Live(&raster.apple, cg_pipeline))
        .then_some(scratch.bytes)
}

#[cold]
#[inline(never)]
pub(super) fn copy_glyph_mask_slow(
    raster: &RasterState,
    atlas: &Atlas,
    fonts: &Collection,
    quad: &GlyphQuad,
    out: &mut Vec<u8>,
) -> Option<(u32, u32)> {
    if let Some((fill, at, raw_w, h, lcd, w, need)) = atlas.outline_fill_for_quad(quad) {
        let (local_store, local_fill) = rebuild_outline_fill(raster, atlas, fonts, &fill)?;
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
    let raw = reconstruct_gpu_mask_at(raster, atlas, fonts, &key, g, [0, 0])?;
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

/// Reconstructs raw `raw_w × h` coverage bytes (`raw_w` = 3× pixel width when `lcd`) for a
/// settled `Residency::GpuMask` entry into `scratch.bytes`, reusing `scratch.store`,
/// `scratch.bytes`, and per-face metadata caches across calls.
///
/// Returns `true` when `scratch.bytes` holds the exact `raw_w * h` mask bytes; returns `false`
/// when the glyph cannot be reconstructed.
#[cold]
#[inline(never)]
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
    let spec = MaskReadback { at: [0, 0], raw_w, h, lcd, blob, coords };
    reconstruct_gpu_mask_inner(scratch, key, spec, CgHintSource::OffThread(apple_pipeline))
}

#[cold]
#[inline(never)]
fn reconstruct_gpu_mask_inner(
    scratch: &mut GpuMaskScratch,
    key: &GlyphKey,
    spec: MaskReadback<'_>,
    cg_hint: CgHintSource<'_>,
) -> bool {
    let MaskReadback { at, raw_w, h, lcd, blob, coords } = spec;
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
    let kind = *scratch.face_kinds.entry((key.font, index)).or_insert_with(|| face_kind(&font_ref));
    if matches!(kind, FaceKind::Color | FaceKind::Platform) { return false; }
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
                if pipeline.hint && macos::smoothing::hint_eligible(ppem_f64) {
                    let metrics = *scratch
                        .hint_metrics
                        .entry((key.font, index, key.coords))
                        .or_insert_with(|| macos::smoothing::truetype_metrics(&font_ref, coords));
                    metrics.and_then(|m| {
                        macos::smoothing::autohint(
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
        fill.coverage = if key.apple() & SUBPIXEL_BGR_KEY != 0 {
            COVERAGE_LCD_BGR
        } else {
            COVERAGE_LCD_RGB
        };
    }
    scratch.bytes.clear();
    scratch.bytes.reserve(need);
    outline::fill_mask(store, &fill, at, raw_w, h, &mut scratch.bytes);
    scratch.bytes.len() == need
}

/// Re-extracts one glyph outline directly from an in-scope [`Face`] into a scratch
/// [`outline::OutlineStore`] (O(1), without scanning `OutlineStore::glyphs` or `hints`).
#[cold]
#[inline(never)]
pub(super) fn rebuild_outline_for_face(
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
