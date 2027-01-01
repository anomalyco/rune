//! Bounded per-font cache of browser-measured text unit prefix widths and FFI-free shaping logic
//! (`platform_face`).
//!
//! Kept free of browser FFI so native unit tests exercise eviction, generation invalidation,
//! zero-allocation lookups, and per-grapheme vs. prefix-delta shaping directly.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::rc::Rc;

use rune_core::fx::FxHashMap;

use super::system_fonts::is_cjk;
use super::web_fallback::{DEFAULT_WEB_SANS, canvas_weight_for_run};

/// The glyph that draws nothing: a unit's graphemes after the one carrying its image, or a space.
pub(super) const BLANK: u32 = 1;
/// Maximum retained capacity of each scratch vector across `shape_with` calls.
pub(super) const SCRATCH_CAP: usize = 64;
/// Maximum number of distinct `(font, unit)` entries retained across a generation.
pub(super) const MAX_WIDTH_CACHE_ENTRIES: usize = 4096;
/// Maximum total number of stored prefix width floats across all entries (~128 KiB).
pub(super) const MAX_WIDTH_CACHE_PREFIXES: usize = 32_768;
/// Units with more graphemes than this are not inserted so a single giant word cannot churn or
/// dominate the cache budget.
pub(super) const MAX_SINGLE_CACHED_PREFIXES: usize = 1024;

#[inline]
pub(super) fn sanitize_scale(scale: f32) -> f32 { if scale.is_finite() && scale > 0.0 { scale } else { 1.0 } }

pub(super) struct PlatformText<'a> {
    pub(super) text: &'a str, pub(super) size: f32, pub(super) scale: f32, pub(super) weight: f32,
    pub(super) italic: bool, pub(super) rtl: bool, pub(super) language: Option<&'a str>,
    pub(super) units: &'a [u32], pub(super) graphemes: &'a [u32],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PlatformGlyph { pub(super) id: u32, pub(super) advance: f32, pub(super) x_offset: f32 }

/// Converts a Canvas 2D prefix width to `f32` without clamping decreasing values (preserving exact
/// whole-word advances when contextual shaping or kerning narrows a prefix, e.g. `[10.0, 8.0]`),
/// returning `fallback` only for non-finite values (including `f64` overflow to `f32::INFINITY`).
#[inline]
pub(super) fn sanitize_prefix(raw: f64, fallback: f32) -> f32 {
    let w = raw as f32;
    if w.is_finite() { w } else { fallback }
}

/// Converts a span's raw Canvas 2D prefix measurements into `out` when all `count` values are
/// present and finite as `f32`, returning `false` (skipping cache insertion) otherwise.
pub(super) fn collect_cacheable_prefixes(
    measured: &[f64],
    base: usize,
    count: usize,
    out: &mut Vec<f32>,
) -> bool {
    out.clear();
    let Some(slice) = measured.get(base..base.saturating_add(count)) else {
        return false;
    };
    if slice.len() != count {
        return false;
    }
    out.reserve(count);
    for &raw in slice {
        let w = raw as f32;
        if !w.is_finite() {
            return false;
        }
        out.push(w);
    }
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct FontKey { pub(super) font: String, pub(super) rtl: bool, pub(super) lang: String, pub(super) scale_bits: u32 }

#[derive(Clone, Copy)]
pub(super) struct FontKeyRef<'a> { pub(super) font: &'a str, pub(super) rtl: bool, pub(super) lang: &'a str, pub(super) scale_bits: u32 }
pub(super) type WordBucket = HashMap<Box<str>, CachedWidths>;
impl FontKeyRef<'_> {
    fn matches(self, key: &FontKey) -> bool { key.scale_bits == self.scale_bits && key.rtl == self.rtl && key.font == self.font && key.lang == self.lang }
    fn owned(self) -> FontKey { FontKey { font: self.font.to_owned(), rtl: self.rtl, lang: self.lang.to_owned(), scale_bits: self.scale_bits } }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum CachedWidths {
    /// Single-grapheme unit (space, emoji, CJK ideograph, or 1-cluster word): zero heap alloc.
    Single(f32),
    /// Multi-grapheme cumulative prefix widths (`len >= 2`), reference-counted for O(1) hits.
    Multi(Rc<[f32]>),
}

impl CachedWidths {
    #[inline]
    pub(super) fn from_slice(widths: &[f32]) -> Option<Self> {
        match widths {
            [] => None,
            &[w] => Some(Self::Single(w)),
            many => Some(Self::Multi(Rc::from(many))),
        }
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[f32] {
        match self {
            Self::Single(w) => std::slice::from_ref(w),
            Self::Multi(ws) => ws,
        }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.as_slice().len()
    }
}

#[derive(Default)]
pub(super) struct WidthCache {
    generation: u32,
    entries: usize,
    total_prefixes: usize,
    // SipHash-1-3 (`RandomState`) digest of `(font, rtl, lang)` indexed in `FxHashMap` (like `Units`).
    hasher: RandomState, by_font: FxHashMap<u64, Bucket>, fonts: Vec<(FontKey, WordBucket)>,
}

impl WidthCache {
    pub(super) fn sync_generation(&mut self, gen_id: u32) {
        if self.generation != gen_id {
            self.clear();
            self.generation = gen_id;
        }
    }

    fn clear(&mut self) { self.by_font.clear(); self.fonts.clear(); self.entries = 0; self.total_prefixes = 0; }

    fn font_index(&self, key: FontKeyRef<'_>, digest: u64) -> Option<usize> {
        self.by_font.get(&digest)?.as_slice().iter().map(|&i| i as usize).find(|&i| key.matches(&self.fonts[i].0))
    }

    #[inline]
    pub(super) fn get_bucket(&self, font_key: FontKeyRef<'_>) -> Option<&WordBucket> {
        let idx = self.font_index(font_key, self.hasher.hash_one((font_key.font, font_key.rtl, font_key.lang, font_key.scale_bits)))?;
        Some(&self.fonts[idx].1)
    }

    pub(super) fn insert(&mut self, font_key: FontKeyRef<'_>, text: &str, widths: CachedWidths) {
        let new_len = widths.len();
        if new_len == 0 || new_len > MAX_SINGLE_CACHED_PREFIXES { return; }
        let digest = self.hasher.hash_one((font_key.font, font_key.rtl, font_key.lang, font_key.scale_bits));
        let mut idx = self.font_index(font_key, digest);
        if let Some(i) = idx && let Some(slot) = self.fonts[i].1.get_mut(text) {
            let next_prefixes = self.total_prefixes.saturating_sub(slot.len()).saturating_add(new_len);
            if next_prefixes <= MAX_WIDTH_CACHE_PREFIXES { *slot = widths; self.total_prefixes = next_prefixes; return; }
            self.clear(); idx = None;
        } else if self.entries.saturating_add(1) > MAX_WIDTH_CACHE_ENTRIES
            || self.total_prefixes.saturating_add(new_len) > MAX_WIDTH_CACHE_PREFIXES
        {
            self.clear(); idx = None;
        }
        let bucket = match idx {
            Some(i) => &mut self.fonts[i].1,
            None => {
                let i = self.fonts.len() as u32;
                self.fonts.push((font_key.owned(), HashMap::new()));
                self.by_font.entry(digest).and_modify(|b| b.push(i)).or_insert(Bucket::One(i));
                &mut self.fonts[i as usize].1
            }
        };
        bucket.insert(Box::from(text), widths);
        self.entries += 1; self.total_prefixes += new_len;
    }
}

/// What a glyph id draws: a unit of text in a style and browser CSS family stack.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Unit {
    pub(super) text: String,
    pub(super) family: String,
    pub(super) weight: u16,
    pub(super) italic: bool,
    pub(super) rtl: bool,
    pub(super) lang: String,
    pub(super) generation: u32,
    pub(super) scale_bits: u32,
}

/// Inline index bucket for hash-indexed tables (zero heap allocation without collisions).
pub(super) enum Bucket {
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
    pub(super) text: &'a str, pub(super) family: &'a str, pub(super) weight: u16,
    pub(super) italic: bool, pub(super) rtl: bool, pub(super) lang: &'a str,
    pub(super) generation: u32, pub(super) scale_bits: u32,
}

impl UnitKey<'_> {
    #[inline]
    fn matches(self, unit: &Unit) -> bool {
        unit.weight == self.weight && unit.italic == self.italic && unit.rtl == self.rtl
            && unit.generation == self.generation && unit.scale_bits == self.scale_bits
            && unit.text == self.text && unit.family == self.family && unit.lang == self.lang
    }

    fn owned(self) -> Unit {
        Unit {
            text: self.text.to_owned(), family: self.family.to_owned(), weight: self.weight,
            italic: self.italic, rtl: self.rtl, lang: self.lang.to_owned(),
            generation: self.generation, scale_bits: self.scale_bits,
        }
    }
}

#[derive(Default)]
pub(super) struct Units {
    // Preserves the previous `RandomState` / SipHash-1-3 baseline (randomized on native targets;
    // unrandomized on `wasm32-unknown-unknown`), indexing `u64` in `FxHashMap` without double SipHash.
    hasher: RandomState,
    ids: FxHashMap<u64, Bucket>,
    units: Vec<Unit>,
}

impl Units {
    pub(super) fn get(&self, glyph: u32) -> Option<&Unit> {
        self.units.get(glyph.checked_sub(BLANK + 1)? as usize)
    }

    pub(super) fn id_of_borrowed(&mut self, key: UnitKey<'_>) -> u32 {
        let digest = self.hasher.hash_one((
            key.text, key.family, key.weight, key.italic, key.rtl, key.lang, key.generation, key.scale_bits,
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

#[cfg(test)]
impl Units {
    pub(super) fn len(&self) -> usize { self.units.len() }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")), allow(dead_code))]
    pub(super) fn bucket_len(&self, digest: u64) -> usize {
        self.ids.get(&digest).map_or(0, |b| b.as_slice().len())
    }

    pub(super) fn text_of(&self, id: u32) -> Option<&str> { self.get(id).map(|u| u.text.as_str()) }
}

#[inline]
pub(super) fn trim_vec<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > SCRATCH_CAP {
        v.shrink_to(SCRATCH_CAP);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WidthSource { Cached(usize), Measured(usize) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnitMode {
    /// Joining/reordering script: measured via prefixes, rasterized once as the whole unit on `carrier`.
    Whole(WidthSource),
    /// Non-joining non-CJK multi-grapheme word: measured via cumulative prefixes to preserve kerning.
    Prefix(WidthSource),
    /// Empty, single-grapheme, or non-joining CJK/fullwidth punctuation unit: each grapheme measured
    /// and rasterized independently so contextual narrowing cannot shift isolated glyph advances.
    Isolated,
}

pub(super) struct UnitPlan {
    pub(super) start: usize, pub(super) end: usize, pub(super) word_end: usize,
    pub(super) first: usize, pub(super) last: usize, pub(super) inked: usize,
    pub(super) mode: UnitMode,
}

#[derive(Default)]
pub(super) struct RunUnits {
    // Preserves the previous `RandomState` / SipHash-1-3 baseline (randomized on native targets;
    // unrandomized on `wasm32-unknown-unknown`) for arbitrary run text slices.
    hasher: RandomState,
    pub(super) index: FxHashMap<u64, Bucket>,
    pub(super) entries: Vec<(usize, usize, usize, WidthSource)>,
}

impl RunUnits {
    pub(super) fn get(&self, run_text: &str, text: &str, count: usize) -> Option<WidthSource> {
        let bucket = self.index.get(&self.hasher.hash_one((text, count)))?;
        bucket.as_slice().iter().find_map(|&idx| {
            let (start, end, n, src) = self.entries[idx as usize];
            (n == count && &run_text[start..end] == text).then_some(src)
        })
    }

    pub(super) fn insert(&mut self, run_text: &str, start: usize, end: usize, count: usize, src: WidthSource) {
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

    fn clear(&mut self) {
        self.index.clear();
        self.entries.clear();
    }

    pub(super) fn clear_and_trim(&mut self) {
        self.index.clear();
        if self.index.capacity() > SCRATCH_CAP {
            self.index.shrink_to(SCRATCH_CAP);
        }
        trim_vec(&mut self.entries);
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")), allow(dead_code))]
    pub(super) fn take(&mut self) -> Self {
        Self { hasher: self.hasher.clone(), index: std::mem::take(&mut self.index), entries: std::mem::take(&mut self.entries) }
    }
}

#[derive(Default)]
pub(super) struct ShapeScratch {
    pub(super) plans: Vec<UnitPlan>, pub(super) spans: Vec<u32>, pub(super) prefix_ends: Vec<u32>,
    pub(super) cached_widths: Vec<CachedWidths>, pub(super) run_units: RunUnits,
    // `(start, end, prefix_base, prefix_count)` byte ranges into `run.text`.
    pub(super) uncached: Vec<(usize, usize, usize, usize)>, pub(super) font_buf: String,
}

/// Formats a Canvas 2D CSS `font` shorthand into `out`, matching `web_fallback::format_canvas_font`.
fn write_canvas_font(out: &mut String, size_px: f32, weight: u16, italic: bool, css_family: &str) {
    out.clear();
    let weight = weight.clamp(1, 1000);
    let size = if size_px.is_finite() && size_px > 0.0 { size_px } else { 14.0 };
    let family = if css_family.trim().is_empty() { DEFAULT_WEB_SANS } else { css_family };
    write!(out, "{}{weight} {size}px {family}", if italic { "italic " } else { "" }).ok();
}

/// Tracks monotonic UTF-16 offset into `run.text` in O(run.text.len()).
struct Utf16Cursor { byte: usize, utf16: u32, ascii: bool }

impl Utf16Cursor {
    fn at(&mut self, text: &str, byte_pos: usize) -> u32 {
        if byte_pos > self.byte {
            self.utf16 += if self.ascii { (byte_pos - self.byte) as u32 } else { text[self.byte..byte_pos].encode_utf16().count() as u32 };
            self.byte = byte_pos;
        }
        self.utf16
    }
}

#[inline]
fn end_of(text: &str, i: usize, ends: &[u32]) -> usize {
    ends.get(i).map_or(text.len(), |&e| e as usize)
}

impl ShapeScratch {
    fn clear(&mut self) {
        self.plans.clear(); self.spans.clear(); self.prefix_ends.clear();
        self.cached_widths.clear(); self.run_units.clear(); self.uncached.clear(); self.font_buf.clear();
    }

    pub(super) fn clear_and_trim(&mut self) {
        trim_vec(&mut self.plans); trim_vec(&mut self.spans); trim_vec(&mut self.prefix_ends);
        trim_vec(&mut self.cached_widths); self.run_units.clear_and_trim(); trim_vec(&mut self.uncached);
        self.font_buf.clear(); if self.font_buf.capacity() > SCRATCH_CAP { self.font_buf.shrink_to(SCRATCH_CAP); }
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")), allow(dead_code))]
    pub(super) fn take(&mut self) -> Self {
        Self {
            plans: std::mem::take(&mut self.plans), spans: std::mem::take(&mut self.spans),
            prefix_ends: std::mem::take(&mut self.prefix_ends), cached_widths: std::mem::take(&mut self.cached_widths),
            run_units: self.run_units.take(), uncached: std::mem::take(&mut self.uncached),
            font_buf: std::mem::take(&mut self.font_buf),
        }
    }

    fn plan_single(
        &mut self,
        run_text: &str,
        s_from: usize,
        s_to: usize,
        bucket: Option<&WordBucket>,
        cursor: &mut Utf16Cursor,
    ) {
        let seg = &run_text[s_from..s_to];
        if self.run_units.get(run_text, seg, 1).is_some() {
            return;
        }
        if let Some(hit) = bucket.and_then(|b| b.get(seg)).filter(|w| w.len() == 1) {
            let idx = self.cached_widths.len();
            self.cached_widths.push(hit.clone());
            self.run_units.insert(run_text, s_from, s_to, 1, WidthSource::Cached(idx));
            return;
        }
        let base = self.prefix_ends.len();
        let u16_start = cursor.at(run_text, s_from);
        let u16_end = cursor.at(run_text, s_to);
        let u16_len = u16_end.saturating_sub(u16_start);
        self.spans.extend_from_slice(&[u16_start, u16_end, 1]);
        self.prefix_ends.push(u16_len);
        self.uncached.push((s_from, s_to, base, 1));
        self.run_units.insert(run_text, s_from, s_to, 1, WidthSource::Measured(base));
    }

    fn plan_prefixes(
        &mut self,
        run: &PlatformText<'_>,
        start: usize,
        word_end: usize,
        first: usize,
        inked: usize,
        bucket: Option<&WordBucket>,
        cursor: &mut Utf16Cursor,
    ) -> WidthSource {
        let word = &run.text[start..word_end];
        if let Some(src) = self.run_units.get(run.text, word, inked) {
            return src;
        }
        if let Some(hit) = bucket.and_then(|b| b.get(word)).filter(|w| w.len() == inked) {
            let idx = self.cached_widths.len();
            self.cached_widths.push(hit.clone());
            let src = WidthSource::Cached(idx);
            self.run_units.insert(run.text, start, word_end, inked, src);
            return src;
        }
        let base = self.prefix_ends.len();
        let u16_start = cursor.at(run.text, start);
        let mut utf16 = 0u32;
        for i in 0..inked {
            let from = end_of(run.text, first + i, run.graphemes).min(word_end).max(start);
            let to = end_of(run.text, first + i + 1, run.graphemes).min(word_end);
            utf16 += if cursor.ascii { (to - from) as u32 } else { run.text[from..to].encode_utf16().count() as u32 };
            self.prefix_ends.push(utf16);
        }
        let u16_end = cursor.at(run.text, word_end);
        self.spans.extend_from_slice(&[u16_start, u16_end, inked as u32]);
        self.uncached.push((start, word_end, base, inked));
        let src = WidthSource::Measured(base);
        self.run_units.insert(run.text, start, word_end, inked, src);
        src
    }
}

/// Host access for [`shape_with`] so browser FFI `measureRun` executes with neither `WIDTH_CACHE`
/// nor `UNITS` borrowed.
pub(super) trait ShapeStore {
    fn with_cache<R>(&mut self, f: impl FnOnce(&mut WidthCache) -> R) -> R;
    fn intern_unit(&mut self, key: UnitKey<'_>) -> u32;
}

/// Shapes one run: one glyph per grapheme. Trailing white space is emitted as [`BLANK`] glyphs so
/// hanging spaces never shift rasterized images. Non-joining CJK and fullwidth punctuation units
/// are measured and rasterized grapheme-by-grapheme to avoid contextual prefix-width narrowing
/// mismatches (`chws`/`halt`/`palt`/`kern` or fallback switching), while Latin words keep prefix
/// kerning and joining scripts stay whole on their visual `carrier` grapheme.
pub(super) fn shape_with(
    run: &PlatformText<'_>,
    family: &str,
    current_gen: u32,
    scratch: &mut ShapeScratch,
    store: &mut impl ShapeStore,
    measure: impl FnOnce(&str, &[u32], &[u32]) -> Vec<f64>,
    out: &mut Vec<PlatformGlyph>,
) {
    debug_assert!(run.graphemes.is_sorted() && run.units.is_sorted() && run.units.last().is_none_or(|&u| u as usize <= run.text.len()));
    let scale = sanitize_scale(run.scale);
    let scale_bits = scale.to_bits();
    let logical_size = run.size / scale;
    if !(run.size.is_finite() && run.size > 0.0 && logical_size.is_finite() && logical_size > 0.0) {
        if let Some(&first_unit) = run.units.first() {
            let lo = run.graphemes.partition_point(|&g| g < first_unit);
            let hi = run.graphemes.partition_point(|&g| (g as usize) < run.text.len());
            out.extend(std::iter::repeat_n(PlatformGlyph { id: BLANK, advance: 0.0, x_offset: 0.0 }, hi.saturating_sub(lo)));
        }
        return;
    }
    let weight = canvas_weight_for_run(run.weight, run.text);
    let lang = run.language.unwrap_or("");
    let run_ascii = run.text.is_ascii();

    // Run-local storage of cached hits so clearing `WIDTH_CACHE` at capacity during insertion
    // can never drop widths needed by this run, plus within-run deduplication of uncached units.
    scratch.clear();
    write_canvas_font(&mut scratch.font_buf, logical_size, weight, run.italic, family);
    scratch.plans.reserve(run.units.len());

    let mut cursor = Utf16Cursor { byte: 0, utf16: 0, ascii: run_ascii };
    store.with_cache(|cache| {
        cache.sync_generation(current_gen);
        let bucket = cache.get_bucket(FontKeyRef { font: &scratch.font_buf, rtl: run.rtl, lang, scale_bits });
        let mut g_cursor = 0usize;
        for (u, &start) in run.units.iter().enumerate() {
            let (start, end) = (start as usize, end_of(run.text, u + 1, run.units));
            while g_cursor < run.graphemes.len() && (run.graphemes[g_cursor] as usize) < start { g_cursor += 1; }
            let first = g_cursor;
            while g_cursor < run.graphemes.len() && (run.graphemes[g_cursor] as usize) < end { g_cursor += 1; }
            let last = g_cursor;
            let graphemes = &run.graphemes[first..last];
            let mut inked = graphemes.len();
            while inked > 0
                && run.text
                    [graphemes[inked - 1] as usize..end_of(run.text, first + inked, run.graphemes)]
                    .chars()
                    .all(char::is_whitespace)
            {
                inked -= 1;
            }
            let word_end = end_of(run.text, first + inked, run.graphemes).min(end);
            let mode = if inked == 0 || word_end <= start {
                UnitMode::Isolated
            } else {
                let word = &run.text[start..word_end];
                if !run_ascii && word.chars().any(joins) {
                    UnitMode::Whole(scratch.plan_prefixes(
                        run, start, word_end, first, inked, bucket, &mut cursor,
                    ))
                } else if inked == 1 || (!run_ascii && word.chars().any(isolates_graphemes)) {
                    for i in 0..inked {
                        let g_from = graphemes[i] as usize;
                        let g_to = end_of(run.text, first + i + 1, run.graphemes).min(word_end);
                        scratch.plan_single(run.text, g_from, g_to, bucket, &mut cursor);
                    }
                    UnitMode::Isolated
                } else {
                    UnitMode::Prefix(scratch.plan_prefixes(
                        run, start, word_end, first, inked, bucket, &mut cursor,
                    ))
                }
            };
            for i in inked..graphemes.len() {
                let s_from = graphemes[i] as usize;
                let s_to = end_of(run.text, first + i + 1, run.graphemes).min(end);
                scratch.plan_single(run.text, s_from, s_to, bucket, &mut cursor);
            }
            scratch.plans.push(UnitPlan { start, end, word_end, first, last, inked, mode });
        }
    });

    let measured = if scratch.prefix_ends.is_empty() {
        Vec::new()
    } else {
        measure(&scratch.font_buf, &scratch.spans, &scratch.prefix_ends)
    };

    if !scratch.uncached.is_empty() {
        let mut tmp: Vec<f32> = Vec::new();
        let font_key = FontKeyRef { font: &scratch.font_buf, rtl: run.rtl, lang, scale_bits };
        store.with_cache(|cache| {
            cache.sync_generation(current_gen);
            for &(start, end, base, count) in &scratch.uncached {
                if count > MAX_SINGLE_CACHED_PREFIXES {
                    continue;
                }
                let text = &run.text[start..end];
                if count == 1 {
                    if let Some(&raw) = measured.get(base) {
                        let w = raw as f32;
                        if w.is_finite() {
                            cache.insert(font_key, text, CachedWidths::Single(w));
                        }
                    }
                } else if collect_cacheable_prefixes(&measured, base, count, &mut tmp)
                    && let Some(cw) = CachedWidths::from_slice(&tmp)
                {
                    cache.insert(font_key, text, cw);
                }
            }
        });
    }

    let width_at = |src: WidthSource, i: usize, prev: f32| -> f32 {
        match src {
            WidthSource::Cached(ci) => {
                scratch.cached_widths[ci].as_slice().get(i).copied().unwrap_or(prev)
            }
            WidthSource::Measured(base) => {
                measured.get(base + i).map_or(prev, |&raw| sanitize_prefix(raw, prev))
            }
        }
    };
    let single_width = |seg: &str| -> f32 {
        scratch.run_units.get(run.text, seg, 1).map_or(0.0, |src| width_at(src, 0, 0.0))
    };
    let mut unit = |text: &str| {
        store.intern_unit(UnitKey {
            text, family, weight, italic: run.italic, rtl: run.rtl, lang,
            generation: current_gen, scale_bits,
        })
    };

    for plan in &scratch.plans {
        let graphemes = &run.graphemes[plan.first..plan.last];
        match plan.mode {
            UnitMode::Whole(src) => {
                let id = unit(&run.text[plan.start..plan.word_end]);
                let carrier = if run.rtl { plan.inked.saturating_sub(1) } else { 0 };
                let mut before = 0.0f32;
                for i in 0..plan.inked {
                    let width = width_at(src, i, before);
                    let gid = if i == carrier { id } else { BLANK };
                    out.push(PlatformGlyph { id: gid, advance: width - before, x_offset: 0.0 });
                    before = width;
                }
            }
            UnitMode::Prefix(src) => {
                let mut before = 0.0f32;
                for i in 0..plan.inked {
                    let width = width_at(src, i, before);
                    let g_slice = &run.text[graphemes[i] as usize
                        ..end_of(run.text, plan.first + i + 1, run.graphemes).min(plan.word_end)];
                    out.push(PlatformGlyph {
                        id: unit(g_slice),
                        advance: width - before,
                        x_offset: 0.0,
                    });
                    before = width;
                }
            }
            UnitMode::Isolated => {
                for i in 0..plan.inked {
                    let g_slice = &run.text[graphemes[i] as usize
                        ..end_of(run.text, plan.first + i + 1, run.graphemes).min(plan.word_end)];
                    out.push(PlatformGlyph {
                        id: unit(g_slice),
                        advance: single_width(g_slice),
                        x_offset: 0.0,
                    });
                }
            }
        }
        for i in plan.inked..graphemes.len() {
            let space = &run.text[graphemes[i] as usize
                ..end_of(run.text, plan.first + i + 1, run.graphemes).min(plan.end)];
            out.push(PlatformGlyph { id: BLANK, advance: single_width(space), x_offset: 0.0 });
        }
    }
}

/// Shapes `run` across pre-split `(grapheme_range, css_family)` chunks from
/// [`crate::fonts::web_fallback::PlatformFamilyScope::split_grapheme_families`], falling back to a
/// single [`shape_with`] call using `default_family` when `chunks` is `None`.
#[allow(clippy::too_many_arguments)]
pub(super) fn shape_with_families(
    run: &PlatformText<'_>,
    default_family: &str,
    chunks: Option<&[(std::ops::Range<usize>, String)]>,
    current_gen: u32,
    scratch: &mut ShapeScratch,
    store: &mut impl ShapeStore,
    mut measure: impl FnMut(&str, &str, &[u32], &[u32]) -> Vec<f64>,
    out: &mut Vec<PlatformGlyph>,
) {
    let Some(chunks) = chunks else {
        shape_with(
            run,
            default_family,
            current_gen,
            scratch,
            store,
            |font, spans, ends| measure(font, run.text, spans, ends),
            out,
        );
        return;
    };
    let mut sub_graphemes: Vec<u32> = Vec::new();
    let mut sub_units: Vec<u32> = Vec::new();
    for (g_range, family) in chunks {
        if g_range.is_empty() || g_range.start >= run.graphemes.len() {
            continue;
        }
        let g_end = g_range.end.min(run.graphemes.len());
        let b_start = run.graphemes[g_range.start] as usize;
        let b_end = run.graphemes.get(g_end).map_or(run.text.len(), |&b| b as usize);
        if b_start >= b_end || b_end > run.text.len() {
            continue;
        }
        let sub_text = &run.text[b_start..b_end];
        let base = b_start as u32;
        sub_graphemes.clear();
        sub_graphemes.extend(run.graphemes[g_range.start..g_end].iter().map(|&g| g - base));
        sub_units.clear();
        sub_units.push(0);
        let u_lo = run.units.partition_point(|&u| (u as usize) <= b_start);
        for &u in &run.units[u_lo..] {
            if (u as usize) >= b_end {
                break;
            }
            sub_units.push(u - base);
        }
        let sub_run = PlatformText {
            text: sub_text,
            size: run.size,
            scale: run.scale,
            weight: run.weight,
            italic: run.italic,
            rtl: run.rtl,
            language: run.language,
            units: &sub_units,
            graphemes: &sub_graphemes,
        };
        shape_with(
            &sub_run,
            family,
            current_gen,
            scratch,
            store,
            |font, spans, ends| measure(font, sub_text, spans, ends),
            out,
        );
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

/// Whether `c` is a CJK, fullwidth, vertical-form, small-form, or kana-extension character whose
/// contextual prefix width can narrow relative to its isolated rasterized glyph.
fn isolates_graphemes(c: char) -> bool {
    is_cjk(c)
        || matches!(c as u32, 0xFE10..=0xFE1F | 0xFE50..=0xFE6F | 0x16FE0..=0x16FFF | 0x1B000..=0x1B16F)
}

#[cfg(test)]
#[path = "width_cache_tests.rs"]
mod tests;
