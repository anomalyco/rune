use super::super::web_fallback::format_canvas_font;
use super::*;

fn key(font: &str, rtl: bool, lang: &str) -> FontKey {
    FontKey { font: font.to_owned(), rtl, lang: lang.to_owned(), scale_bits: 1.0f32.to_bits() }
}

impl FontKey {
    fn as_key(&self) -> FontKeyRef<'_> {
        FontKeyRef { font: &self.font, rtl: self.rtl, lang: &self.lang, scale_bits: self.scale_bits }
    }
}

struct DirectStore<'a> {
    cache: &'a mut WidthCache,
    units: &'a mut Units,
}

impl ShapeStore for DirectStore<'_> {
    fn with_cache<R>(&mut self, f: impl FnOnce(&mut WidthCache) -> R) -> R {
        f(self.cache)
    }

    fn intern_unit(&mut self, key: UnitKey<'_>) -> u32 {
        self.units.id_of_borrowed(key)
    }
}

fn utf16_slice(text: &str, start: u32, len: u32) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let s = start as usize;
    String::from_utf16(&units[s..s + len as usize]).expect("valid UTF-16 grapheme slice")
}

fn build_run_offsets(unit_clusters: &[&[&str]]) -> (String, Vec<u32>, Vec<u32>, Vec<String>) {
    let mut text = String::new();
    let mut units = Vec::with_capacity(unit_clusters.len());
    let mut graphemes = Vec::new();
    let mut labels = Vec::new();
    for clusters in unit_clusters {
        units.push(text.len() as u32);
        for &cluster in *clusters {
            graphemes.push(text.len() as u32);
            text.push_str(cluster);
            labels.push(cluster.to_owned());
        }
    }
    (text, units, graphemes, labels)
}

fn shape_run(
    text: &str,
    unit_starts: &[u32],
    graphemes: &[u32],
    rtl: bool,
    lang: &str,
    cache: &mut WidthCache,
    units: &mut Units,
    scratch: &mut ShapeScratch,
    mut width_of: impl FnMut(&str) -> f64,
) -> (Vec<PlatformGlyph>, Vec<(String, u32)>, usize) {
    let run = PlatformText {
        text, size: 16.0, scale: 1.0, weight: 400.0, italic: false, rtl,
        language: Some(lang), units: unit_starts, graphemes,
    };
    let mut recorded = Vec::new();
    let mut measure_calls = 0usize;
    let mut out = Vec::new();
    let mut store = DirectStore { cache, units };
    shape_with(
        &run,
        "sans-serif",
        0,
        scratch,
        &mut store,
        |_font, spans, ends| {
            measure_calls += 1;
            let mut widths = Vec::with_capacity(ends.len());
            let mut idx = 0usize;
            for span in spans.chunks_exact(3) {
                let (start, count) = (span[0], span[2]);
                for _ in 0..count {
                    let seg = utf16_slice(text, start, ends[idx]);
                    widths.push(width_of(&seg));
                    recorded.push((seg, count));
                    idx += 1;
                }
            }
            assert_eq!(idx, ends.len());
            widths
        },
        &mut out,
    );
    scratch.clear_and_trim();
    (out, recorded, measure_calls)
}

fn cjk_chws_width(seg: &str) -> f64 {
    match seg {
        "（主" | "（輔" | "（含" | "（論" | "點）" | "據）" | "（）" | "）：" => 24.0,
        "（）：" => 32.0,
        "點）：" | "據）：" => 40.0,
        " " => 4.0,
        _ => seg.chars().count() as f64 * 16.0,
    }
}

#[test]
fn hit_miss_single_and_multi_and_generation_reset() {
    let mut cache = WidthCache::default();
    let k = key("400 14px sans-serif", false, "en");
    let k_rtl = key("400 14px sans-serif", true, "ar");
    assert!(cache.get_bucket(k.as_key()).is_none());

    cache.insert(k.as_key(), " ", CachedWidths::Single(4.0));
    cache.insert(k.as_key(), "\u{1F525}", CachedWidths::from_slice(&[14.0]).unwrap());
    cache.insert(k.as_key(), "hello", CachedWidths::from_slice(&[6.0, 12.0, 15.0, 18.0, 24.0]).unwrap());
    assert_eq!((cache.entries, cache.total_prefixes), (3, 7));

    let b = cache.get_bucket(k.as_key()).unwrap();
    assert_eq!(b.get(" "), Some(&CachedWidths::Single(4.0)));
    assert_eq!(b.get("\u{1F525}"), Some(&CachedWidths::Single(14.0)));
    assert_eq!(
        b.get("hello").map(CachedWidths::as_slice),
        Some(&[6.0, 12.0, 15.0, 18.0, 24.0][..])
    );
    assert!(cache.get_bucket(k_rtl.as_key()).is_none());

    cache.sync_generation(0);
    assert_eq!(cache.entries, 3);
    cache.sync_generation(1);
    assert_eq!((cache.entries, cache.total_prefixes), (0, 0));
    assert!(cache.get_bucket(k.as_key()).is_none());
}

#[test]
fn replacement_updates_total_prefixes_and_oversized_is_skipped() {
    let mut cache = WidthCache::default();
    let k = key("400 14px sans-serif", false, "");
    cache.insert(k.as_key(), "ab", CachedWidths::from_slice(&[5.0, 10.0]).unwrap());
    assert_eq!((cache.entries, cache.total_prefixes), (1, 2));

    cache.insert(k.as_key(), "ab", CachedWidths::from_slice(&[3.0, 6.0, 9.0, 12.0]).unwrap());
    assert_eq!((cache.entries, cache.total_prefixes), (1, 4));

    cache.insert(k.as_key(), "ab", CachedWidths::Single(7.0));
    assert_eq!((cache.entries, cache.total_prefixes), (1, 1));

    // Oversized unit (> MAX_SINGLE_CACHED_PREFIXES) is skipped without clearing existing entries.
    let huge = vec![1.0f32; MAX_SINGLE_CACHED_PREFIXES + 1];
    cache.insert(k.as_key(), "huge", CachedWidths::from_slice(&huge).unwrap());
    assert_eq!((cache.entries, cache.total_prefixes), (1, 1));
    assert!(cache.get_bucket(k.as_key()).unwrap().get("huge").is_none());
}

#[test]
fn entry_and_prefix_caps_evict_cleanly() {
    let mut cache = WidthCache::default();
    let k = key("400 14px sans-serif", false, "");
    for i in 0..MAX_WIDTH_CACHE_ENTRIES {
        cache.insert(k.as_key(), &format!("u{i}"), CachedWidths::Single(i as f32));
    }
    assert_eq!(
        (cache.entries, cache.total_prefixes),
        (MAX_WIDTH_CACHE_ENTRIES, MAX_WIDTH_CACHE_ENTRIES)
    );
    cache.insert(k.as_key(), "overflow", CachedWidths::Single(99.0));
    assert_eq!((cache.entries, cache.total_prefixes), (1, 1));
    assert_eq!(cache.get_bucket(k.as_key()).unwrap().get("overflow"), Some(&CachedWidths::Single(99.0)));

    // Prefix budget cap triggers before entry cap for large cached words.
    let mut pcache = WidthCache::default();
    let chunk = vec![1.0f32; MAX_SINGLE_CACHED_PREFIXES];
    let fit = MAX_WIDTH_CACHE_PREFIXES / MAX_SINGLE_CACHED_PREFIXES;
    for i in 0..fit {
        pcache.insert(k.as_key(), &format!("w{i}"), CachedWidths::from_slice(&chunk).unwrap());
    }
    assert_eq!((pcache.entries, pcache.total_prefixes), (fit, MAX_WIDTH_CACHE_PREFIXES));
    pcache.insert(k.as_key(), "next", CachedWidths::Single(2.0));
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

#[test]
fn cjk_fullwidth_punctuation_uses_isolated_widths_and_deduplicates() {
    for ch in ['\u{FE10}', '\u{FE50}', '\u{16FE0}', '\u{1B000}', '（', '）', '：', '主'] {
        assert!(isolates_graphemes(ch), "expected {ch:?} to isolate");
    }
    for ch in ['A', 'z', ' ', '“', '”'] {
        assert!(!isolates_graphemes(ch), "expected {ch:?} not to isolate");
    }

    let cases: &[&[&[&str]]] = &[
        &[&["（", "主"], &["論"], &["點", "）", "："]],
        &[&["（", "輔"], &["助"], &["論"], &["據", "）", "："], &["選"]],
        &[&["區"], &["塊", " "], &["（", "含"], &["選"], &["取"]],
        &[&["（", "）", "："]],
    ];
    let fk = key(&format_canvas_font(16.0, 400, false, "sans-serif"), false, "zh-Hant");

    for case in cases {
        let (text, unit_starts, graphemes, labels) = build_run_offsets(case);
        let mut cache = WidthCache::default();
        let mut units = Units::default();
        let mut scratch = ShapeScratch::default();

        let (glyphs, recorded, calls) = shape_run(
            &text,
            &unit_starts,
            &graphemes,
            false,
            "zh-Hant",
            &mut cache,
            &mut units,
            &mut scratch,
            cjk_chws_width,
        );
        assert_eq!(calls, 1);
        assert!(recorded.iter().all(|&(_, count)| count == 1), "{text}: {recorded:?}");
        assert_eq!(glyphs.len(), labels.len());

        let bucket = cache.get_bucket(fk.as_key()).expect("populated bucket");
        assert!(bucket.get("（主").is_none() && bucket.get("點）：").is_none());
        for (g, label) in glyphs.iter().zip(&labels) {
            assert_eq!(g.x_offset, 0.0);
            if label == " " {
                assert_eq!(g.id, BLANK);
                assert_eq!(g.advance, 4.0);
                assert_eq!(bucket.get(" "), Some(&CachedWidths::Single(4.0)));
            } else {
                assert_ne!(g.id, BLANK, "{text} grapheme {label:?}");
                assert_eq!(units.text_of(g.id), Some(label.as_str()));
                assert_eq!(g.advance, 16.0, "{text} grapheme {label:?}");
                assert_eq!(bucket.get(label.as_str()), Some(&CachedWidths::Single(16.0)));
            }
        }

        // Warm cache re-shape skips measurement and returns identical glyphs.
        let (warm, warm_rec, warm_calls) = shape_run(
            &text,
            &unit_starts,
            &graphemes,
            false,
            "zh-Hant",
            &mut cache,
            &mut units,
            &mut scratch,
            cjk_chws_width,
        );
        assert_eq!((warm_calls, warm_rec.len()), (0, 0));
        assert_eq!(warm, glyphs);
    }

    // Within-run deduplication across `論 （論` and `（論 論`.
    let dedup_cases: &[(&[&[&str]], &[&str], usize, usize)] = &[
        (&[&["論", " "], &["（", "論"]], &["論", " ", "（"], 0, 3),
        (&[&["（", "論", " "], &["論"]], &["（", "論", " "], 1, 3),
    ];
    for &(case, expected_measured, first_idx, dup_idx) in dedup_cases {
        let (text, unit_starts, graphemes, _) = build_run_offsets(case);
        let mut cache = WidthCache::default();
        let mut units = Units::default();
        let mut scratch = ShapeScratch::default();
        let (glyphs, recorded, _) = shape_run(
            &text,
            &unit_starts,
            &graphemes,
            false,
            "zh-Hant",
            &mut cache,
            &mut units,
            &mut scratch,
            cjk_chws_width,
        );
        let segs: Vec<&str> = recorded.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(segs, expected_measured, "{text}");
        assert!(recorded.iter().all(|&(_, count)| count == 1));
        assert_eq!(glyphs[first_idx].id, glyphs[dup_idx].id);
        assert_eq!(glyphs[first_idx].advance, 16.0);
        assert_eq!(glyphs[dup_idx].advance, 16.0);
        assert_eq!(units.len(), 2);
    }
}

#[test]
fn no_wrap_long_cjk_run_measures_isolated_without_prefix_limit_drift() {
    // 1. Repeated 6-grapheme pattern (72 graphemes > 64) as a single `no_wrap` unit.
    let repeated = "（主論點）：".repeat(12);
    let rep_graphemes: Vec<u32> = repeated.char_indices().map(|(i, _)| i as u32).collect();
    assert_eq!(rep_graphemes.len(), 72);
    let mut cache = WidthCache::default();
    let mut units = Units::default();
    let mut scratch = ShapeScratch::default();
    let (glyphs, recorded, calls) = shape_run(
        &repeated,
        &[0],
        &rep_graphemes,
        false,
        "zh-Hant",
        &mut cache,
        &mut units,
        &mut scratch,
        |seg| {
            // Simulate aggressive contextual narrowing on any multi-grapheme slice (> 64 included).
            if seg.chars().count() > 1 { 900.0 } else { 16.0 }
        },
    );
    assert_eq!(calls, 1);
    assert_eq!(recorded.len(), 6);
    assert!(recorded.iter().all(|&(_, count)| count == 1));
    assert_eq!(glyphs.len(), 72);
    assert!(glyphs.iter().all(|g| g.id != BLANK && g.advance == 16.0));
    assert_eq!(glyphs.iter().map(|g| g.advance).sum::<f32>(), 72.0 * 16.0);

    // 2. 70 distinct graphemes (> 64) still emit 70 `count = 1` spans, bypassing `LONG_WORD_PREFIX_LIMIT`.
    let mut distinct = String::from("（");
    for i in 0..68u32 {
        distinct.push(char::from_u32(0x4E00 + i).unwrap());
    }
    distinct.push('）');
    let dist_graphemes: Vec<u32> = distinct.char_indices().map(|(i, _)| i as u32).collect();
    assert_eq!(dist_graphemes.len(), 70);
    let mut dcache = WidthCache::default();
    let mut dunits = Units::default();
    let (dglyphs, drec, _) = shape_run(
        &distinct,
        &[0],
        &dist_graphemes,
        false,
        "zh-Hant",
        &mut dcache,
        &mut dunits,
        &mut scratch,
        |seg| if seg.chars().count() > 1 { 800.0 } else { 16.0 },
    );
    assert_eq!(drec.len(), 70);
    assert!(drec.iter().all(|&(_, count)| count == 1));
    assert_eq!(dglyphs.iter().map(|g| g.advance).sum::<f32>(), 70.0 * 16.0);
    assert_eq!(dunits.len(), 70);
}

#[test]
fn latin_kerning_preserves_prefix_deltas_and_multi_cache() {
    let (text, unit_starts, graphemes, labels) =
        build_run_offsets(&[&["A", "V", " "], &["T", "o", " "], &["f", "i"]]);
    let mut cache = WidthCache::default();
    let mut units = Units::default();
    let mut scratch = ShapeScratch::default();
    let width_of = |seg: &str| match seg {
        "A" => 10.0,
        "AV" => 18.5,
        "T" => 9.0,
        "To" => 16.5,
        "f" => 5.0,
        "fi" => 9.0,
        " " => 4.0,
        other => panic!("unexpected Latin slice {other:?}"),
    };

    let (glyphs, _, calls) = shape_run(
        &text,
        &unit_starts,
        &graphemes,
        false,
        "en",
        &mut cache,
        &mut units,
        &mut scratch,
        width_of,
    );
    assert_eq!(calls, 1);
    let advances: Vec<f32> = glyphs.iter().map(|g| g.advance).collect();
    assert_eq!(advances, vec![10.0, 8.5, 4.0, 9.0, 7.5, 4.0, 5.0, 4.0]);
    for (g, label) in glyphs.iter().zip(&labels) {
        if label == " " {
            assert_eq!(g.id, BLANK);
        } else {
            assert_ne!(g.id, BLANK);
            assert_eq!(units.text_of(g.id), Some(label.as_str()));
        }
    }

    let fk = key(&format_canvas_font(16.0, 400, false, "sans-serif"), false, "en");
    let bucket = cache.get_bucket(fk.as_key()).expect("Latin bucket");
    assert!(matches!(bucket.get("AV"), Some(CachedWidths::Multi(ws)) if &**ws == [10.0, 18.5]));
    assert!(matches!(bucket.get("To"), Some(CachedWidths::Multi(ws)) if &**ws == [9.0, 16.5]));
    assert!(matches!(bucket.get("fi"), Some(CachedWidths::Multi(ws)) if &**ws == [5.0, 9.0]));
    assert_eq!(bucket.get(" "), Some(&CachedWidths::Single(4.0)));

    let (warm, _, warm_calls) = shape_run(
        &text,
        &unit_starts,
        &graphemes,
        false,
        "en",
        &mut cache,
        &mut units,
        &mut scratch,
        width_of,
    );
    assert_eq!(warm_calls, 0);
    assert_eq!(warm, glyphs);
}

#[test]
fn joining_scripts_preserve_whole_unit_carrier_placement() {
    let mut cache = WidthCache::default();
    let mut units = Units::default();
    let mut scratch = ShapeScratch::default();

    // RTL Arabic: carrier is the last grapheme, preceding graphemes emit `BLANK`.
    let (ar_text, ar_units, ar_graphemes, _) = build_run_offsets(&[&["س", "ل", "ا", "م"]]);
    let (ar_glyphs, ar_rec, _) = shape_run(
        &ar_text,
        &ar_units,
        &ar_graphemes,
        true,
        "ar",
        &mut cache,
        &mut units,
        &mut scratch,
        |seg| match seg {
            "س" => 8.0,
            "سل" => 14.0,
            "سلا" => 18.0,
            "سلام" => 25.0,
            other => panic!("unexpected Arabic prefix {other:?}"),
        },
    );
    assert!(ar_rec.iter().all(|&(_, count)| count == 4));
    assert_eq!(ar_glyphs.iter().map(|g| g.advance).collect::<Vec<_>>(), vec![8.0, 6.0, 4.0, 7.0]);
    assert_eq!(ar_glyphs[0].id, BLANK);
    assert_eq!(ar_glyphs[1].id, BLANK);
    assert_eq!(ar_glyphs[2].id, BLANK);
    assert_ne!(ar_glyphs[3].id, BLANK);
    assert_eq!(units.text_of(ar_glyphs[3].id), Some("سلام"));

    // LTR Devanagari: carrier is the first grapheme, trailing clusters emit `BLANK`.
    let (hi_text, hi_units, hi_graphemes, _) = build_run_offsets(&[&["न", "म", "स्ते"]]);
    let (hi_glyphs, hi_rec, _) = shape_run(
        &hi_text,
        &hi_units,
        &hi_graphemes,
        false,
        "hi",
        &mut cache,
        &mut units,
        &mut scratch,
        |seg| match seg {
            "न" => 9.0,
            "नम" => 18.0,
            "नमस्ते" => 31.0,
            other => panic!("unexpected Devanagari prefix {other:?}"),
        },
    );
    assert!(hi_rec.iter().all(|&(_, count)| count == 3));
    assert_eq!(hi_glyphs.iter().map(|g| g.advance).collect::<Vec<_>>(), vec![9.0, 9.0, 13.0]);
    assert_ne!(hi_glyphs[0].id, BLANK);
    assert_eq!(units.text_of(hi_glyphs[0].id), Some("नमस्ते"));
    assert_eq!(hi_glyphs[1].id, BLANK);
    assert_eq!(hi_glyphs[2].id, BLANK);
}

#[test]
fn multi_scalar_grapheme_clusters_measure_and_intern_whole_cluster() {
    let cases: &[(&[&[&str]], &[f32])] = &[
        (&[&["（", "👨‍👩‍👧‍👦"], &["）", "："]], &[16.0, 20.0, 16.0, 16.0]),
        (&[&["（", "\u{2764}\u{FE0F}"], &["）"]], &[16.0, 18.0, 16.0]),
        (&[&["（", "か\u{3099}"], &["）"]], &[16.0, 16.0, 16.0]),
        (&[&["“", "主"], &["”", "："]], &[16.0, 16.0, 16.0, 16.0]),
    ];
    let fk = key(&format_canvas_font(16.0, 400, false, "sans-serif"), false, "ja");

    for &(case, expected) in cases {
        let (text, unit_starts, graphemes, labels) = build_run_offsets(case);
        let mut cache = WidthCache::default();
        let mut units = Units::default();
        let mut scratch = ShapeScratch::default();
        let (glyphs, recorded, _) = shape_run(
            &text,
            &unit_starts,
            &graphemes,
            false,
            "ja",
            &mut cache,
            &mut units,
            &mut scratch,
            |seg| match seg {
                "👨‍👩‍👧‍👦" => 20.0,
                "\u{2764}\u{FE0F}" => 18.0,
                "か\u{3099}" | "（" | "）" | "：" | "“" | "主" | "”" => 16.0,
                _ => 24.0,
            },
        );
        assert!(recorded.iter().all(|&(_, count)| count == 1), "{text}: {recorded:?}");
        assert_eq!(glyphs.iter().map(|g| g.advance).collect::<Vec<_>>(), expected, "{text}");
        let bucket = cache.get_bucket(fk.as_key()).expect("cluster bucket");
        for ((g, label), &w) in glyphs.iter().zip(&labels).zip(expected) {
            assert_ne!(g.id, BLANK);
            assert_eq!(units.text_of(g.id), Some(label.as_str()));
            assert_eq!(bucket.get(label.as_str()), Some(&CachedWidths::Single(w)));
        }
    }

    // Pure Latin inside curly quotes stays on the prefix-kerning path.
    let (en_text, en_units, en_graphemes, _) = build_run_offsets(&[&["“", "A", "”"]]);
    let mut cache = WidthCache::default();
    let mut units = Units::default();
    let mut scratch = ShapeScratch::default();
    let (en_glyphs, en_rec, _) = shape_run(
        &en_text,
        &en_units,
        &en_graphemes,
        false,
        "en",
        &mut cache,
        &mut units,
        &mut scratch,
        |seg| match seg {
            "“" => 6.0,
            "“A" => 14.5,
            "“A”" => 19.5,
            other => panic!("unexpected slice {other:?}"),
        },
    );
    assert!(en_rec.iter().all(|&(_, count)| count == 3));
    assert_eq!(en_glyphs.iter().map(|g| g.advance).collect::<Vec<_>>(), vec![6.0, 8.5, 5.0]);
}

#[test]
fn shape_with_families_splits_merged_platform_run_across_css_boundaries() {
    use super::super::web_fallback::{
        EmojiScopeStack, PLATFORM_FAMILY_NAME, build_platform_family_scope,
    };

    let sans = [
        crate::fonts::css::FontFamilyName::named("InterVariable"),
        crate::fonts::css::FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let mono = [
        crate::fonts::css::FontFamilyName::named("OpenMono"),
        crate::fonts::css::FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let span_stack = [
        crate::fonts::css::FontFamilyName::named("SpanColor"),
        crate::fonts::css::FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let selected = vec!["SpanColor".to_owned()];

    // Two adjacent identical U+274C graphemes plus a trailing U+2600 U+FE0F: first in sans emoji,
    // second in mono emoji, third in an inline named-span emoji (all merged into one platform run).
    let text = "\u{274C}\u{274C}\u{2600}\u{FE0F}";
    let g1 = "\u{274C}".len();
    let g2 = g1 + "\u{274C}".len();
    let graphemes = [0u32, g1 as u32, g2 as u32];
    let unit_starts = [0u32, g2 as u32];
    let span_families = [(g2..text.len(), span_stack.as_slice())];
    let scope = build_platform_family_scope(
        text,
        &sans,
        &mono,
        false,
        &[],
        &span_families,
        [
            (0..g1, EmojiScopeStack::Base),
            (g1..g2, EmojiScopeStack::Mono),
            (g2..text.len(), EmojiScopeStack::Span { span_idx: 0, is_mono: false, selected: &selected }),
        ],
        None,
        &[],
        &[],
    );
    let owned_chunks: Vec<(std::ops::Range<usize>, String)> = scope
        .split_grapheme_families(text, &graphemes)
        .expect("merged run spanning distinct CSS stacks must split")
        .into_iter()
        .map(|(r, f)| (r, f.to_owned()))
        .collect();
    assert_eq!(owned_chunks.len(), 3);

    let run = PlatformText {
        text, size: 16.0, scale: 1.0, weight: 400.0, italic: false, rtl: false,
        language: Some("en"), units: &unit_starts, graphemes: &graphemes,
    };
    let mut cache = WidthCache::default();
    let mut units = Units::default();
    let mut scratch = ShapeScratch::default();
    let mut store = DirectStore { cache: &mut cache, units: &mut units };
    let mut calls: Vec<(String, String)> = Vec::new();
    let mut out = Vec::new();
    shape_with_families(
        &run,
        scope.resolve(text),
        Some(&owned_chunks),
        0,
        &mut scratch,
        &mut store,
        |font, sub_text, _spans, ends| {
            calls.push((font.to_owned(), sub_text.to_owned()));
            let w = if font.contains("\"SpanColor\"") {
                24.0
            } else if font.contains("\"OpenMono\"") {
                18.0
            } else {
                14.0
            };
            vec![w; ends.len()]
        },
        &mut out,
    );

    assert_eq!(calls.len(), 3, "each CSS-homogeneous chunk measures separately: {calls:?}");
    assert_eq!(calls[0].1, "\u{274C}");
    assert!(calls[0].0.ends_with("emoji, \"InterVariable\", system-ui, sans-serif"), "{:?}", calls[0]);
    assert_eq!(calls[1].1, "\u{274C}");
    assert!(calls[1].0.ends_with("emoji, \"OpenMono\", ui-monospace, monospace"), "{:?}", calls[1]);
    assert_eq!(calls[2].1, "\u{2600}\u{FE0F}");
    assert!(calls[2].0.ends_with("\"SpanColor\", emoji, system-ui, sans-serif"), "{:?}", calls[2]);

    assert_eq!(out.len(), 3);
    assert_eq!(out.iter().map(|g| g.advance).collect::<Vec<_>>(), vec![14.0, 18.0, 24.0]);
    assert_ne!(out[0].id, out[1].id, "identical U+274C under distinct CSS stacks must intern separately");
    assert_eq!(units.get(out[0].id).unwrap().family, "emoji, \"InterVariable\", system-ui, sans-serif");
    assert_eq!(units.get(out[1].id).unwrap().family, "emoji, \"OpenMono\", ui-monospace, monospace");
    assert_eq!(units.get(out[2].id).unwrap().family, "\"SpanColor\", emoji, system-ui, sans-serif");
}

#[test]
fn shape_with_snaps_fractional_cjk_weights_for_measure_and_raster_key() {
    let cases = [
        ("中文", Some("en"), 440.0, 400u16, "400 16px system-ui, sans-serif"),
        ("中文", Some("zh-CN"), 530.0, 500u16, "500 16px system-ui, sans-serif"),
        ("。", Some("ja"), 440.0, 400u16, "400 16px system-ui, sans-serif"),
        ("Hello", Some("zh-CN"), 440.0, 440u16, "440 16px system-ui, sans-serif"),
        ("Hello", Some("en"), 530.0, 530u16, "530 16px system-ui, sans-serif"),
    ];
    let mut cache = WidthCache::default();
    let mut units = Units::default();
    let mut scratch = ShapeScratch::default();

    for (text, language, weight, expected_weight, expected_font) in cases {
        let graphemes: Vec<u32> = text.char_indices().map(|(i, _)| i as u32).collect();
        let unit_starts = [0u32];
        let run = PlatformText {
            text, size: 16.0, scale: 1.0, weight, italic: false, rtl: false,
            language, units: &unit_starts, graphemes: &graphemes,
        };
        let mut measured_font = None;
        let mut out = Vec::new();
        let mut store = DirectStore { cache: &mut cache, units: &mut units };
        shape_with(
            &run,
            "system-ui, sans-serif",
            0,
            &mut scratch,
            &mut store,
            |font, _spans, ends| {
                measured_font = Some(font.to_owned());
                vec![16.0; ends.len()]
            },
            &mut out,
        );
        scratch.clear_and_trim();

        assert_eq!(measured_font.as_deref(), Some(expected_font), "{text} @ {weight}");
        assert!(!out.is_empty());
        for glyph in &out {
            let unit = units.get(glyph.id).expect("interned platform unit");
            assert_eq!(unit.weight, expected_weight, "{text} @ {weight}");
            assert_eq!(
                format_canvas_font(16.0, unit.weight, unit.italic, &unit.family),
                expected_font,
                "raster font matches measured font for {text} @ {weight}",
            );
        }
    }

    // Repeated CJK run at exact 400 reuses the snapped 440 width-cache entry without re-measuring.
    let mut remeasured = false;
    let mut out = Vec::new();
    let graphemes: Vec<u32> = "中文".char_indices().map(|(i, _)| i as u32).collect();
    let run = PlatformText {
        text: "中文", size: 16.0, scale: 1.0, weight: 400.0, italic: false, rtl: false,
        language: Some("en"), units: &[0], graphemes: &graphemes,
    };
    let mut store = DirectStore { cache: &mut cache, units: &mut units };
    shape_with(
        &run,
        "system-ui, sans-serif",
        0,
        &mut scratch,
        &mut store,
        |_font, _spans, ends| {
            remeasured = true;
            vec![16.0; ends.len()]
        },
        &mut out,
    );
    assert!(!remeasured, "exact 400 CJK run should hit the snapped 440 width-cache bucket");
}

#[test]
fn overwrite_keeps_slot_and_enforces_caps_and_clears_fonts() {
    let mut cache = WidthCache::default();
    let k = key("400 14px sans-serif", false, "en");
    cache.insert(k.as_key(), "ab", CachedWidths::from_slice(&[5.0, 10.0]).unwrap());
    let key_ptr = cache.get_bucket(k.as_key()).unwrap().get_key_value("ab").unwrap().0.as_ptr();
    let font_ptr = cache.fonts[0].0.font.as_ptr();
    let lang_ptr = cache.fonts[0].0.lang.as_ptr();

    cache.insert(k.as_key(), "ab", CachedWidths::from_slice(&[3.0, 6.0, 9.0]).unwrap());
    let (stored_k, stored_v) = cache.get_bucket(k.as_key()).unwrap().get_key_value("ab").unwrap();
    assert_eq!((stored_k.as_ptr(), cache.fonts[0].0.font.as_ptr(), cache.fonts[0].0.lang.as_ptr()), (key_ptr, font_ptr, lang_ptr));
    assert_eq!(stored_v.as_slice(), &[3.0, 6.0, 9.0][..]);
    assert_eq!((cache.entries, cache.total_prefixes, cache.fonts.len()), (1, 3, 1));

    // Overwriting an existing entry at the entry cap stays in place without clearing.
    for i in 1..MAX_WIDTH_CACHE_ENTRIES {
        cache.insert(k.as_key(), &format!("e{i}"), CachedWidths::Single(1.0));
    }
    assert_eq!(cache.entries, MAX_WIDTH_CACHE_ENTRIES);
    cache.insert(k.as_key(), "ab", CachedWidths::Single(7.0));
    assert_eq!(cache.entries, MAX_WIDTH_CACHE_ENTRIES);
    assert_eq!(cache.get_bucket(k.as_key()).unwrap().get_key_value("ab").unwrap().0.as_ptr(), key_ptr);
    assert_eq!(cache.get_bucket(k.as_key()).unwrap().get("ab"), Some(&CachedWidths::Single(7.0)));

    // Growing an existing entry past the prefix cap clears both `by_font` and `fonts`.
    let mut pcache = WidthCache::default();
    let chunk = vec![1.0f32; MAX_SINGLE_CACHED_PREFIXES];
    let fit = MAX_WIDTH_CACHE_PREFIXES / MAX_SINGLE_CACHED_PREFIXES;
    for i in 0..fit - 1 {
        pcache.insert(k.as_key(), &format!("w{i}"), CachedWidths::from_slice(&chunk).unwrap());
    }
    let tail = vec![1.0f32; MAX_SINGLE_CACHED_PREFIXES - 1];
    pcache.insert(k.as_key(), "tail", CachedWidths::from_slice(&tail).unwrap());
    pcache.insert(k.as_key(), "one", CachedWidths::Single(1.0));
    assert_eq!((pcache.entries, pcache.total_prefixes), (fit + 1, MAX_WIDTH_CACHE_PREFIXES));
    pcache.insert(k.as_key(), "one", CachedWidths::from_slice(&[1.0, 2.0]).unwrap());
    assert_eq!((pcache.entries, pcache.total_prefixes, pcache.fonts.len()), (1, 2, 1));
    assert_eq!(pcache.get_bucket(k.as_key()).unwrap().get("one").map(CachedWidths::as_slice), Some(&[1.0, 2.0][..]));
}

#[test]
fn font_key_buckets_isolate_distinct_keys_and_digest_collisions() {
    let mut cache = WidthCache::default();
    let ka = key("400 16px sans-serif", false, "en");
    let kb = key("400 16px serif", false, "en");
    let kc = key("400 16px sans-serif", true, "en");
    let kd = key("400 16px sans-serif", false, "fr");

    // Seed a synthetic outer-digest collision pointing `digest(kb)` at `ka`.
    let digest_b = cache.hasher.hash_one((kb.font.as_str(), kb.rtl, kb.lang.as_str(), kb.scale_bits));
    let mut bucket_a = WordBucket::new();
    bucket_a.insert(Box::from("a"), CachedWidths::Single(5.0));
    cache.fonts.push((ka, bucket_a));
    cache.by_font.insert(digest_b, Bucket::One(0));
    cache.entries = 1;
    cache.total_prefixes = 1;

    cache.insert(kb.as_key(), "b", CachedWidths::Single(9.0));
    cache.insert(kc.as_key(), "c", CachedWidths::Single(11.0));
    cache.insert(kd.as_key(), "d", CachedWidths::Single(13.0));
    assert_eq!(cache.fonts.len(), 4);
    assert_eq!(cache.by_font.get(&digest_b).unwrap().as_slice(), &[0, 1]);
    assert_eq!(cache.get_bucket(kb.as_key()).unwrap().get("b"), Some(&CachedWidths::Single(9.0)));
    assert!(cache.get_bucket(kb.as_key()).unwrap().get("a").is_none());
    assert_eq!(cache.get_bucket(kc.as_key()).unwrap().get("c"), Some(&CachedWidths::Single(11.0)));
    assert_eq!(cache.get_bucket(kd.as_key()).unwrap().get("d"), Some(&CachedWidths::Single(13.0)));

    cache.sync_generation(1);
    assert!(cache.fonts.is_empty() && cache.by_font.is_empty());
    assert_eq!((cache.entries, cache.total_prefixes), (0, 0));
}

#[test]
fn write_canvas_font_matches_format_canvas_font_and_trims_scratch_buf() {
    let sizes = [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -12.0, -0.0, 0.0, f32::MIN_POSITIVE, 12.5, 14.0, 16.0, 96.75];
    let weights = [0u16, 1, 100, 400, 440, 700, 1000, 2000];
    let families = ["", "   ", "\t\n\u{00A0}", "sans-serif", "  serif  ", "\"Inter\", system-ui, sans-serif"];
    let mut buf = String::new();
    for &size in &sizes {
        for &weight in &weights {
            for italic in [false, true] {
                for &family in &families {
                    write_canvas_font(&mut buf, size, weight, italic, family);
                    assert_eq!(buf, format_canvas_font(size, weight, italic, family));
                }
            }
        }
    }

    let mut scratch = ShapeScratch::default();
    scratch.font_buf.reserve(SCRATCH_CAP);
    let ptr = scratch.font_buf.as_ptr();
    let cap = scratch.font_buf.capacity();
    write_canvas_font(&mut scratch.font_buf, 16.0, 400, false, "sans-serif");
    assert_eq!(scratch.font_buf, "400 16px sans-serif");
    assert_eq!((scratch.font_buf.as_ptr(), scratch.font_buf.capacity()), (ptr, cap));

    let long_family = "a".repeat(256);
    write_canvas_font(&mut scratch.font_buf, 16.0, 400, false, &long_family);
    let big_cap = scratch.font_buf.capacity();
    assert!(big_cap >= 256);
    scratch.clear_and_trim();
    assert!(scratch.font_buf.is_empty());
    assert!(scratch.font_buf.capacity() >= SCRATCH_CAP && scratch.font_buf.capacity() < big_cap);
}

#[test]
fn ascii_fast_path_and_monotonic_cursor_handle_edges() {
    for b in 0u8..=127u8 {
        let c = b as char;
        assert!(!joins(c) && !isolates_graphemes(c), "ASCII byte {b:#04x} must bypass join/isolate");
    }

    // Trailing vertical tab (U+000B) remains Unicode `char::is_whitespace` (`BLANK`).
    let mut cache = WidthCache::default();
    let mut units = Units::default();
    let mut scratch = ShapeScratch::default();
    let (vt_glyphs, _, _) = shape_run("A\x0b", &[0], &[0, 1], false, "en", &mut cache, &mut units, &mut scratch, |_| 8.0);
    assert_eq!(vt_glyphs.len(), 2);
    assert_ne!(vt_glyphs[0].id, BLANK);
    assert_eq!(vt_glyphs[1].id, BLANK);

    // Leading skipped graphemes (`units[0] > 0`) and duplicate empty unit (`2, 2`).
    let (sub_glyphs, sub_rec, _) = shape_run(
        "abcdefgh", &[3, 6], &[0, 1, 2, 3, 4, 5, 6, 7], false, "en", &mut cache, &mut units, &mut scratch,
        |s| s.len() as f64 * 7.0,
    );
    let sub_segs: Vec<&str> = sub_rec.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(sub_segs, vec!["d", "de", "def", "g", "gh"]);
    assert_eq!(sub_glyphs.len(), 5);

    let (dup_glyphs, dup_rec, _) = shape_run(
        "AV To", &[0, 2, 2], &[0, 1, 2, 3, 4], false, "en", &mut cache, &mut units, &mut scratch,
        |s| match s { "A" => 10.0, "AV" => 8.0, " " => 4.0, " T" => 12.0, " To" => 19.0, other => panic!("{other:?}") },
    );
    let dup_segs: Vec<&str> = dup_rec.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(dup_segs, vec!["A", "AV", " ", " T", " To"]);
    assert_eq!(dup_glyphs.iter().map(|g| g.advance).collect::<Vec<_>>(), vec![10.0, -2.0, 4.0, 8.0, 7.0]);

    // Warm `shape_with` call hits the cache without reallocating `font_buf` or `FontKey`.
    scratch.font_buf.reserve(SCRATCH_CAP);
    let (buf_ptr, buf_cap) = (scratch.font_buf.as_ptr(), scratch.font_buf.capacity());
    let font_ptr = cache.fonts[0].0.font.as_ptr();
    let run = PlatformText { text: "AV To", size: 16.0, scale: 1.0, weight: 400.0, italic: false, rtl: false, language: Some("en"), units: &[0, 2, 2], graphemes: &[0, 1, 2, 3, 4] };
    let mut out = Vec::new();
    let mut store = DirectStore { cache: &mut cache, units: &mut units };
    shape_with(&run, "sans-serif", 0, &mut scratch, &mut store, |_, _, _| panic!("expected cache hit"), &mut out);
    assert_eq!((scratch.font_buf.as_ptr(), scratch.font_buf.capacity()), (buf_ptr, buf_cap));
    assert_eq!(cache.fonts[0].0.font.as_ptr(), font_ptr);
    assert_eq!(out, dup_glyphs);
}

#[test]
fn non_positive_and_non_finite_sizes_emit_zero_advance_blanks_without_measuring() {
    let pad = "\u{202F}\u{202F}";
    let pad_graphemes = [0u32, "\u{202F}".len() as u32];
    let blank = PlatformGlyph { id: BLANK, advance: 0.0, x_offset: 0.0 };
    let cases: &[(&str, &[u32], &[u32], usize)] = &[
        (pad, &[0], &pad_graphemes, 2),
        ("abc", &[0], &[0, 1, 2], 3),
        ("中文", &[0], &[0, "中".len() as u32], 2),
        ("abcdefgh", &[3, 6], &[0, 1, 2, 3, 4, 5, 6, 7], 5),
        ("AV To", &[0, 2, 2], &[0, 1, 2, 3, 4], 5),
        ("abc", &[], &[0, 1, 2], 0),
        ("abc", &[3], &[0, 1, 2], 0),
    ];
    let (mut cache, mut units, mut scratch) = (WidthCache::default(), Units::default(), ShapeScratch::default());

    for size in [0.0_f32, -0.0, -12.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for &(text, unit_starts, graphemes, expected_len) in cases {
            let run = PlatformText { text, size, scale: 1.0, weight: 400.0, italic: false, rtl: false, language: Some("en"), units: unit_starts, graphemes };
            let mut out = Vec::new();
            let mut store = DirectStore { cache: &mut cache, units: &mut units };
            shape_with(&run, "ui-monospace, monospace", 0, &mut scratch, &mut store, |font, _, _| panic!("size {size:?} must not measure (got font {font:?})"), &mut out);
            assert_eq!(out, vec![blank; expected_len], "size={size:?} text={text:?}");
        }
    }

    // Multi-chunk `shape_with_families` at size 0 also emits zero-advance blanks without measuring.
    let run = PlatformText { text: "ab", size: 0.0, scale: 1.0, weight: 400.0, italic: false, rtl: false, language: Some("en"), units: &[0], graphemes: &[0, 1] };
    let chunks = [(0..1, "sans-serif".to_owned()), (1..2, "ui-monospace, monospace".to_owned())];
    let (mut out, mut store) = (Vec::new(), DirectStore { cache: &mut cache, units: &mut units });
    shape_with_families(&run, "sans-serif", Some(&chunks), 0, &mut scratch, &mut store, |font, _, _, _| panic!("size-0 chunk must not measure (got font {font:?})"), &mut out);
    assert_eq!(out, vec![blank, blank]);
    assert_eq!((cache.entries, cache.total_prefixes, units.len()), (0, 0, 0));

    // Positive sizes keep measuring and caching normally.
    let pos_run = PlatformText { text: pad, size: 14.0, scale: 1.0, weight: 400.0, italic: false, rtl: false, language: Some("en"), units: &[0], graphemes: &pad_graphemes };
    let (mut measured_font, mut pos_out) = (None, Vec::new());
    let mut store = DirectStore { cache: &mut cache, units: &mut units };
    shape_with(&pos_run, "ui-monospace, monospace", 0, &mut scratch, &mut store, |font, _, ends| { measured_font = Some(font.to_owned()); vec![2.1; ends.len()] }, &mut pos_out);
    assert_eq!(measured_font.as_deref(), Some("400 14px ui-monospace, monospace"));
    assert_eq!(pos_out, vec![PlatformGlyph { id: BLANK, advance: 2.1, x_offset: 0.0 }; 2]);
}

#[test]
fn shape_with_keeps_logical_font_size_and_isolates_scale_in_caches() {
    let (mut cache, mut units, mut scratch) = (WidthCache::default(), Units::default(), ShapeScratch::default());
    let mut run_at = |size: f32, scale: f32, dev_w: f64| -> (Option<String>, Vec<PlatformGlyph>) {
        let run = PlatformText { text: "T", size, scale, weight: 440.0, italic: false, rtl: false, language: Some("en"), units: &[0], graphemes: &[0] };
        let (mut seen, mut out) = (None, Vec::new());
        let mut store = DirectStore { cache: &mut cache, units: &mut units };
        shape_with(&run, "system-ui, sans-serif", 0, &mut scratch, &mut store, |font, _, _| { seen = Some(font.to_owned()); vec![dev_w] }, &mut out);
        (seen, out)
    };

    // 12px @ 1x and 12px @ 2x (24 device px) share logical CSS font "440 12px ..."
    // yet stay isolated in both WidthCache and interned Unit IDs (and from 24px @ 1x).
    let (f_1x, g_1x) = run_at(12.0, 1.0, 7.5);
    let (f_2x, g_2x) = run_at(24.0, 2.0, 15.0);
    let (f_24, g_24) = run_at(24.0, 1.0, 13.5);
    assert_eq!(f_1x.as_deref(), Some("440 12px system-ui, sans-serif"));
    assert_eq!(f_2x.as_deref(), Some("440 12px system-ui, sans-serif"));
    assert_eq!(f_24.as_deref(), Some("440 24px system-ui, sans-serif"));
    assert_eq!((g_1x[0].advance, g_2x[0].advance, g_24[0].advance), (7.5, 15.0, 13.5));
    assert_ne!(g_1x[0].id, g_2x[0].id);
    assert_ne!(g_24[0].id, g_2x[0].id);
    assert_eq!(g_1x[0].id, g_24[0].id);

    // Warm hits reuse their own scale bucket; invalid scales normalize to 1.0.
    let (f_2x_warm, g_2x_warm) = run_at(24.0, 2.0, 999.0);
    assert_eq!((f_2x_warm, g_2x_warm), (None, g_2x.clone()));
    for bad in [0.0_f32, -2.0, f32::NAN, f32::INFINITY] {
        let (f_bad, g_bad) = run_at(12.0, bad, 999.0);
        assert_eq!((f_bad, g_bad), (None, g_1x.clone()), "scale={bad:?}");
    }
    assert_eq!(units.get(g_2x[0].id).unwrap().scale_bits, 2.0f32.to_bits());
    assert_eq!(units.get(g_1x[0].id).unwrap().scale_bits, 1.0f32.to_bits());

    // Multi-chunk `shape_with_families` forwards `scale` to every sub-run.
    let run = PlatformText { text: "ab", size: 21.0, scale: 1.5, weight: 400.0, italic: false, rtl: false, language: Some("en"), units: &[0], graphemes: &[0, 1] };
    let chunks = [(0..1, "system-ui".to_owned()), (1..2, "ui-monospace".to_owned())];
    let (mut fonts, mut out, mut store) = (Vec::new(), Vec::new(), DirectStore { cache: &mut cache, units: &mut units });
    shape_with_families(&run, "system-ui", Some(&chunks), 0, &mut scratch, &mut store, |font, _, _, _| { fonts.push(font.to_owned()); vec![9.0] }, &mut out);
    assert_eq!(fonts, vec!["400 14px system-ui", "400 14px ui-monospace"]);
    assert!(out.iter().all(|g| units.get(g.id).unwrap().scale_bits == 1.5f32.to_bits()));

    // Zoomed layout sizes divided by window_scale (not window_scale * zoom) keep zoom in CSS px.
    for (ws, size, zoom, want) in [
        (1.0_f32, 12.0_f32, 1.125_f32, "440 13.5px system-ui, sans-serif"),
        (2.0, 12.0, 1.125, "440 13.5px system-ui, sans-serif"),
        (1.0, 22.0, 0.875, "440 19.25px system-ui, sans-serif"),
        (2.0, 22.0, 0.875, "440 19.25px system-ui, sans-serif"),
    ] {
        let zrun = PlatformText { text: "T", size: size * (ws * zoom), scale: ws, weight: 440.0, italic: false, rtl: false, language: Some("en"), units: &[0], graphemes: &[0] };
        let (mut seen, mut zout, mut zstore) = (None, Vec::new(), DirectStore { cache: &mut cache, units: &mut units });
        shape_with(&zrun, "system-ui, sans-serif", 0, &mut scratch, &mut zstore, |font, _, _| { seen = Some(font.to_owned()); vec![10.0] }, &mut zout);
        assert_eq!(seen.as_deref(), Some(want), "ws={ws} size={size} zoom={zoom}");
        assert_eq!(units.get(zout[0].id).unwrap().scale_bits, ws.to_bits());
    }
}
