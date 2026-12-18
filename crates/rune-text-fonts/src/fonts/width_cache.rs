//! Bounded per-font cache of browser-measured text unit prefix widths (`platform_face`).
//!
//! Kept free of browser FFI so native unit tests exercise eviction, generation invalidation,
//! and zero-allocation lookups directly.

use std::rc::Rc;

use rune_core::fx::FxHashMap;

/// Maximum number of distinct `(font, unit)` entries retained across a generation.
pub(super) const MAX_WIDTH_CACHE_ENTRIES: usize = 4096;
/// Maximum total number of stored prefix width floats across all entries (~128 KiB).
pub(super) const MAX_WIDTH_CACHE_PREFIXES: usize = 32_768;
/// Units with more graphemes than this are not inserted so a single giant word cannot churn or
/// dominate the cache budget.
pub(super) const MAX_SINGLE_CACHED_PREFIXES: usize = 1024;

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
}