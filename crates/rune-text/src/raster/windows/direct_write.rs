//! DirectWrite rasterising glyphs as Chromium's Skia asks it to (`SkScalerContext_DW`): the
//! rendering mode its `gasp` rules pick, grid fitting on (Chromium's hinting is "medium"),
//! and the pen's x phase in the glyph's transform. Coverage is ClearType's three subpixels
//! averaged, Skia's A8 from LCD (`kGenA8FromLCD_Flag`): what Chromium draws with ClearType on
//! wherever it can't draw subpixel text. DirectWrite's own grayscale has 17 levels, and Skia's
//! gamma lifts its faintest into dots above and below round letters. The faces load from the
//! same bytes Parley shapes with, at the run's variation coordinates.

#![allow(unsafe_code)]

use std::ptr;

use rune_core::HashMap;
use rune_core::com::{ComPtr, IUnknown};
use rune_font::{F2Dot14, FontRef, tags};
use rune_win32::Win32::Foundation::RECT;

use super::{owner, skia_gamma};
use crate::dwrite_com::*;
use crate::{Atlas, AtlasGlyph, Rasterized};

/// Faces (a font at one set of variation coordinates), and font sources, kept before the cache
/// starts over.
const MAX_FACES: usize = 256;
/// Retention cap below which active `TextSystem::trim_unused` and idle `TextSystem::rest` calls
/// preserve warm DirectWrite faces/sources and the in-memory font file loader instead of forcing
/// synchronous COM rebuilds on the next uncached glyph, while retiring cleanly above the cap.
const SOFT_TRIM_MAX_FACES: usize = 64;

/// One glyph to rasterise: `key` names the face (font blob id, index, coordinates hash).
pub(crate) struct Job<'a> {
    pub font: &'a FontRef<'a>,
    /// The bytes `font` reads, kept alive for DirectWrite while it holds the font.
    pub blob: &'a crate::fonts::blob::FontBlob,
    pub key: (u64, u32, u64),
    pub coords: &'a [i16],
    pub glyph: u16,
    pub ppem: f32,
    /// The pen's x phase in device px (quarters, as Skia positions glyphs).
    pub phase_x: f32,
    /// Device px the mask moves down, for a gliding box.
    pub shift_y: f32,
    /// Synthetic oblique, in degrees.
    pub skew: u8,
    /// The text's luminance bucket ([`skia_gamma::bucket`]).
    pub lum: u8,
    /// A subpixel mask (`FontSmoothing::ClearType`): ClearType's three coverages a pixel, each
    /// through Skia's gamma, rather than their average.
    pub lcd: bool,
    /// When `lcd` is true, swap the outer red and blue subpixel coverages for a BGR panel.
    pub bgr: bool,
}

/// Fields drop in order: the faces and sources, whose files the loader serves, before the loader
/// and the factory it's registered with.
pub(crate) struct DirectWrite {
    faces: HashMap<(u64, u32, u64), Option<ComPtr<IDWriteFontFace>>>,
    /// Per font blob and index: its resource and the `gasp` facts the rendering mode needs.
    sources: HashMap<(u64, u32), Option<Source>>,
    /// Retired (unregistered and dropped) when sources clear so DirectWrite releases in-memory
    /// font file entries and their `Owner` blob references, then lazily recreated on the next miss.
    loader: Option<ComPtr<IDWriteInMemoryFontFileLoader>>,
    /// The same factory as IDWriteFactory2, whose glyph analysis takes a grid-fit mode.
    factory2: ComPtr<IDWriteFactory2>,
    factory: ComPtr<IDWriteFactory6>,
    tables: [Option<Box<[u8; 256]>>; 8],
    scratch: Vec<u8>,
}

struct Source {
    resource: ComPtr<IDWriteFontResource>,
    /// The `gasp` ranges (max ppem, behaviour) when its version is 1 or later.
    gasp: Option<Box<[(u16, u16)]>>,
    /// The font has TrueType bytecode (`maxp.maxSizeOfInstructions` above zero).
    hinted: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Source>() <= 32);

impl DirectWrite {
    fn create_and_register_loader(
        factory: &ComPtr<IDWriteFactory6>,
    ) -> Option<ComPtr<IDWriteInMemoryFontFileLoader>> {
        let mut raw = ptr::null_mut();
        // SAFETY: `factory` is a live `IDWriteFactory6` (inherits `IDWriteFactory5`).
        let hr = unsafe { (factory.vtbl().base.CreateInMemoryFontFileLoader)(factory.as_raw(), &mut raw) };
        // SAFETY: `CreateInMemoryFontFileLoader` succeeded and transferred one owned reference.
        let loader = hr.is_ok().then(|| unsafe { ComPtr::<IDWriteInMemoryFontFileLoader>::from_raw(raw) }).flatten()?;
        // SAFETY: `loader` inherits `IDWriteFontFileLoader` at vtable offset 0.
        let reg_hr = unsafe {
            (factory.vtbl().base.base.base.base.base.base.RegisterFontFileLoader)(
                factory.as_raw(),
                loader.as_raw(),
            )
        };
        reg_hr.is_ok().then_some(loader)
    }

    /// The shared DirectWrite factory, or None where the system lacks variable-font support
    /// (`IDWriteFactory6`, Windows 10 1803).
    pub(crate) fn new() -> Option<DirectWrite> {
        let factory = create_factory::<IDWriteFactory6>(DWRITE_FACTORY_TYPE_SHARED)?;
        let factory2 = factory.query_interface::<IDWriteFactory2>().ok()?;
        let loader = Self::create_and_register_loader(&factory)?;
        Some(DirectWrite { faces: HashMap::default(), sources: HashMap::default(), loader: Some(loader), factory2, factory, tables: Default::default(), scratch: Vec::new() })
    }

    /// Rasterises `job` into `atlas` with Skia's gamma table for its luminance; None when
    /// DirectWrite can't load its font (the caller then rasterises it itself).
    pub(crate) fn rasterize(&mut self, atlas: &mut Atlas, job: &Job<'_>) -> Option<Rasterized> {
        let (face, mode, em) = self.face(job)?;
        let index = job.glyph;
        let advance = 0.0f32;
        let offset = DWRITE_GLYPH_OFFSET::default();
        let run = DWRITE_GLYPH_RUN {
            fontFace: face.as_raw(),
            fontEmSize: em,
            glyphCount: 1,
            glyphIndices: &index,
            glyphAdvances: &advance,
            glyphOffsets: &offset,
            isSideways: 0,
            bidiLevel: 0,
        };
        let lean = (job.skew as f32).to_radians().tan();
        let transform = DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: -lean, m22: 1.0, dx: job.phase_x, dy: job.shift_y };
        let mut raw_analysis = ptr::null_mut();
        // SAFETY: `run` and `transform` borrow stack locals (and `face` stays alive until `drop(face)`).
        let hr = unsafe {
            (self.factory2.vtbl().CreateGlyphRunAnalysis)(
                self.factory2.as_raw(),
                &run,
                &transform,
                mode,
                DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_GRID_FIT_MODE_ENABLED,
                DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE,
                0.0,
                0.0,
                &mut raw_analysis,
            )
        };
        let made = if hr.is_ok()
            // SAFETY: `CreateGlyphRunAnalysis` succeeded and transferred one owned reference.
            && let Some(a) = unsafe { ComPtr::<IDWriteGlyphRunAnalysis>::from_raw(raw_analysis) }
        {
            let mut bounds = RECT::default();
            // SAFETY: `a` is a live `IDWriteGlyphRunAnalysis` and `bounds` is writable.
            if unsafe { (a.vtbl().GetAlphaTextureBounds)(a.as_raw(), DWRITE_TEXTURE_CLEARTYPE_3x1, &mut bounds) }.is_ok() {
                // Smoothed vertically, a glyph shifted down part of a pixel inks one more row.
                // Its unshifted mask keeps that row, empty, so a gliding glyph's quad keeps one
                // size across its y phases and moves rather than growing and shrinking.
                if job.shift_y == 0.0 && mode == DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC && bounds.bottom > bounds.top {
                    bounds.bottom += 1;
                }
                let (w, h) = ((bounds.right - bounds.left).max(0) as u32, (bounds.bottom - bounds.top).max(0) as u32);
                self.scratch.clear();
                self.scratch.resize((w * h * 3) as usize, 0);
                let ok = if w > 0 && h > 0 {
                    // SAFETY: `self.scratch` holds `w * h * 3` writable bytes for `CLEARTYPE_3x1`.
                    unsafe {
                        (a.vtbl().CreateAlphaTexture)(
                            a.as_raw(),
                            DWRITE_TEXTURE_CLEARTYPE_3x1,
                            &bounds,
                            self.scratch.as_mut_ptr(),
                            self.scratch.len() as u32,
                        )
                    }
                    .is_ok()
                } else {
                    true
                };
                if ok {
                    // Skia's A8 from LCD (`RGBToA8`): each pixel's three subpixel coverages, averaged.
                    if !job.lcd {
                        for i in 0..(w * h) as usize {
                            let rgb = &self.scratch[i * 3..i * 3 + 3];
                            self.scratch[i] = ((rgb[0] as u32 + rgb[1] as u32 + rgb[2] as u32) / 3) as u8;
                        }
                        self.scratch.truncate((w * h) as usize);
                    } else if job.bgr {
                        // DirectWrite `CLEARTYPE_3x1` emits spatial left-to-right coverages; swap outer
                        // R/B channels so the shared RGB `lcd_mask` shader drives BGR panels accurately.
                        crate::raster::subpixel::swap_lcd_bgr(&mut self.scratch);
                    }
                    Some((bounds, w, h))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        drop(face);
        let (bounds, w, h) = made?;
        if w == 0 || h == 0 || !self.scratch.iter().any(|&c| c != 0) {
            return Some(Rasterized::Empty);
        }
        let table = self.tables[job.lum as usize & 7].get_or_insert_with(|| Box::new(skia_gamma::table(job.lum)));
        for c in &mut self.scratch {
            *c = table[*c as usize];
        }
        let texels = if job.lcd { 3 } else { 1 };
        Some(match atlas.put(w * texels, h, &self.scratch, bounds.left, -bounds.top) {
            Some(g) => Rasterized::Placed(AtlasGlyph { lcd: job.lcd, ..g }),
            None => Rasterized::Unplaced,
        })
    }

    /// `job`'s face, the rendering mode Skia picks for its size and the em size to ask for.
    fn face(&mut self, job: &Job<'_>) -> Option<(ComPtr<IDWriteFontFace>, DWRITE_RENDERING_MODE, f32)> {
        let source_key = (job.key.0, job.key.1);
        if (self.faces.len() >= MAX_FACES && !self.faces.contains_key(&job.key))
            || (self.sources.len() >= MAX_FACES && !self.sources.contains_key(&source_key))
        {
            self.retire_loader();
        }
        let source = self
            .sources
            .entry(source_key)
            .or_insert_with(|| Self::make_source(&self.factory, &mut self.loader, job.font, job.blob, job.key.1))
            .as_ref()?;
        let (mode, em) = rendering_mode(source, job.ppem);
        let face = self.faces.entry(job.key).or_insert_with(|| {
            let axes = axis_values(job.font, job.coords);
            let mut raw = ptr::null_mut();
            // SAFETY: the resource outlives the call; DirectWrite copies the axis values.
            // `axes.as_ptr()` stays non-null even when empty (matching `_In_reads_`).
            let hr = unsafe {
                (source.resource.vtbl().CreateFontFace)(
                    source.resource.as_raw(),
                    DWRITE_FONT_SIMULATIONS_NONE,
                    axes.as_ptr(),
                    axes.len() as u32,
                    &mut raw,
                )
            };
            // SAFETY: `CreateFontFace` succeeded and transferred one owned reference (`IDWriteFontFace5`).
            let unk = hr.is_ok().then(|| unsafe { ComPtr::<IUnknown>::from_raw(raw) }).flatten()?;
            unk.query_interface::<IDWriteFontFace>().ok()
        });
        Some((face.clone()?, mode, em))
    }

    /// Drops faces, sources, and the registered in-memory loader so DirectWrite releases every
    /// in-memory font file reference and its `Owner` blob instead of accumulating them across resets.
    fn retire_loader(&mut self) {
        // Faces and sources reference files the loader serves: release them first.
        self.faces.clear();
        self.sources.clear();
        if let Some(loader) = self.loader.take() {
            // SAFETY: `loader` was registered with `self.factory` in `new` or `make_source`.
            let _hr = unsafe {
                (self.factory.vtbl().base.base.base.base.base.base.UnregisterFontFileLoader)(
                    self.factory.as_raw(),
                    loader.as_raw(),
                )
            };
        }
    }

    /// Unconditionally retires cached DirectWrite faces, sources, and the registered in-memory
    /// font file loader, releasing every `Owner` blob reference and freeing backing capacities.
    pub(crate) fn clear(&mut self) {
        if !self.faces.is_empty() || !self.sources.is_empty() || self.loader.is_some() {
            self.retire_loader();
        }
        self.scratch.clear();
        self.scratch.shrink_to(0);
        self.faces.shrink_to(0);
        self.sources.shrink_to(0);
    }

    pub(crate) fn trim(&mut self, idle_rest: bool) {
        self.scratch.clear();
        let scratch_cap = if idle_rest { 0 } else { 4096 };
        if self.scratch.capacity() > scratch_cap {
            self.scratch.shrink_to(scratch_cap);
        }
        if self.faces.len() > SOFT_TRIM_MAX_FACES
            || self.sources.len() > SOFT_TRIM_MAX_FACES
        {
            if !self.faces.is_empty() || !self.sources.is_empty() || self.loader.is_some() {
                self.retire_loader();
            }
            if self.faces.capacity() > 16 {
                self.faces.shrink_to(0);
            }
            if self.sources.capacity() > 16 {
                self.sources.shrink_to(0);
            }
        } else if idle_rest {
            // Keep warm `IDWriteFontFace` / `Source` entries (<= `SOFT_TRIM_MAX_FACES`) and the
            // registered in-memory loader alive across idle rest so the next uncached glyph avoids
            // synchronous COM loader + font face reconstruction (~1.4-1.6 ms), while shrinking
            // excess hash-map capacity with 2x hysteresis.
            let face_cap = self.faces.len().saturating_mul(2).max(16);
            if self.faces.capacity() > face_cap {
                self.faces.shrink_to(face_cap);
            }
            let source_cap = self.sources.len().saturating_mul(2).max(16);
            if self.sources.capacity() > source_cap {
                self.sources.shrink_to(source_cap);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn cached_counts(&self) -> (usize, usize) {
        (self.faces.len(), self.sources.len())
    }

    #[cfg(test)]
    pub(crate) fn insert_dummy_faces_for_test(&mut self, count: usize) {
        for i in 0..count {
            self.faces.insert((u64::MAX - i as u64, 0, 0), None);
        }
    }

    #[cfg(test)]
    pub(crate) fn loader_file_count(&self) -> u32 {
        // SAFETY: `GetFileCount` is a read-only COM query on a live `IDWriteInMemoryFontFileLoader`.
        self.loader.as_ref().map_or(0, |l| unsafe { (l.vtbl().GetFileCount)(l.as_raw()) })
    }

    fn make_source(
        factory: &ComPtr<IDWriteFactory6>,
        loader_slot: &mut Option<ComPtr<IDWriteInMemoryFontFileLoader>>,
        font: &FontRef<'_>,
        blob: &crate::fonts::blob::FontBlob,
        index: u32,
    ) -> Option<Source> {
        if loader_slot.is_none() {
            *loader_slot = Some(Self::create_and_register_loader(factory)?);
        }
        let loader = loader_slot.as_ref()?;
        let data = blob.as_ref();
        let owner = owner::new(blob.clone());
        let mut raw_file = ptr::null_mut();
        // SAFETY: `owner` keeps `data` alive for as long as DirectWrite holds the reference,
        // so it reads the bytes in place instead of copying them.
        let hr_file = unsafe {
            (loader.vtbl().CreateInMemoryFontFileReference)(
                loader.as_raw(),
                factory.as_raw(),
                data.as_ptr().cast(),
                data.len() as u32,
                owner.as_raw(),
                &mut raw_file,
            )
        };
        // SAFETY: `CreateInMemoryFontFileReference` succeeded and transferred one owned reference.
        let file = hr_file.is_ok().then(|| unsafe { ComPtr::<IDWriteFontFile>::from_raw(raw_file) }).flatten()?;
        let mut raw_res = ptr::null_mut();
        // SAFETY: `factory` and `file` are live DirectWrite COM objects.
        let hr_res = unsafe {
            (factory.vtbl().CreateFontResource)(factory.as_raw(), file.as_raw(), index, &mut raw_res)
        };
        // SAFETY: `CreateFontResource` succeeded and transferred one owned reference.
        let resource = hr_res.is_ok().then(|| unsafe { ComPtr::<IDWriteFontResource>::from_raw(raw_res) }).flatten()?;
        Some(Source { resource, gasp: gasp(font), hinted: hinted(font) })
    }
}

impl Drop for DirectWrite {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Skia's choice (`SkScalerContext_DW`): a `gasp` table of version 1 says per size whether to
/// smooth vertically; otherwise hinted fonts at 20 px and under render without it, at the
/// size GDI would round to.
fn rendering_mode(source: &Source, ppem: f32) -> (DWRITE_RENDERING_MODE, f32) {
    const SYMMETRIC_SMOOTHING: u16 = 0x0008;
    let gdi = ((ppem * 64.0).round() / 64.0).max(1.0);
    if let Some(ranges) = &source.gasp
        && let Some(&(_, flags)) = ranges.iter().find(|&&(max, _)| (gdi.round() as i32) <= max as i32)
    {
        let mode = if flags & SYMMETRIC_SMOOTHING != 0 { DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC } else { DWRITE_RENDERING_MODE_NATURAL };
        return (mode, ppem);
    }
    if ppem > 20.0 || !source.hinted { (DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, ppem) } else { (DWRITE_RENDERING_MODE_NATURAL, gdi) }
}

fn gasp(font: &FontRef<'_>) -> Option<Box<[(u16, u16)]>> {
    let t = font.table_data(tags::GASP)?;
    let u16_at = |i: usize| t.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    if u16_at(0)? < 1 { return None; }
    let n = u16_at(2)? as usize;
    (0..n).map(|i| Some((u16_at(4 + 4 * i)?, u16_at(6 + 4 * i)?))).collect()
}

fn hinted(font: &FontRef<'_>) -> bool {
    font.table_data(tags::MAXP)
        .filter(|t| t.len() >= 32 && t[0..4] == [0, 1, 0, 0])
        .is_some_and(|t| u16::from_be_bytes([t[26], t[27]]) > 0)
}

/// The user-space axis values whose normalized coordinates (after `avar`) are `coords`, which
/// DirectWrite normalizes again to the same ones.
fn axis_values(font: &FontRef<'_>, coords: &[i16]) -> Vec<DWRITE_FONT_AXIS_VALUE> {
    let Ok(Some(fvar)) = font.fvar() else {
        return Vec::new();
    };
    let avar = font.avar().ok().flatten();
    let mut loc = vec![F2Dot14::ZERO; fvar.axis_count() as usize];
    fvar.axes()
        .enumerate()
        .map(|(i, v)| {
            let target = coords.get(i).copied().unwrap_or(0);
            let value = if target == 0 {
                v.default_value.to_f32()
            } else {
                let mut first_at = |above: bool| {
                    let (mut lo, mut hi) = (v.min_value.to_f32(), v.max_value.to_f32());
                    for _ in 0..48 {
                        let mid = (lo + hi) * 0.5;
                        let _written = fvar.normalize_coords_into_slice(avar.as_ref(), &[(v.tag, mid)], &mut loc);
                        let n = loc[i].to_raw();
                        if n > target || (!above && n == target) { hi = mid } else { lo = mid }
                    }
                    hi
                };
                (first_at(false) + first_at(true)) * 0.5
            };
            DWRITE_FONT_AXIS_VALUE { axisTag: u32::from_le_bytes(v.tag.to_bytes()), value }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_rest_preserves_warm_faces_up_to_soft_cap_and_retires_above_cap() {
        let mut text = crate::TextSystem::default();
        text.set_font_smoothing(crate::FontSmoothing::DirectWrite);
        text.set_glyph_inks(rune_core::color::Color::WHITE, &[]);
        let style = crate::TextStyle::new(16.0, 400.0);
        let layout = text.layout_rich("Hello DirectWrite", &[], style, 1.0, None);
        let mut quads = Vec::new();
        text.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
        assert!(!quads.is_empty());

        let (initial_faces, initial_sources) = text.windows.direct_write_cached_counts();
        let initial_files = text.windows.direct_write_loader_file_count();
        assert!(initial_faces > 0 && initial_faces <= SOFT_TRIM_MAX_FACES);
        assert!(initial_sources > 0 && initial_sources <= SOFT_TRIM_MAX_FACES);
        assert!(initial_files > 0);

        // Both active soft trim (`trim_unused`) and idle `rest()` preserve warm COM faces/sources
        // and the registered loader while within `SOFT_TRIM_MAX_FACES` (64).
        text.trim_unused();
        assert_eq!(text.windows.direct_write_cached_counts(), (initial_faces, initial_sources));
        assert_eq!(text.windows.direct_write_loader_file_count(), initial_files);

        text.rest();
        assert_eq!(
            text.windows.direct_write_cached_counts(),
            (initial_faces, initial_sources),
            "idle rest must preserve warm DirectWrite faces/sources within SOFT_TRIM_MAX_FACES",
        );
        assert_eq!(
            text.windows.direct_write_loader_file_count(),
            initial_files,
            "idle rest must keep the DirectWrite in-memory loader warm within SOFT_TRIM_MAX_FACES",
        );

        // Exceeding `SOFT_TRIM_MAX_FACES` (64) retires faces, sources, and loader on idle rest too.
        text.windows.direct_write_insert_dummy_faces_for_test(SOFT_TRIM_MAX_FACES + 1);
        assert!(text.windows.direct_write_cached_counts().0 > SOFT_TRIM_MAX_FACES);
        text.rest();
        assert_eq!(text.windows.direct_write_cached_counts(), (0, 0));
        assert_eq!(text.windows.direct_write_loader_file_count(), 0);
    }

    #[test]
    fn trim_shrinks_scratch_while_clear_and_drop_release_loader_and_owner_blobs() {
        let Some(mut dw) = DirectWrite::new() else {
            return;
        };
        let mut text = crate::TextSystem::default();
        let style = crate::TextStyle::new(16.0, 400.0);
        let layout = text.layout_rich("Hello DirectWrite", &[], style, 1.0, None);
        let (font_blob, font_index, glyph_id) = layout
            .lines()
            .flat_map(|line| line.items())
            .find_map(|item| match item {
                crate::PositionedItem::GlyphRun(run) => {
                    let r = run.run();
                    let font = r.font();
                    let g = run.glyphs().next()?;
                    Some((font.blob.clone(), font.index, g.id as u16))
                }
                _ => None,
            })
            .expect("layout has a glyph run with at least one glyph");
        let font_ref = FontRef::from_index(font_blob.as_ref(), font_index).expect("valid font blob");
        let baseline_refs = font_blob.strong_count();

        let mut atlas = Atlas::new();
        let job = Job {
            font: &font_ref,
            blob: &font_blob,
            key: (1, font_index, 0),
            coords: &[],
            glyph: glyph_id,
            ppem: 16.0,
            phase_x: 0.0,
            shift_y: 0.0,
            skew: 0,
            lum: 0,
            lcd: false,
            bgr: false,
        };
        assert!(dw.rasterize(&mut atlas, &job).is_some());
        assert_eq!(dw.cached_counts(), (1, 1));
        assert_eq!(dw.loader_file_count(), 1);
        assert!(font_blob.strong_count() > baseline_refs);

        // Active trim keeps warm face + loader and caps scratch at 4096 B.
        dw.scratch.reserve(16_384);
        dw.trim(false);
        assert_eq!(dw.cached_counts(), (1, 1));
        assert_eq!(dw.loader_file_count(), 1);
        assert!(dw.scratch.capacity() <= 4096);

        // Idle rest keeps warm face + loader while shrinking scratch to 0 B.
        dw.trim(true);
        assert_eq!(dw.cached_counts(), (1, 1));
        assert_eq!(dw.loader_file_count(), 1);
        assert_eq!(dw.scratch.capacity(), 0);

        // Explicit `clear()` retires the loader and releases every `Owner` blob ref cleanly.
        dw.clear();
        assert_eq!(dw.cached_counts(), (0, 0));
        assert_eq!(dw.loader_file_count(), 0);
        assert_eq!(font_blob.strong_count(), baseline_refs);

        // Lazy reload after `clear()` works, and `Drop` releases the `Owner` blob ref cleanly.
        assert!(dw.rasterize(&mut atlas, &job).is_some());
        assert_eq!(dw.cached_counts(), (1, 1));
        assert_eq!(dw.loader_file_count(), 1);
        assert!(font_blob.strong_count() > baseline_refs);
        drop(dw);
        assert_eq!(font_blob.strong_count(), baseline_refs);
    }
}
