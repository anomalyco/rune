//! In a browser, a face of last resort that the platform draws. A page can't read the system's
//! fonts, and web builds without embedded faces (or before late WOFF2 fonts arrive, or for
//! scripts like CJK/Arabic/Hindi/Thai and colour emoji) delegate to the browser. Every family
//! stack ends in "Rune Platform", a font with no outlines whose character map covers everything;
//! the run Parley gives it isn't shaped by HarfRust but by the browser (`platform_face`):
//! each unit a line can't break inside (a word, an ideograph, an emoji) is measured on an
//! offscreen 2D canvas using the run's resolved CSS family stack (preserving monospace, serif,
//! system UI, and host-page `@font-face` families), size, weight and style, its graphemes'
//! advances from measuring its prefixes. It's drawn there grapheme by grapheme, or whole where
//! its letters join (Arabic, Indic scripts), its first glyph in visual order carrying the word's
//! image. An image is an atlas mask like any glyph's (text) or an RGBA image like an emoji's
//! (colour), so the CPU and GPU renderers draw it as they draw any.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use wasm_bindgen::prelude::*;

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection as Collection;

use super::web_fallback::{
    DEFAULT_WEB_SANS, PLATFORM_FAMILY_NAME, PlatformFamilyScope, format_canvas_font,
};
#[cfg(test)]
use super::width_cache::{CachedWidths, SCRATCH_CAP, UnitMode, UnitPlan, WidthSource};
use super::width_cache::{
    PlatformGlyph, PlatformText, ShapeScratch, ShapeStore, Unit, WidthCache, sanitize_scale,
    shape_with_families,
};
pub(super) use super::width_cache::{UnitKey, Units};

/// The family every stack ends in.
pub const FAMILY: &[&str] = &[PLATFORM_FAMILY_NAME];

#[wasm_bindgen(module = "/src/fonts/platform_text.js")]
extern "C" {
    #[wasm_bindgen(js_name = measureRun)]
    fn measure_run(
        font: &str,
        text: &str,
        rtl: bool,
        lang: &str,
        spans: &[u32],
        ends: &[u32],
        scale: f64,
    ) -> Vec<f64>;
    fn rasterize(font: &str, text: &str, rtl: bool, lang: &str, phase: f64, scale: f64) -> Vec<u8>;
    #[wasm_bindgen(js_name = rasterizeBatch)]
    fn rasterize_batch_js(
        font: &str,
        rtl: bool,
        lang: &str,
        texts: &str,
        text_ends: &[u32],
        phases: &[f64],
        scale: f64,
    ) -> Vec<u8>;
}

static BLOB: OnceLock<FontBlob> = OnceLock::new();
/// Incremented whenever the host page's `document.fonts` finishes loading external CSS faces so
/// every `TextSystem` drops shaped caches and platform glyphs re-rasterize with the loaded faces.
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// Advances the browser platform font generation after external `document.fonts` faces load.
#[doc(hidden)]
pub fn bump_generation() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Current browser platform font generation, read lock-free.
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Acquire)
}

fn blob() -> FontBlob {
    BLOB.get_or_init(|| {
        if super::WEB_PLATFORM_TEXT {
            FontBlob::from_static(b"RUNE-PLATFORM")
        } else {
            FontBlob::from_vec(font())
        }
    })
    .clone()
}

/// Adds the face to `collection` and gives Parley its shaper.
pub fn register(collection: &mut Collection) {
    let blob = blob();
    collection.register_fonts(blob, None);
}

/// Whether `blob_id` is the platform's face.
#[inline]
pub fn is_blob(blob_id: u64) -> bool {
    BLOB.get().is_some_and(|b| b.id() == blob_id)
}

/// Whether `font` is the platform's face.
pub fn is(font: &crate::fonts::blob::FontData) -> bool {
    is_blob(font.data.id())
}

/// Measures the horizontal advance in device pixels of `text` using the browser's Canvas 2D
/// font stack for `css_family`, without touching layout or glyph caches.
pub fn advance(text: &str, size_px: f32, weight: f32, italic: bool, css_family: &str) -> Option<f32> {
    if text.is_empty() || !(size_px.is_finite() && size_px > 0.0) {
        return None;
    }
    let scale = current_scale();
    let logical_size = size_px / scale;
    if !(logical_size.is_finite() && logical_size > 0.0) {
        return None;
    }
    let len_utf16 = u32::try_from(text.encode_utf16().count()).ok()?;
    let canvas_weight = super::web_fallback::canvas_weight_for_run(weight, text);
    let font = format_canvas_font(logical_size, canvas_weight, italic, css_family);
    let widths = measure_run(&font, text, false, "", &[0, len_utf16, 1], &[len_utf16], f64::from(scale));
    let adv = *widths.first()? as f32;
    (adv.is_finite() && adv > 0.0).then_some(adv)
}

/// Shapes one engine run through the browser Canvas 2D platform face directly.
pub fn shape_engine_run(
    run_text: &str,
    size: f32,
    weight: f32,
    italic: bool,
    rtl: bool,
    language: Option<&str>,
    units: &[u32],
    graphemes: &[u32],
) -> Vec<(u32, f32, f32)> {
    let mut out = Vec::with_capacity(graphemes.len());
    let scale = current_scale();
    shape(
        &PlatformText { text: run_text, size, scale, weight, italic, rtl, language, units, graphemes },
        &mut out,
    );
    out.into_iter().map(|g| (g.id, g.advance, g.x_offset)).collect()
}

struct ShapeScratchGuard(Option<ShapeScratch>);

impl ShapeScratchGuard {
    fn take() -> Self {
        Self(Some(SHAPE_SCRATCH.with_borrow_mut(ShapeScratch::take)))
    }
}

impl Drop for ShapeScratchGuard {
    fn drop(&mut self) {
        if let Some(mut s) = self.0.take() {
            s.clear_and_trim();
            SHAPE_SCRATCH.with_borrow_mut(|slot| *slot = s);
        }
    }
}

thread_local! {
    static UNITS: RefCell<Units> = RefCell::default();
    static WIDTH_CACHE: RefCell<WidthCache> = RefCell::default();
    static FAMILY_SCOPE: RefCell<Option<PlatformFamilyScope>> = const { RefCell::new(None) };
    static SCALE_SCOPE: Cell<f32> = const { Cell::new(1.0) };
    static SHAPE_SCRATCH: RefCell<ShapeScratch> = RefCell::default();
}

struct ScaleGuard(f32);

impl Drop for ScaleGuard {
    fn drop(&mut self) {
        SCALE_SCOPE.set(self.0);
    }
}

/// Installs the active layout's device-pixel scale on this thread while `f` shapes or measures so
/// Canvas 2D keeps the logical CSS font size in `ctx.font` and scales via the context transform.
pub fn with_scale<R>(scale: f32, f: impl FnOnce() -> R) -> R {
    let prev = SCALE_SCOPE.replace(sanitize_scale(scale));
    let _guard = ScaleGuard(prev);
    f()
}

#[inline]
fn current_scale() -> f32 {
    sanitize_scale(SCALE_SCOPE.get())
}

struct ScopeGuard(Option<PlatformFamilyScope>);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        FAMILY_SCOPE.with_borrow_mut(|slot| {
            *slot = prev;
        });
    }
}

/// Installs `scope` on this thread while `f` shapes a layout so `platform_face::shape` inherits
/// the exact CSS family stack (sans, mono, or named host/system families) for each byte range.
pub fn with_family_scope<R>(scope: PlatformFamilyScope, f: impl FnOnce() -> R) -> R {
    let prev = FAMILY_SCOPE.with_borrow_mut(|slot| slot.replace(scope));
    let _guard = ScopeGuard(prev);
    f()
}

fn id_of_borrowed(key: UnitKey<'_>) -> u32 {
    UNITS.with_borrow_mut(|u| u.id_of_borrowed(key))
}

struct ThreadLocalStore;

impl ShapeStore for ThreadLocalStore {
    fn with_cache<R>(&mut self, f: impl FnOnce(&mut WidthCache) -> R) -> R {
        WIDTH_CACHE.with_borrow_mut(f)
    }

    fn intern_unit(&mut self, key: UnitKey<'_>) -> u32 {
        id_of_borrowed(key)
    }
}

/// Parley's shaper for the face: delegates FFI-free planning, caching, and glyph emission to
/// [`shape_with_families`], keeping `WIDTH_CACHE`, `UNITS`, and `FAMILY_SCOPE` unborrowed during each batched
/// `measureRun` JS call.
fn shape(run: &PlatformText<'_>, out: &mut Vec<PlatformGlyph>) {
    let lang = run.language.unwrap_or("");
    let (family, chunks): (String, Option<Vec<(std::ops::Range<usize>, String)>>) =
        FAMILY_SCOPE.with_borrow(|scope| match scope.as_ref() {
            Some(s) => match s.split_grapheme_families(run.text, run.graphemes) {
                Some(split) => (
                    String::new(),
                    Some(split.into_iter().map(|(r, f)| (r, f.to_owned())).collect()),
                ),
                None => (s.resolve(run.text).to_owned(), None),
            },
            None => (DEFAULT_WEB_SANS.to_owned(), None),
        });
    let current_gen = generation();
    let scale = f64::from(sanitize_scale(run.scale));
    let mut scratch_guard = ShapeScratchGuard::take();
    let scratch = scratch_guard.0.as_mut().expect("ShapeScratchGuard active");
    shape_with_families(
        run,
        &family,
        chunks.as_deref(),
        current_gen,
        scratch,
        &mut ThreadLocalStore,
        |font, text, spans, ends| measure_run(font, text, run.rtl, lang, spans, ends, scale),
        out,
    );
}

/// A glyph's image at `size` device px, its pen `phase` px right of a whole pixel: `None` for
/// one that draws nothing. Text is a coverage mask; colour (emoji) premultiplied RGBA.
pub fn image(glyph: u32, size: f32, phase: f32) -> Option<Image> {
    if !(size.is_finite() && size > 0.0) {
        return None;
    }
    let unit = UNITS.with_borrow(|u| u.get(glyph).cloned())?;
    let scale = sanitize_scale(f32::from_bits(unit.scale_bits));
    let logical_size = size / scale;
    if !(logical_size.is_finite() && logical_size > 0.0) {
        return None;
    }
    let font = format_canvas_font(logical_size, unit.weight, unit.italic, &unit.family);
    let bytes = rasterize(&font, &unit.text, unit.rtl, &unit.lang, f64::from(phase), f64::from(scale));
    let head = |i: usize| bytes.get(i * 4..i * 4 + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (w, h, left, top, color) = (head(0)?, head(1)?, head(2)?, head(3)?, head(4)? == 1);
    Some(Image { w: w as u32, h: h as u32, left, top, color, data: bytes[20..].to_vec() })
}

/// Batched rasterization of `(glyph, size, phase)` requests onto horizontal 2D canvas strips so
/// contiguous misses sharing `(font, rtl, lang)` complete in a single `getImageData` readback.
pub fn rasterize_batch(reqs: &[(u32, f32, f32)]) -> Vec<Option<Image>> {
    let mut results: Vec<Option<Image>> = (0..reqs.len()).map(|_| None).collect();
    if reqs.is_empty() {
        return results;
    }
    let resolved: Vec<Option<(String, Unit, f64)>> = UNITS.with_borrow(|u| {
        reqs.iter()
            .map(|&(glyph, size, phase)| {
                if !(size.is_finite() && size > 0.0) {
                    return None;
                }
                let unit = u.get(glyph)?.clone();
                let scale = sanitize_scale(f32::from_bits(unit.scale_bits));
                let logical_size = size / scale;
                if !(logical_size.is_finite() && logical_size > 0.0) {
                    return None;
                }
                let font = format_canvas_font(logical_size, unit.weight, unit.italic, &unit.family);
                Some((font, unit, f64::from(phase)))
            })
            .collect()
    });
    let mut joined = String::new();
    let mut text_ends: Vec<u32> = Vec::new();
    let mut phases: Vec<f64> = Vec::new();
    let mut indices: Vec<usize> = Vec::new();
    let mut pos = 0usize;
    while pos < resolved.len() {
        let Some((font, first_unit, _)) = &resolved[pos] else {
            pos += 1;
            continue;
        };
        let rtl = first_unit.rtl;
        let lang = first_unit.lang.as_str();
        let scale_bits = first_unit.scale_bits;
        joined.clear();
        text_ends.clear();
        phases.clear();
        indices.clear();
        let mut utf16 = 0u32;
        while pos < resolved.len() {
            let Some((f, u, phase)) = &resolved[pos] else {
                break;
            };
            if f != font || u.rtl != rtl || u.lang != lang || u.scale_bits != scale_bits {
                break;
            }
            joined.push_str(&u.text);
            utf16 += u.text.encode_utf16().count() as u32;
            text_ends.push(utf16);
            phases.push(*phase);
            indices.push(pos);
            pos += 1;
        }
        let scale = f64::from(sanitize_scale(f32::from_bits(scale_bits)));
        let packed = rasterize_batch_js(font, rtl, lang, &joined, &text_ends, &phases, scale);
        let mut off = 0usize;
        for &slot in &indices {
            let Some(hdr) = packed.get(off..off + 20) else {
                break;
            };
            let i32_at = |i: usize| {
                i32::from_le_bytes([hdr[i * 4], hdr[i * 4 + 1], hdr[i * 4 + 2], hdr[i * 4 + 3]])
            };
            let (w, h, left, top, color) =
                (i32_at(0), i32_at(1), i32_at(2), i32_at(3), i32_at(4) == 1);
            off += 20;
            if w <= 0 || h <= 0 {
                continue;
            }
            let (wu, hu) = (w as u32, h as u32);
            let len = (wu as usize)
                .saturating_mul(hu as usize)
                .saturating_mul(if color { 4 } else { 1 });
            let Some(payload) = packed.get(off..off + len) else {
                break;
            };
            off += len;
            results[slot] = Some(Image {
                w: wu,
                h: hu,
                left,
                top,
                color,
                data: payload.to_vec(),
            });
        }
    }
    results
}

pub struct Image {
    pub w: u32,
    pub h: u32,
    pub left: i32,
    pub top: i32,
    pub color: bool,
    pub data: Vec<u8>,
}

/// The face's file: no outlines, 65,535 glyphs (none drawn), a character map that sends every
/// character but controls, joiners, variation selectors, tags and private use to a glyph, and a
/// `wght` axis, so each run says which weight it asked for. Metrics are Inter's, so a line with
/// a platform run in it is as tall as one without.
fn font() -> Vec<u8> {
    const UPEM: u16 = 16384;
    const ASCENT: i16 = 15872;
    const DESCENT: i16 = -3968;
    const GLYPHS: u16 = 65535;
    let be16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_be_bytes());
    let be32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_be_bytes());

    let mut os2 = Vec::with_capacity(96);
    for x in [4u16, UPEM / 2, 400, 5, 0] { be16(&mut os2, x); }
    for x in [UPEM / 2, UPEM / 2, 0, 2048, UPEM / 2, UPEM / 2, 0, 6144, 819, 4096] { be16(&mut os2, x); }
    be16(&mut os2, 0);
    os2.extend_from_slice(&[0; 10]);
    for _ in 0..4 { be32(&mut os2, u32::MAX); }
    os2.extend_from_slice(b"RUNE");
    for x in [0x00C0u16, 0x20, 0xFFFF, ASCENT as u16, DESCENT as u16, 0, ASCENT as u16, (-DESCENT) as u16] { be16(&mut os2, x); }
    be32(&mut os2, 1);
    be32(&mut os2, 0);
    for x in [8192u16, 11469, 0, 32, 1] { be16(&mut os2, x); }

    // Every character a font could draw, in runs of at most 65,534, each to glyphs 1 on.
    const COVERED: &[(u32, u32)] = &[(0x20, 0x7E), (0xA0, 0x200A), (0x2010, 0x2027), (0x202F, 0x205F), (0x2070, 0xD7FF),
        (0xF900, 0xFDFF), (0xFE10, 0xFEFE), (0xFF00, 0xFFFD), (0x10000, 0xDFFFF)];
    let groups: Vec<(u32, u32)> = COVERED.iter().flat_map(|&(a, b)| (a..=b).step_by(65534).map(move |s| (s, (s + 65533).min(b)))).collect();
    let mut cmap = Vec::with_capacity(36 + 12 * groups.len());
    for x in [0u16, 2, 0, 4] { be16(&mut cmap, x); }
    be32(&mut cmap, 20);
    for x in [3u16, 10] { be16(&mut cmap, x); }
    be32(&mut cmap, 20);
    for x in [12u16, 0] { be16(&mut cmap, x); }
    be32(&mut cmap, 16 + 12 * groups.len() as u32);
    be32(&mut cmap, 0);
    be32(&mut cmap, groups.len() as u32);
    for (s, e) in &groups {
        be32(&mut cmap, *s);
        be32(&mut cmap, *e);
        be32(&mut cmap, 1);
    }

    let mut fvar = Vec::with_capacity(36);
    for x in [1u16, 0, 16, 2, 1, 20, 0, 8] { be16(&mut fvar, x); }
    fvar.extend_from_slice(b"wght");
    for x in [100u32, 400, 900] { be32(&mut fvar, x << 16); }
    for x in [0u16, 256] { be16(&mut fvar, x); }

    let mut head = Vec::with_capacity(54);
    for x in [0x0001_0000u32, 0x0001_0000, 0, 0x5F0F_3CF5] { be32(&mut head, x); }
    for x in [0x0003u16, UPEM] { be16(&mut head, x); }
    head.extend_from_slice(&[0; 16]);
    for x in [0i16, DESCENT, UPEM as i16, ASCENT] { be16(&mut head, x as u16); }
    for x in [0u16, 8, 2, 0, 0] { be16(&mut head, x); }

    let mut hhea = Vec::with_capacity(36);
    be32(&mut hhea, 0x0001_0000);
    for x in [ASCENT, DESCENT, 0] { be16(&mut hhea, x as u16); }
    for x in [UPEM, 0, 0, UPEM, 1, 0, 0, 0, 0, 0, 0, 0, 1] { be16(&mut hhea, x); }

    let mut hmtx = vec![0u8; 4 + 2 * (GLYPHS as usize - 1)];
    hmtx[..2].copy_from_slice(&UPEM.to_be_bytes());

    let mut maxp = Vec::with_capacity(6);
    be32(&mut maxp, 0x0000_5000);
    be16(&mut maxp, GLYPHS);

    let names: [(u16, &str); 5] = [(1, PLATFORM_FAMILY_NAME), (2, "Regular"), (4, PLATFORM_FAMILY_NAME), (6, "RunePlatform"), (256, "Weight")];
    let strings_len: usize = names.iter().map(|(_, s)| 2 * s.len()).sum();
    let mut name = Vec::with_capacity(6 + 12 * names.len() + strings_len);
    let mut strings = Vec::with_capacity(strings_len);
    for x in [0u16, names.len() as u16, 6 + 12 * names.len() as u16] { be16(&mut name, x); }
    for (id, s) in names {
        let at = strings.len() as u16;
        for unit in s.encode_utf16() { be16(&mut strings, unit); }
        for x in [3u16, 1, 0x409, id, strings.len() as u16 - at, at] { be16(&mut name, x); }
    }
    name.extend(strings);

    let mut post = Vec::with_capacity(32);
    for x in [0x0003_0000u32, 0] { be32(&mut post, x); }
    for x in [-1638i16, 819] { be16(&mut post, x as u16); }
    for _ in 0..5 { be32(&mut post, 0); }

    let tables: [(&[u8; 4], Vec<u8>); 9] = [(b"OS/2", os2), (b"cmap", cmap), (b"fvar", fvar), (b"head", head), (b"hhea", hhea),
        (b"hmtx", hmtx), (b"maxp", maxp), (b"name", name), (b"post", post)];
    let padded_len: usize = tables.iter().map(|(_, data)| data.len().div_ceil(4) * 4).sum();
    let mut out = Vec::with_capacity(12 + 16 * tables.len() + padded_len);
    be32(&mut out, 0x0001_0000);
    for x in [tables.len() as u16, 128, 3, 16 * tables.len() as u16 - 128] { be16(&mut out, x); }
    let mut offset = 12 + 16 * tables.len() as u32;
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        be32(&mut out, 0);
        be32(&mut out, offset);
        be32(&mut out, data.len() as u32);
        offset += (data.len() as u32).div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    out
}

#[cfg(test)]
#[path = "platform_face_tests.rs"]
mod tests;
