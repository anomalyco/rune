//! Bounded per-font cache of browser-measured text unit prefix widths and unit-shaping helpers
//! (`platform_face`).
//!
//! Kept free of browser FFI so native unit tests exercise eviction, generation invalidation,
//! zero-allocation lookups, and CJK punctuation unit splitting directly.

use std::borrow::Cow;
use std::rc::Rc;

use rune_core::fx::FxHashMap;

/// Maximum number of distinct `(font, unit)` entries retained across a generation.
pub(super) const MAX_WIDTH_CACHE_ENTRIES: usize = 4096;
/// Maximum total number of stored prefix width floats across all entries (~128 KiB).
pub(super) const MAX_WIDTH_CACHE_PREFIXES: usize = 32_768;
/// Units with more graphemes than this are not inserted so a single giant word cannot churn or
/// dominate the cache budget.
pub(super) const MAX_SINGLE_CACHED_PREFIXES: usize = 1024;

/// Whether `c` is in a script whose letters join, or stack and reorder across graphemes: Arabic,
/// Syriac, N'Ko, Mandaic, Mongolian, Adlam, Hanifi Rohingya, the Indic scripts and Tibetan,
/// Myanmar, Khmer and the other Brahmic scripts of Southeast Asia.
pub(super) fn joins(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x08FF | 0x0900..=0x0DFF | 0x0F00..=0x0FFF | 0x1000..=0x109F | 0x1780..=0x18AF
        | 0x1A00..=0x1AAF | 0x1B00..=0x1C4F | 0xA800..=0xA8FF | 0xA980..=0xAAFF | 0xABC0..=0xABFF | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF | 0x10D00..=0x10D3F | 0x11000..=0x11FFF | 0x1E900..=0x1E95F)
}

/// Whether `c` is a dedicated CJK/fullwidth punctuation or symbol character that commonly receives
/// contextual spacing (`chws`, `halt`, `palt`, `kern`) in browser CJK fonts. Fullwidth digits and
/// Latin letters (`U+FF10..=U+FF19`, `U+FF21..=U+FF3A`, `U+FF41..=U+FF5A`) are excluded so
/// multi-character fullwidth alphanumerics stay intact.
const fn is_cjk_contextual_punct(c: char) -> bool {
    matches!(
        c as u32,
        0x3001..=0x303F
            | 0x30A0
            | 0x30FB..=0x30FC
            | 0xFE10..=0xFE1F
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF0F
            | 0xFF1A..=0xFF20
            | 0xFF3B..=0xFF40
            | 0xFF5B..=0xFF65
            | 0xFFE0..=0xFFEF
    )
}

/// General punctuation that CJK fonts frequently render fullwidth and compress contextually
/// (`chws`, `halt`, `palt`) when paired with CJK characters in the same unit.
const fn is_shared_cjk_punct(c: char) -> bool {
    matches!(
        c,
        '\u{00B7}'
            | '\u{2014}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{2025}'
            | '\u{2026}'
    )
}

/// Whether a multi-grapheme `word` contains CJK punctuation subject to contextual spacing.
pub(super) fn has_cjk_contextual_punct(word: &str) -> bool {
    let mut has_shared = false;
    let mut has_cjk = false;
    for c in word.chars() {
        if is_cjk_contextual_punct(c) {
            return true;
        }
        if is_shared_cjk_punct(c) {
            has_shared = true;
        } else if super::system_fonts::is_cjk(c) {
            has_cjk = true;
        }
        if has_shared && has_cjk {
            return true;
        }
    }
    false
}

/// Splits non-joining multi-grapheme units that contain CJK/fullwidth contextual punctuation so
/// each contextual punctuation grapheme is measured in isolation, matching per-grapheme canvas
/// rasterization.
///
/// Leaves single-grapheme units, joining-script words (`joins`), and units without CJK contextual
/// punctuation (including Latin words with or without letter spacing) untouched, borrowing `units`
/// without allocating when nothing splits. Contiguous non-punctuation slices inside a split unit
/// (such as `"Claim"` inside `"（Claim）"`) stay together so Latin kerning is preserved while
/// isolating the surrounding fullwidth punctuation.
pub(super) fn split_cjk_punct_units<'a>(
    text: &str,
    units: &'a [u32],
    graphemes: &[u32],
) -> Cow<'a, [u32]> {
    if graphemes.len() <= units.len() {
        return Cow::Borrowed(units);
    }
    let mut out: Option<Vec<u32>> = None;
    for (u, &u_start) in units.iter().enumerate() {
        let u_end = units.get(u + 1).map_or(text.len(), |&n| n as usize);
        let first = graphemes.partition_point(|&g| g < u_start);
        let last = graphemes.partition_point(|&g| (g as usize) < u_end);
        let slice = text.get(u_start as usize..u_end).unwrap_or("");
        let needs_split = last.saturating_sub(first) > 1
            && !slice.chars().any(joins)
            && has_cjk_contextual_punct(slice);
        if !needs_split {
            if let Some(vec) = out.as_mut() {
                vec.push(u_start);
            }
            continue;
        }
        let vec = out.get_or_insert_with(|| {
            let mut v = Vec::with_capacity(graphemes.len());
            v.extend_from_slice(&units[..u]);
            v
        });
        let has_cjk = slice.chars().any(super::system_fonts::is_cjk);
        let mut prev_was_punct = true;
        for gi in first..last {
            let g_start = graphemes[gi];
            let g_end = graphemes
                .get(gi + 1)
                .map_or(u_end, |&n| (n as usize).min(u_end));
            let g_str = text.get(g_start as usize..g_end).unwrap_or("");
            let is_punct = g_str.chars().any(|c| {
                is_cjk_contextual_punct(c) || (has_cjk && is_shared_cjk_punct(c))
            });
            if is_punct || prev_was_punct {
                vec.push(g_start);
            }
            prev_was_punct = is_punct;
        }
    }
    match out {
        Some(v) => Cow::Owned(v),
        None => Cow::Borrowed(units),
    }
}

/// Emits `(glyph_id, advance)` pairs for the `inked_graphemes` of one shaped unit, rasterizing
/// the whole `word` onto the visual carrier glyph for joining scripts (`joins`) and otherwise
/// interning each grapheme individually so per-glyph ink/colour spans and atlas reuse stay intact.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_unit_inked_glyphs(
    word: &str,
    run_text: &str,
    inked_graphemes: &[u32],
    word_end: usize,
    rtl: bool,
    blank_id: u32,
    mut prefix_width: impl FnMut(usize, f32) -> f32,
    mut intern_unit: impl FnMut(&str) -> u32,
    mut push: impl FnMut(u32, f32),
) {
    let inked = inked_graphemes.len();
    if inked == 0 {
        return;
    }
    let whole = word.chars().any(joins);
    let whole_id = (whole && !word.is_empty()).then(|| intern_unit(word));
    let carrier = if rtl { inked.saturating_sub(1) } else { 0 };
    let mut before = 0.0f32;
    for (i, &g_start) in inked_graphemes.iter().enumerate() {
        let width = prefix_width(i, before);
        let id = match whole_id {
            Some(id) if i == carrier => id,
            Some(_) => blank_id,
            None => {
                let g_end = inked_graphemes
                    .get(i + 1)
                    .map_or(word_end, |&n| (n as usize).min(word_end));
                intern_unit(&run_text[g_start as usize..g_end])
            }
        };
        push(id, width - before);
        before = width;
    }
}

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
pub(super) struct FontKey {
    pub(super) font: String,
    pub(super) rtl: bool,
    pub(super) lang: String,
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
    by_font: FxHashMap<FontKey, FxHashMap<Box<str>, CachedWidths>>,
}

impl WidthCache {
    pub(super) fn sync_generation(&mut self, gen_id: u32) {
        if self.generation != gen_id {
            self.clear();
            self.generation = gen_id;
        }
    }

    fn clear(&mut self) {
        self.by_font.clear();
        self.entries = 0;
        self.total_prefixes = 0;
    }

    #[inline]
    pub(super) fn get_bucket(
        &self,
        font_key: &FontKey,
    ) -> Option<&FxHashMap<Box<str>, CachedWidths>> {
        self.by_font.get(font_key)
    }

    pub(super) fn insert(&mut self, font_key: &FontKey, text: &str, widths: CachedWidths) {
        let new_len = widths.len();
        if new_len == 0 || new_len > MAX_SINGLE_CACHED_PREFIXES {
            return;
        }
        let old_len = self
            .by_font
            .get(font_key)
            .and_then(|b| b.get(text))
            .map(CachedWidths::len);
        let next_entries = if old_len.is_some() {
            self.entries
        } else {
            self.entries.saturating_add(1)
        };
        let next_prefixes = self
            .total_prefixes
            .saturating_sub(old_len.unwrap_or(0))
            .saturating_add(new_len);
        if next_entries > MAX_WIDTH_CACHE_ENTRIES || next_prefixes > MAX_WIDTH_CACHE_PREFIXES {
            self.clear();
        }
        let bucket = match self.by_font.get_mut(font_key) {
            Some(b) => b,
            None => self.by_font.entry(font_key.clone()).or_default(),
        };
        if let Some(prev) = bucket.insert(text.into(), widths) {
            self.total_prefixes = self.total_prefixes.saturating_sub(prev.len());
        } else {
            self.entries += 1;
        }
        self.total_prefixes += new_len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(font: &str, rtl: bool, lang: &str) -> FontKey {
        FontKey { font: font.to_owned(), rtl, lang: lang.to_owned() }
    }

    #[test]
    fn hit_miss_single_and_multi_and_generation_reset() {
        let mut cache = WidthCache::default();
        let k = key("400 14px sans-serif", false, "en");
        let k_rtl = key("400 14px sans-serif", true, "ar");
        assert!(cache.get_bucket(&k).is_none());

        cache.insert(&k, " ", CachedWidths::Single(4.0));
        cache.insert(&k, "\u{1F525}", CachedWidths::from_slice(&[14.0]).unwrap());
        cache.insert(&k, "hello", CachedWidths::from_slice(&[6.0, 12.0, 15.0, 18.0, 24.0]).unwrap());
        assert_eq!((cache.entries, cache.total_prefixes), (3, 7));

        let b = cache.get_bucket(&k).unwrap();
        assert_eq!(b.get(" "), Some(&CachedWidths::Single(4.0)));
        assert_eq!(b.get("\u{1F525}"), Some(&CachedWidths::Single(14.0)));
        assert_eq!(b.get("hello").map(CachedWidths::as_slice), Some(&[6.0, 12.0, 15.0, 18.0, 24.0][..]));
        assert!(cache.get_bucket(&k_rtl).is_none());

        cache.sync_generation(0);
        assert_eq!(cache.entries, 3);
        cache.sync_generation(1);
        assert_eq!((cache.entries, cache.total_prefixes), (0, 0));
        assert!(cache.get_bucket(&k).is_none());
    }

    #[test]
    fn replacement_updates_total_prefixes_and_oversized_is_skipped() {
        let mut cache = WidthCache::default();
        let k = key("400 14px sans-serif", false, "");
        cache.insert(&k, "ab", CachedWidths::from_slice(&[5.0, 10.0]).unwrap());
        assert_eq!((cache.entries, cache.total_prefixes), (1, 2));

        cache.insert(&k, "ab", CachedWidths::from_slice(&[3.0, 6.0, 9.0, 12.0]).unwrap());
        assert_eq!((cache.entries, cache.total_prefixes), (1, 4));

        cache.insert(&k, "ab", CachedWidths::Single(7.0));
        assert_eq!((cache.entries, cache.total_prefixes), (1, 1));

        // Oversized unit (> MAX_SINGLE_CACHED_PREFIXES) is skipped without clearing existing entries.
        let huge = vec![1.0f32; MAX_SINGLE_CACHED_PREFIXES + 1];
        cache.insert(&k, "huge", CachedWidths::from_slice(&huge).unwrap());
        assert_eq!((cache.entries, cache.total_prefixes), (1, 1));
        assert!(cache.get_bucket(&k).unwrap().get("huge").is_none());
    }

    #[test]
    fn entry_and_prefix_caps_evict_cleanly() {
        let mut cache = WidthCache::default();
        let k = key("400 14px sans-serif", false, "");
        for i in 0..MAX_WIDTH_CACHE_ENTRIES {
            cache.insert(&k, &format!("u{i}"), CachedWidths::Single(i as f32));
        }
        assert_eq!((cache.entries, cache.total_prefixes), (MAX_WIDTH_CACHE_ENTRIES, MAX_WIDTH_CACHE_ENTRIES));
        cache.insert(&k, "overflow", CachedWidths::Single(99.0));
        assert_eq!((cache.entries, cache.total_prefixes), (1, 1));
        assert_eq!(cache.get_bucket(&k).unwrap().get("overflow"), Some(&CachedWidths::Single(99.0)));

        // Prefix budget cap triggers before entry cap for large cached words.
        let mut pcache = WidthCache::default();
        let chunk = vec![1.0f32; MAX_SINGLE_CACHED_PREFIXES];
        let fit = MAX_WIDTH_CACHE_PREFIXES / MAX_SINGLE_CACHED_PREFIXES;
        for i in 0..fit {
            pcache.insert(&k, &format!("w{i}"), CachedWidths::from_slice(&chunk).unwrap());
        }
        assert_eq!((pcache.entries, pcache.total_prefixes), (fit, MAX_WIDTH_CACHE_PREFIXES));
        pcache.insert(&k, "next", CachedWidths::Single(2.0));
        assert_eq!((pcache.entries, pcache.total_prefixes), (1, 1));
    }

    #[test]
    fn sanitize_and_collect_preserve_decreasing_prefixes_and_skip_non_finite() {
        // Decreasing prefix `[10.0, 8.0]` (e.g. ligature/kerning narrowing) keeps total width 8.0.
        let raw = [10.0_f64, 8.0];
        let mut buf = Vec::new();
        assert!(collect_cacheable_prefixes(&raw, 0, 2, &mut buf));
        assert_eq!(buf, vec![10.0, 8.0]);
        let mut before = 0.0f32;
        let mut advances = Vec::new();
        for &w in &buf {
            advances.push(w - before);
            before = w;
        }
        assert_eq!(advances, vec![10.0, -2.0]);
        assert_eq!(advances.iter().sum::<f32>(), 8.0);

        // Non-finite or truncated slices are rejected from caching, while `sanitize_prefix` falls back.
        assert!(!collect_cacheable_prefixes(&[10.0, f64::NAN], 0, 2, &mut buf));
        assert!(!collect_cacheable_prefixes(&[10.0, f64::INFINITY], 0, 2, &mut buf));
        assert!(!collect_cacheable_prefixes(&[10.0, f64::MAX], 0, 2, &mut buf));
        assert!(!collect_cacheable_prefixes(&[10.0], 0, 2, &mut buf));
        assert_eq!(sanitize_prefix(8.0, 10.0), 8.0);
        assert_eq!(sanitize_prefix(f64::NAN, 10.0), 10.0);
        assert_eq!(sanitize_prefix(f64::INFINITY, 10.0), 10.0);
        assert_eq!(sanitize_prefix(f64::MAX, 10.0), 10.0);
    }

    /// Simulates `platform_face::shape` over `text` using `split_cjk_punct_units`, `measure`
    /// (mimicking Canvas 2D `measureText` with contextual spacing), and `emit_unit_inked_glyphs`,
    /// returning `(grapheme_byte_start, rasterized_unit_text_or_none_for_blank, advance)` per grapheme.
    fn simulate_shape_run(
        text: &str,
        units: &[u32],
        graphemes: &[u32],
        rtl: bool,
        letter_spacing: f32,
        measure: impl Fn(&str) -> f32,
    ) -> Vec<(u32, Option<String>, f32)> {
        const BLANK: u32 = 1;
        let effective = split_cjk_punct_units(text, units, graphemes);
        let mut interned: Vec<String> = Vec::new();
        let intern = |interned: &mut Vec<String>, s: &str| -> u32 {
            if let Some(pos) = interned.iter().position(|x| x == s) {
                return pos as u32 + BLANK + 1;
            }
            interned.push(s.to_owned());
            interned.len() as u32 + BLANK
        };
        let mut out = Vec::with_capacity(graphemes.len());
        for (u, &u_start) in effective.iter().enumerate() {
            let start = u_start as usize;
            let end = effective.get(u + 1).map_or(text.len(), |&n| n as usize);
            let first = graphemes.partition_point(|&g| (g as usize) < start);
            let last = graphemes.partition_point(|&g| (g as usize) < end);
            let unit_g = &graphemes[first..last];
            let mut inked = unit_g.len();
            while inked > 0 {
                let gs = unit_g[inked - 1] as usize;
                let ge = graphemes.get(first + inked).map_or(text.len(), |&n| n as usize).min(end);
                if text[gs..ge].chars().all(char::is_whitespace) {
                    inked -= 1;
                } else {
                    break;
                }
            }
            let word_end = graphemes.get(first + inked).map_or(text.len(), |&n| n as usize).min(end);
            let word = &text[start..word_end];
            let prefixes: Vec<f32> = (0..inked)
                .map(|i| {
                    let pe = graphemes
                        .get(first + i + 1)
                        .map_or(word_end, |&n| (n as usize).min(word_end));
                    measure(&text[start..pe])
                })
                .collect();
            let mut raw_glyphs: Vec<(u32, u32, f32)> = Vec::with_capacity(inked);
            let mut gi = 0usize;
            emit_unit_inked_glyphs(
                word,
                text,
                &unit_g[..inked],
                word_end,
                rtl,
                BLANK,
                |i, prev| prefixes.get(i).copied().unwrap_or(prev),
                |s| intern(&mut interned, s),
                |id, adv| {
                    raw_glyphs.push((unit_g[gi], id, adv + letter_spacing));
                    gi += 1;
                },
            );
            for (g_byte, id, adv) in raw_glyphs {
                let label = id
                    .checked_sub(BLANK + 1)
                    .map(|idx| interned[idx as usize].clone());
                out.push((g_byte, label, adv));
            }
            for i in inked..unit_g.len() {
                let gs = unit_g[i] as usize;
                let ge = graphemes.get(first + i + 1).map_or(end, |&n| (n as usize).min(end));
                out.push((unit_g[i], None, measure(&text[gs..ge]) + letter_spacing));
            }
        }
        out
    }

    #[test]
    fn split_cjk_punct_units_isolates_cjk_punctuation_and_preserves_defaults() {
        fn split_slices<'a>(text: &'a str, units: &[u32]) -> Vec<&'a str> {
            let graphemes: Vec<u32> = text.char_indices().map(|(b, _)| b as u32).collect();
            let out = split_cjk_punct_units(text, units, &graphemes);
            out.iter()
                .enumerate()
                .map(|(i, &s)| {
                    let e = out.get(i + 1).map_or(text.len(), |&n| n as usize);
                    &text[s as usize..e]
                })
                .collect()
        }

        // Multi-grapheme CJK/fullwidth punctuation units from #10347 split so every punctuation
        // grapheme is measured in isolation.
        assert_eq!(split_slices("（主", &[0]), vec!["（", "主"]);
        assert_eq!(split_slices("點）：", &[0]), vec!["點", "）", "："]);
        assert_eq!(split_slices("（輔", &[0]), vec!["（", "輔"]);
        assert_eq!(split_slices("據）：", &[0]), vec!["據", "）", "："]);
        assert_eq!(split_slices("（含", &[0]), vec!["（", "含"]);
        assert_eq!(split_slices("「設", &[0]), vec!["「", "設"]);
        assert_eq!(split_slices("定」", &[0]), vec!["定", "」"]);
        assert_eq!(split_slices("主。", &[0]), vec!["主", "。"]);
        assert_eq!(split_slices("論，", &[0]), vec!["論", "，"]);
        assert_eq!(split_slices("中・高", &[0]), vec!["中", "・", "高"]);
        assert_eq!(split_slices("“主”", &[0]), vec!["“", "主", "”"]);
        assert_eq!(split_slices("主。”", &[0]), vec!["主", "。", "”"]);
        assert_eq!(split_slices("﹙一﹚", &[0]), vec!["﹙", "一", "﹚"]);
        assert_eq!(split_slices("主︰", &[0]), vec!["主", "︰"]);
        assert_eq!(split_slices("主…", &[0]), vec!["主", "…"]);
        assert_eq!(split_slices("（主 ", &[0]), vec!["（", "主 "]);
        assert_eq!(split_slices("主） ", &[0]), vec!["主", "）", " "]);

        // Latin words inside fullwidth punctuation keep their contiguous Latin slice intact while
        // isolating the surrounding fullwidth punctuation.
        assert_eq!(split_slices("（Claim）", &[0]), vec!["（", "Claim", "）"]);
        assert_eq!(split_slices("Claim：", &[0]), vec!["Claim", "："]);

        // Plain Latin words, English smart quotes without CJK, fullwidth alphanumerics, single CJK
        // ideographs, and joining scripts stay untouched and borrow `units` without allocating.
        for untouched in ["Claim", "hello", "“hello”", "１２３", "ＡＢＣ", "مرحبا", "हिन्दी"] {
            let graphemes: Vec<u32> = untouched.char_indices().map(|(b, _)| b as u32).collect();
            let res = split_cjk_punct_units(untouched, &[0], &graphemes);
            assert!(matches!(res, Cow::Borrowed(_)), "expected borrow for {untouched:?}");
            assert_eq!(res.as_ref(), &[0]);
        }
        let singles = "論點";
        let single_g: Vec<u32> = singles.char_indices().map(|(b, _)| b as u32).collect();
        assert!(matches!(split_cjk_punct_units(singles, &single_g, &single_g), Cow::Borrowed(_)));
    }

    #[test]
    fn cjk_punct_prevents_overlap_preserves_ink_spans_and_supports_letter_spacing() {
        // Contextual Canvas `measureText` mock matching Firefox Traditional Chinese (#10347):
        // isolated fullwidth glyphs are 14px, while contextual pairs compress by 0.5em (7px).
        let firefox_cjk_measure = |s: &str| -> f32 {
            match s {
                "（主" => 21.0,
                "點）" => 28.0,
                "點）：" => 35.0,
                "「設" => 21.0,
                "定」" => 21.0,
                _ => s.chars().count() as f32 * 14.0,
            }
        };

        // 1. `"（主論點）："` grouped into UAX #14 units `["（主", "論", "點）："]`:
        // every grapheme is measured and rasterized individually at 14px (no 7px overlap).
        let text = "（主論點）：";
        let graphemes: Vec<u32> = text.char_indices().map(|(b, _)| b as u32).collect();
        let units = [0u32, text.find('論').unwrap() as u32, text.find('點').unwrap() as u32];
        let shaped = simulate_shape_run(text, &units, &graphemes, false, 0.0, firefox_cjk_measure);
        let expected_chars = ["（", "主", "論", "點", "）", "："];
        assert_eq!(shaped.len(), expected_chars.len());
        for (i, ch) in expected_chars.iter().enumerate() {
            assert_eq!(shaped[i].0, graphemes[i]);
            assert_eq!(shaped[i].1.as_deref(), Some(*ch), "glyph {i} must rasterize {ch:?} alone");
            assert_eq!(shaped[i].2, 14.0, "glyph {i} ({ch:?}) advance must match isolated width");
        }

        // 2. Colour/ink spans across CJK punctuation: e.g. Markdown `"「[設定](url)」"` shares one
        // shaping run (units `["「設", "定」"]`) and resolves colour per glyph via `cluster_byte`.
        // Because every grapheme keeps its own non-BLANK glyph ID, `「`/`」` keep body ink while
        // `設`/`定` keep link ink (a whole-unit bitmap would bleed `「` or `定`'s colour across).
        let link_text = "「設定」";
        let link_g: Vec<u32> = link_text.char_indices().map(|(b, _)| b as u32).collect();
        let link_units = [0u32, link_text.find('定').unwrap() as u32];
        let link_range = link_text.find('設').unwrap() as u32..link_text.find('」').unwrap() as u32;
        let ink_at = |byte: u32| if link_range.contains(&byte) { "link" } else { "body" };
        let link_shaped =
            simulate_shape_run(link_text, &link_units, &link_g, false, 0.0, firefox_cjk_measure);
        let painted: Vec<(Option<&str>, &str, f32)> = link_shaped
            .iter()
            .map(|(b, label, adv)| (label.as_deref(), ink_at(*b), *adv))
            .collect();
        assert_eq!(
            painted,
            vec![
                (Some("「"), "body", 14.0),
                (Some("設"), "link", 14.0),
                (Some("定"), "link", 14.0),
                (Some("」"), "body", 14.0),
            ]
        );

        // 3. Letter-spaced CJK punctuation (`+2.0` tracking) spaces every grapheme evenly without
        // contextual compression causing overlap.
        let tracked = simulate_shape_run(text, &units, &graphemes, false, 2.0, firefox_cjk_measure);
        assert_eq!(tracked.iter().map(|g| g.2).collect::<Vec<_>>(), vec![16.0; 6]);
        assert!(tracked.iter().all(|g| g.1.is_some()));

        // 4. Defaults that must not move: Latin `"AV"` keeps prefix kerning (`-2px`) even under
        // non-zero `letter_spacing` (matching HarfRust/Chrome), and RTL joining scripts (`مرحبا`)
        // still rasterize whole on `inked - 1`.
        let latin_measure = |s: &str| match s {
            "A" => 10.0,
            "AV" => 18.0,
            _ => s.chars().count() as f32 * 10.0,
        };
        let latin_g = [0u32, 1];
        let latin = simulate_shape_run("AV", &[0], &latin_g, false, 2.0, latin_measure);
        assert_eq!(
            latin,
            vec![(0, Some("A".to_owned()), 12.0), (1, Some("V".to_owned()), 10.0)]
        );
        let rtl_text = "مرحبا";
        let rtl_g: Vec<u32> = rtl_text.char_indices().map(|(b, _)| b as u32).collect();
        let rtl = simulate_shape_run(rtl_text, &[0], &rtl_g, true, 0.0, |s| {
            s.chars().count() as f32 * 8.0
        });
        assert_eq!(rtl.len(), 5);
        assert!(rtl[..4].iter().all(|g| g.1.is_none()));
        assert_eq!(rtl[4].1.as_deref(), Some(rtl_text));
    }
}