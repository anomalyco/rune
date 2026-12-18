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

use std::cell::RefCell;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use rune_core::fx::FxHashMap;

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection as Collection;
struct PlatformText<'a> {
    text: &'a str,
    size: f32,
    weight: f32,
    italic: bool,
    rtl: bool,
    language: Option<&'a str>,
    units: &'a [u32],
    graphemes: &'a [u32],
}

struct PlatformGlyph {
    id: u32,
    advance: f32,
    x_offset: f32,
}
use wasm_bindgen::prelude::*;

use super::web_fallback::{
    DEFAULT_WEB_SANS, PLATFORM_FAMILY_NAME, PlatformFamilyScope, format_canvas_font,
};
use super::width_cache::{
    CachedWidths, FontKey, MAX_SINGLE_CACHED_PREFIXES, WidthCache, collect_cacheable_prefixes,
    sanitize_prefix,
};

/// The family every stack ends in.
pub const FAMILY: &[&str] = &[PLATFORM_FAMILY_NAME];
/// The glyph that draws nothing: a unit's graphemes after the one carrying its image, a space.
const BLANK: u32 = 1;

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
    ) -> Vec<f64>;
    fn rasterize(font: &str, text: &str, rtl: bool, lang: &str, phase: f64) -> Vec<u8>;
    #[wasm_bindgen(js_name = rasterizeBatch)]
    fn rasterize_batch_js(
        font: &str,
        rtl: bool,
        lang: &str,
        texts: &str,
        text_ends: &[u32],
        phases: &[f64],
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
    BLOB.get_or_init(|| FontBlob::from_vec(font())).clone()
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
    shape(
        &PlatformText { text: run_text, size, weight, italic, rtl, language, units, graphemes },
        &mut out,
    );
    out.into_iter().map(|g| (g.id, g.advance, g.x_offset)).collect()
}

/// What a glyph id draws: a unit of text in a style and browser CSS family stack.
#[derive(Clone, PartialEq, Eq)]
struct Unit {
    text: String,
    family: String,
    weight: u16,
    italic: bool,
    rtl: bool,
    lang: String,
    generation: u32,
}

/// Inline index bucket for hash-indexed tables (zero heap allocation without collisions).
enum Bucket {
    One(u32),
    Many(Vec<u32>),
}

impl Bucket {
    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::One(idx) => std::slice::from_ref(idx),
            Self::Many(idxs) => idxs,
        }
    }

    fn push(&mut self, idx: u32) {
        match self {
            Self::One(first) => *self = Self::Many(vec![*first, idx]),
            Self::Many(idxs) => idxs.push(idx),
        }
    }
}

/// Borrowed lookup key matching [`Unit`] without allocating owned strings on warm hits.
#[derive(Clone, Copy)]
pub(super) struct UnitKey<'a> {
    pub(super) text: &'a str,
    pub(super) family: &'a str,
    pub(super) weight: u16,
    pub(super) italic: bool,
    pub(super) rtl: bool,
    pub(super) lang: &'a str,
    pub(super) generation: u32,
}

impl UnitKey<'_> {
    #[inline]
    fn matches(self, unit: &Unit) -> bool {
        unit.weight == self.weight
            && unit.italic == self.italic
            && unit.rtl == self.rtl
            && unit.generation == self.generation
            && unit.text == self.text
            && unit.family == self.family
            && unit.lang == self.lang
    }

    fn owned(self) -> Unit {
        Unit {
            text: self.text.to_owned(),
            family: self.family.to_owned(),
            weight: self.weight,
            italic: self.italic,
            rtl: self.rtl,
            lang: self.lang.to_owned(),
            generation: self.generation,
        }
    }
}

#[derive(Default)]
pub(super) struct Units {
    // Unbounded table keyed by rendered text: keep `RandomState` digests against HashDoS,
    // then index the already-keyed `u64` digest in `FxHashMap` without double SipHash.
    hasher: RandomState,
    ids: FxHashMap<u64, Bucket>,
    units: Vec<Unit>,
}

impl Units {
    pub(super) fn id_of_borrowed(&mut self, key: UnitKey<'_>) -> u32 {
        let digest = self.hasher.hash_one((
            key.text, key.family, key.weight, key.italic, key.rtl, key.lang, key.generation,
        ));
        self.id_of_with_digest(digest, key)
    }

    pub(super) fn id_of_with_digest(&mut self, digest: u64, key: UnitKey<'_>) -> u32 {
        let Self { ids, units, .. } = self;
        match ids.entry(digest) {
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                for &idx in slot.get().as_slice() {
                    if key.matches(&units[idx as usize]) {
                        return idx + BLANK + 1;
                    }
                }
                let idx = units.len() as u32;
                units.push(key.owned());
                slot.get_mut().push(idx);
                idx + BLANK + 1
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                let idx = units.len() as u32;
                units.push(key.owned());
                slot.insert(Bucket::One(idx));
                idx + BLANK + 1
            }
        }
    }
}

const SCRATCH_CAP: usize = 64;

#[inline]
fn trim_vec<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > SCRATCH_CAP {
        v.shrink_to(SCRATCH_CAP);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WidthSource { Cached(usize), Measured(usize) }

struct UnitPlan { start: usize, end: usize, word_end: usize, first: usize, last: usize, inked: usize, word_widths: Option<WidthSource> }

#[derive(Default)]
struct RunUnits {
    // Keyed by arbitrary run text: use `RandomState` digests so crafted collisions stay bounded.
    hasher: RandomState,
    index: FxHashMap<u64, Bucket>,
    entries: Vec<(usize, usize, usize, WidthSource)>,
}

impl RunUnits {
    fn get(&self, run_text: &str, text: &str, count: usize) -> Option<WidthSource> {
        let bucket = self.index.get(&self.hasher.hash_one((text, count)))?;
        bucket.as_slice().iter().find_map(|&idx| {
            let (start, end, n, src) = self.entries[idx as usize];
            (n == count && &run_text[start..end] == text).then_some(src)
        })
    }

    fn insert(&mut self, run_text: &str, start: usize, end: usize, count: usize, src: WidthSource) {
        let text = &run_text[start..end];
        let digest = self.hasher.hash_one((text, count));
        let Self { index, entries, .. } = self;
        match index.entry(digest) {
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                for &idx in slot.get().as_slice() {
                    let e = &mut entries[idx as usize];
                    if e.2 == count && &run_text[e.0..e.1] == text {
                        *e = (start, end, count, src);
                        return;
                    }
                }
                let idx = entries.len() as u32;
                entries.push((start, end, count, src));
                slot.get_mut().push(idx);
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                let idx = entries.len() as u32;
                entries.push((start, end, count, src));
                slot.insert(Bucket::One(idx));
            }
        }
    }

    fn clear_and_trim(&mut self) {
        self.index.clear();
        if self.index.capacity() > SCRATCH_CAP {
            self.index.shrink_to(SCRATCH_CAP);
        }
        trim_vec(&mut self.entries);
    }

    fn take(&mut self) -> Self {
        Self { hasher: self.hasher.clone(), index: std::mem::take(&mut self.index), entries: std::mem::take(&mut self.entries) }
    }
}

#[derive(Default)]
struct ShapeScratch {
    plans: Vec<UnitPlan>, spans: Vec<u32>, prefix_ends: Vec<u32>,
    cached_widths: Vec<CachedWidths>, run_units: RunUnits,
    // `(start, end, prefix_base, prefix_count)` byte ranges into `run.text`.
    uncached: Vec<(usize, usize, usize, usize)>,
}

struct ShapeScratchGuard(Option<ShapeScratch>);

impl ShapeScratchGuard {
    fn take() -> Self {
        Self(Some(SHAPE_SCRATCH.with_borrow_mut(|s| ShapeScratch {
            plans: std::mem::take(&mut s.plans), spans: std::mem::take(&mut s.spans),
            prefix_ends: std::mem::take(&mut s.prefix_ends), cached_widths: std::mem::take(&mut s.cached_widths),
            run_units: s.run_units.take(), uncached: std::mem::take(&mut s.uncached),
        })))
    }
}

impl Drop for ShapeScratchGuard {
    fn drop(&mut self) {
        if let Some(mut s) = self.0.take() {
            trim_vec(&mut s.plans); trim_vec(&mut s.spans); trim_vec(&mut s.prefix_ends);
            trim_vec(&mut s.cached_widths); s.run_units.clear_and_trim(); trim_vec(&mut s.uncached);
            SHAPE_SCRATCH.with_borrow_mut(|slot| *slot = s);
        }
    }
}

thread_local! {
    static UNITS: RefCell<Units> = RefCell::default();
    static WIDTH_CACHE: RefCell<WidthCache> = RefCell::default();
    static FAMILY_SCOPE: RefCell<Option<PlatformFamilyScope>> = const { RefCell::new(None) };
    static SHAPE_SCRATCH: RefCell<ShapeScratch> = RefCell::default();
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

/// Parley's shaper for the face: one glyph per grapheme. Each unit's trailing white space is
/// blank glyphs of their own, so a space a line hangs past its end never moves the image.
/// Batches every unique uncached word prefix and space advance in the run into a single JS call
/// while serving previously measured units directly from `WIDTH_CACHE`.
fn shape(run: &PlatformText<'_>, out: &mut Vec<PlatformGlyph>) {
    let weight = run.weight.round().clamp(1.0, 1000.0) as u16;
    let lang = run.language.unwrap_or("");
    let family = FAMILY_SCOPE.with_borrow(|scope| {
        scope
            .as_ref()
            .map_or(DEFAULT_WEB_SANS, |s| s.resolve(run.text))
            .to_owned()
    });
    let current_gen = generation();
    let font = format_canvas_font(run.size, weight, run.italic, &family);
    let font_key = FontKey { font: font.clone(), rtl: run.rtl, lang: lang.to_owned() };
    let end_of = |i: usize, ends: &[u32]| ends.get(i).map_or(run.text.len(), |&e| e as usize);

    let mut scratch_guard = ShapeScratchGuard::take();
    // Run-local storage of cached hits so clearing `WIDTH_CACHE` at capacity during insertion
    // can never drop widths needed by this run, plus within-run deduplication of uncached units.
    let ShapeScratch { plans, spans, prefix_ends, cached_widths, run_units, uncached } =
        scratch_guard.0.as_mut().expect("ShapeScratchGuard active");
    plans.reserve(run.units.len());

    // Track monotonic UTF-16 offset into `run.text` in O(run.text.len()).
    let mut byte_cursor = 0usize;
    let mut utf16_cursor = 0u32;
    let utf16_at = |byte_pos: usize, byte_cursor: &mut usize, utf16_cursor: &mut u32| -> u32 {
        if byte_pos > *byte_cursor {
            *utf16_cursor += run.text[*byte_cursor..byte_pos].encode_utf16().count() as u32;
            *byte_cursor = byte_pos;
        }
        *utf16_cursor
    };

    WIDTH_CACHE.with_borrow_mut(|cache| {
        cache.sync_generation(current_gen);
        let bucket = cache.get_bucket(&font_key);
        for (u, &start) in run.units.iter().enumerate() {
            let (start, end) = (start as usize, end_of(u + 1, run.units));
            let first = run.graphemes.partition_point(|&g| (g as usize) < start);
            let last = run.graphemes.partition_point(|&g| (g as usize) < end);
            let graphemes = &run.graphemes[first..last];
            let mut inked = graphemes.len();
            while inked > 0
                && run.text[graphemes[inked - 1] as usize..end_of(first + inked, run.graphemes)]
                    .chars()
                    .all(char::is_whitespace)
            {
                inked -= 1;
            }
            let word_end = end_of(first + inked, run.graphemes).min(end);
            let word_widths = if word_end > start && inked > 0 {
                let word = &run.text[start..word_end];
                if let Some(src) = run_units.get(run.text, word, inked) {
                    Some(src)
                } else if let Some(hit) = bucket.and_then(|b| b.get(word)).filter(|w| w.len() == inked) {
                    let idx = cached_widths.len();
                    cached_widths.push(hit.clone());
                    let src = WidthSource::Cached(idx);
                    run_units.insert(run.text, start, word_end, inked, src);
                    Some(src)
                } else {
                    let base = prefix_ends.len();
                    let u16_start = utf16_at(start, &mut byte_cursor, &mut utf16_cursor);
                    let mut utf16 = 0u32;
                    for i in 0..inked {
                        let from = end_of(first + i, run.graphemes).min(word_end).max(start);
                        let to = end_of(first + i + 1, run.graphemes).min(word_end);
                        utf16 += run.text[from..to].encode_utf16().count() as u32;
                        prefix_ends.push(utf16);
                    }
                    let u16_end = utf16_at(word_end, &mut byte_cursor, &mut utf16_cursor);
                    spans.extend_from_slice(&[u16_start, u16_end, inked as u32]);
                    uncached.push((start, word_end, base, inked));
                    let src = WidthSource::Measured(base);
                    run_units.insert(run.text, start, word_end, inked, src);
                    Some(src)
                }
            } else {
                None
            };
            for i in inked..graphemes.len() {
                let s_from = graphemes[i] as usize;
                let s_to = end_of(first + i + 1, run.graphemes).min(end);
                let space = &run.text[s_from..s_to];
                if run_units.get(run.text, space, 1).is_some() {
                    continue;
                }
                if let Some(hit) = bucket.and_then(|b| b.get(space)).filter(|w| w.len() == 1) {
                    let idx = cached_widths.len();
                    cached_widths.push(hit.clone());
                    run_units.insert(run.text, s_from, s_to, 1, WidthSource::Cached(idx));
                    continue;
                }
                let base = prefix_ends.len();
                let u16_start = utf16_at(s_from, &mut byte_cursor, &mut utf16_cursor);
                let u16_end = utf16_at(s_to, &mut byte_cursor, &mut utf16_cursor);
                let u16_len = u16_end.saturating_sub(u16_start);
                spans.extend_from_slice(&[u16_start, u16_end, 1]);
                prefix_ends.push(u16_len);
                uncached.push((s_from, s_to, base, 1));
                run_units.insert(run.text, s_from, s_to, 1, WidthSource::Measured(base));
            }
            plans.push(UnitPlan { start, end, word_end, first, last, inked, word_widths });
        }
    });

    let measured = if prefix_ends.is_empty() {
        Vec::new()
    } else {
        measure_run(&font, run.text, run.rtl, lang, spans, prefix_ends)
    };

    if !uncached.is_empty() {
        let mut scratch: Vec<f32> = Vec::new();
        WIDTH_CACHE.with_borrow_mut(|cache| {
            cache.sync_generation(current_gen);
            for &(start, end, base, count) in uncached.iter() {
                if count > MAX_SINGLE_CACHED_PREFIXES {
                    continue;
                }
                let text = &run.text[start..end];
                if count == 1 {
                    if let Some(&raw) = measured.get(base) {
                        let w = raw as f32;
                        if w.is_finite() {
                            cache.insert(&font_key, text, CachedWidths::Single(w));
                        }
                    }
                } else if collect_cacheable_prefixes(&measured, base, count, &mut scratch)
                    && let Some(cw) = CachedWidths::from_slice(&scratch)
                {
                    cache.insert(&font_key, text, cw);
                }
            }
        });
    }

    let width_at = |src: WidthSource, i: usize, prev: f32| -> f32 {
        match src {
            WidthSource::Cached(ci) => cached_widths[ci].as_slice().get(i).copied().unwrap_or(prev),
            WidthSource::Measured(base) => {
                measured.get(base + i).map_or(prev, |&raw| sanitize_prefix(raw, prev))
            }
        }
    };

    let unit = |text: &str| {
        id_of_borrowed(UnitKey {
            text,
            family: &family,
            weight,
            italic: run.italic,
            rtl: run.rtl,
            lang,
            generation: current_gen,
        })
    };

    for plan in plans.iter() {
        let graphemes = &run.graphemes[plan.first..plan.last];
        let word = &run.text[plan.start..plan.word_end];
        let whole = word.chars().any(joins);
        let id = (whole && !word.is_empty()).then(|| unit(word));
        let carrier = if run.rtl { plan.inked.saturating_sub(1) } else { 0 };
        let mut before = 0.0f32;
        for i in 0..plan.inked {
            let width = plan.word_widths.map_or(before, |src| width_at(src, i, before));
            let id = match id {
                Some(id) if i == carrier => id,
                Some(_) => BLANK,
                None => unit(
                    &run.text[graphemes[i] as usize
                        ..end_of(plan.first + i + 1, run.graphemes).min(plan.word_end)],
                ),
            };
            out.push(PlatformGlyph { id, advance: width - before, x_offset: 0.0 });
            before = width;
        }
        for i in plan.inked..graphemes.len() {
            let space = &run.text
                [graphemes[i] as usize..end_of(plan.first + i + 1, run.graphemes).min(plan.end)];
            let width = run_units.get(run.text, space, 1).map_or(0.0, |src| width_at(src, 0, 0.0));
            out.push(PlatformGlyph { id: BLANK, advance: width, x_offset: 0.0 });
        }
    }
}

/// Whether `c` is in a script whose letters join, or stack and reorder across graphemes: Arabic,
/// Syriac, N'Ko, Mandaic, Mongolian, Adlam, Hanifi Rohingya, the Indic scripts and Tibetan,
/// Myanmar, Khmer and the other Brahmic scripts of Southeast Asia.
fn joins(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x08FF | 0x0900..=0x0DFF | 0x0F00..=0x0FFF | 0x1000..=0x109F | 0x1780..=0x18AF
        | 0x1A00..=0x1AAF | 0x1B00..=0x1C4F | 0xA800..=0xA8FF | 0xA980..=0xAAFF | 0xABC0..=0xABFF | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF | 0x10D00..=0x10D3F | 0x11000..=0x11FFF | 0x1E900..=0x1E95F)
}

/// A glyph's image at `size` device px, its pen `phase` px right of a whole pixel: `None` for
/// one that draws nothing. Text is a coverage mask; colour (emoji) premultiplied RGBA.
pub fn image(glyph: u32, size: f32, phase: f32) -> Option<Image> {
    let unit = UNITS.with_borrow(|u| u.units.get((glyph.checked_sub(BLANK + 1)?) as usize).cloned())?;
    let font = format_canvas_font(size, unit.weight, unit.italic, &unit.family);
    let bytes = rasterize(&font, &unit.text, unit.rtl, &unit.lang, f64::from(phase));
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
                let idx = glyph.checked_sub(BLANK + 1)? as usize;
                let unit = u.units.get(idx)?.clone();
                let font = format_canvas_font(size, unit.weight, unit.italic, &unit.family);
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
        joined.clear();
        text_ends.clear();
        phases.clear();
        indices.clear();
        let mut utf16 = 0u32;
        while pos < resolved.len() {
            let Some((f, u, phase)) = &resolved[pos] else {
                break;
            };
            if f != font || u.rtl != rtl || u.lang != lang {
                break;
            }
            joined.push_str(&u.text);
            utf16 += u.text.encode_utf16().count() as u32;
            text_ends.push(utf16);
            phases.push(*phase);
            indices.push(pos);
            pos += 1;
        }
        let packed = rasterize_batch_js(font, rtl, lang, &joined, &text_ends, &phases);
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
impl Units {
    pub(super) fn len(&self) -> usize {
        self.units.len()
    }

    pub(super) fn bucket_len(&self, digest: u64) -> usize {
        self.ids.get(&digest).map_or(0, |b| b.as_slice().len())
    }

    pub(super) fn text_of(&self, id: u32) -> Option<&str> {
        self.units.get(id.checked_sub(BLANK + 1)? as usize).map(|u| u.text.as_str())
    }
}

#[cfg(test)]
pub(super) fn assert_shape_scratch_reuse_and_trim() {
    let mut text = String::new();
    let mut ranges = Vec::with_capacity(128);
    for i in 0..128usize {
        let start = text.len();
        text.push_str(&i.to_string());
        ranges.push((start, text.len()));
        text.push(' ');
    }
    let dup_start = text.len();
    text.push('0');
    let dup_end = text.len();

    let before_idx_cap = {
        let mut outer = ShapeScratchGuard::take();
        let s = outer.0.as_mut().expect("outer scratch active");
        for (i, &(start, end)) in ranges.iter().enumerate() {
            s.plans.push(UnitPlan {
                start,
                end,
                word_end: end,
                first: 0,
                last: 0,
                inked: 1,
                word_widths: Some(WidthSource::Measured(i)),
            });
            s.spans.push(i as u32);
            s.prefix_ends.push(i as u32);
            s.cached_widths.push(CachedWidths::Single(i as f32));
            s.run_units.insert(&text, start, end, 1, WidthSource::Measured(i));
            s.uncached.push((start, end, i, 1));
        }
        assert_eq!(s.run_units.get(&text, &text[dup_start..dup_end], 1), Some(WidthSource::Measured(0)));
        assert_eq!(s.run_units.get(&text, &text[dup_start..dup_end], 2), None);
        assert!(s.plans.capacity() >= 128);
        assert!(s.run_units.index.capacity() >= 128);

        let inner = ShapeScratchGuard::take();
        let inner_s = inner.0.as_ref().expect("inner scratch active");
        assert!(inner_s.plans.is_empty());
        assert!(inner_s.run_units.entries.is_empty());
        drop(inner);

        s.run_units.index.capacity()
    };

    let reused = ShapeScratchGuard::take();
    let s = reused.0.as_ref().expect("reused scratch active");
    assert!(s.plans.is_empty() && s.plans.capacity() >= SCRATCH_CAP && s.plans.capacity() < 128);
    assert!(s.spans.is_empty() && s.spans.capacity() >= SCRATCH_CAP && s.spans.capacity() < 128);
    assert!(s.prefix_ends.is_empty() && s.prefix_ends.capacity() >= SCRATCH_CAP && s.prefix_ends.capacity() < 128);
    assert!(s.cached_widths.is_empty() && s.cached_widths.capacity() >= SCRATCH_CAP && s.cached_widths.capacity() < 128);
    assert!(s.uncached.is_empty() && s.uncached.capacity() >= SCRATCH_CAP && s.uncached.capacity() < 128);
    assert!(
        s.run_units.entries.is_empty()
            && s.run_units.entries.capacity() >= SCRATCH_CAP
            && s.run_units.entries.capacity() < 128
    );
    assert!(
        s.run_units.index.is_empty()
            && s.run_units.index.capacity() > 0
            && s.run_units.index.capacity() < before_idx_cap
    );
}
