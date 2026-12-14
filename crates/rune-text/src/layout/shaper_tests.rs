use std::sync::Arc;

use parley::fontique::{Blob, Synthesis};
use parley_engine::itemize::{Item, Segment};
use parley_engine::shape::CharCluster;
use parley_engine::{
    Analysis, AnalysisOptions, Analyzer, FontData, FontInstance, FontInstanceRef, FontMetrics,
    FontSelector, ShapeOptions, ShapedText, Shaper,
};

use crate::fonts::default_fonts::DEFAULT_FONTS;
use crate::{TextStyle, TextSystem};

struct SingleFont(FontInstance);

impl FontSelector for SingleFont {
    fn select_font(
        &mut self,
        _segment: &Segment,
        _options: &ShapeOptions<'_>,
        _cluster: &mut CharCluster,
    ) -> Option<FontInstanceRef<'_>> {
        Some(self.0.as_ref())
    }
}

fn inter_font() -> FontInstance {
    FontInstance {
        font: FontData::new(Blob::new(Arc::new(DEFAULT_FONTS[0])), 0),
        synthesis: Synthesis::default(),
    }
}

fn shape_with_shaper(shaper: &mut Shaper, text: &str, font: &FontInstance) -> ShapedText {
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    analyzer.analyze(text, &AnalysisOptions::default(), &mut analysis);
    let char_count = analysis.char_info().len();
    let styles = vec![0u16; char_count];
    let mut shaped = ShapedText::new();
    let items = [Item {
        char_end: u32::try_from(char_count).expect("test text fits in u32"),
        options: ShapeOptions {
            font_size: 16.0,
            language: None,
            features: &[],
            variations: &[],
        },
    }];
    shaper.shape_text(
        text,
        &analysis,
        &styles,
        items,
        SingleFont(font.clone()),
        &mut shaped,
    );
    shaped
}

#[test]
fn single_glyph_ascii_and_utf8_shaping_leaves_glyphs_unreserved_and_runs_exact() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        size_of::<super::cache::Entry<std::rc::Rc<crate::Layout<crate::Ink>>>>(),
        32
    );

    let font = inter_font();
    let mut shaper = Shaper::default();

    for text in ["abcde 12345 fghij", "α β γ δ ε ζ η θ"] {
        let char_count = text.chars().count();
        let shaped = shape_with_shaper(&mut shaper, text, &font);
        assert_eq!(
            shaped.characters().len(),
            char_count,
            "character count for {text:?}"
        );
        assert_eq!(
            shaped.characters_capacity(),
            char_count,
            "exact character capacity for {text:?}"
        );
        assert_eq!(
            shaped.shaped_clusters_capacity(),
            char_count,
            "exact cluster capacity for {text:?}",
        );
        assert!(
            shaped.glyphs().is_empty(),
            "single-glyph zero-offset runs inline glyphs for {text:?}"
        );
        assert_eq!(
            shaped.glyphs_capacity(),
            0,
            "glyphs vec stays unallocated for {text:?}"
        );
        assert_eq!(shaped.runs().len(), 1);
        assert_eq!(
            shaped.runs_capacity(),
            1,
            "1-run text avoids RawVec 4-slot over-allocation"
        );
        assert_eq!(shaped.fonts().len(), 1);
        assert_eq!(
            shaped.fonts_capacity(),
            1,
            "1-font text avoids RawVec 4-slot over-allocation"
        );
    }

    // A multi-glyph combining-mark cluster still allocates `glyphs` on demand.
    let multi = shape_with_shaper(&mut shaper, "a\u{0301}\u{0302}\u{0303}", &font);
    assert_eq!(multi.characters().len(), 4);
    assert_eq!(multi.characters_capacity(), 4);
    assert!(
        !multi.glyphs().is_empty(),
        "multi-glyph cluster pushes out-of-line glyphs"
    );
    assert!(multi.glyphs_capacity() >= multi.glyphs().len());
}

#[test]
fn cjk_shaping_reserves_char_count_not_utf8_byte_len() {
    let font = inter_font();
    let mut shaper = Shaper::default();
    let text = "你好世界中文測試文本";
    let char_count = text.chars().count();
    assert_eq!(text.len(), 30);
    assert_eq!(char_count, 10);

    let shaped = shape_with_shaper(&mut shaper, text, &font);
    assert_eq!(shaped.characters().len(), char_count);
    assert_eq!(shaped.characters_capacity(), char_count);
    assert!(shaped.characters_capacity() < text.len());
    assert_eq!(shaped.shaped_clusters_capacity(), char_count);
    assert!(shaped.glyphs().is_empty());
    assert_eq!(shaped.glyphs_capacity(), 0);
    assert_eq!(shaped.runs_capacity(), 1);
    assert_eq!(shaped.fonts_capacity(), 1);
}

#[test]
fn shaper_retained_bytes_gauge_and_trim_thread_caches() {
    assert_eq!(super::shaper_gauge::SHAPER_GAUGE.name(), "rune.text.shaper");
    assert_eq!(
        super::shaper_gauge::SHAPER_GAUGE.kind(),
        procwatch::GaugeKind::Heap
    );

    let font = inter_font();
    let mut shaper = Shaper::default();
    assert_eq!(
        shaper.retained_bytes(),
        0,
        "fresh shaper retains zero bytes"
    );

    let _ = shape_with_shaper(&mut shaper, "Shaper retained bytes probe", &font);
    let retained = shaper.retained_bytes();
    assert!(retained > 0, "shaper caches retain bytes after shaping");
    assert!(Shaper::total_retained_bytes() >= retained);
    drop(shaper);

    // Populate thread-local FontMetrics memo, shape through TextSystem, and verify rest()
    // resets the shaper gauge and clears the thread-local FontMetrics memo.
    let _ = FontMetrics::from_font_instance(&font, 14.0, &[]);
    assert!(
        FontMetrics::memo_len() > 0,
        "FontMetrics::from_font_instance populates memo"
    );

    let mut text = TextSystem::default();
    let _ = text.layout_rich(
        "Shaper gauge lifecycle check",
        &[],
        TextStyle::new(14.0, 400.0),
        1.0,
        None,
    );
    text.end_commit();
    if procwatch::gauges_enabled() {
        assert!(
            super::shaper_gauge::SHAPER_GAUGE.get() > 0,
            "rune.text.shaper reports live shaper bytes"
        );
    }

    text.rest();
    assert_eq!(
        FontMetrics::memo_len(),
        0,
        "TextSystem::rest clears parley_engine thread memo"
    );
    drop(text);
}

#[test]
fn feature_cache_reuses_parsed_css_and_clears_on_idle_rest() {
    let mut cache = super::span::FeatureCache::default();
    let empty = cache.resolve("", &[]);
    assert!(empty.features().is_empty());
    assert_eq!(empty.ligated(), Some(&super::span::LIGATURES_ON[..]));
    assert!(empty.tracked());
    assert!(!empty.stripped());
    assert_eq!(cache.len(), 0, "empty features must not populate cache");

    let tnum_a = cache.resolve("'tnum' 1", &[]);
    assert_eq!(cache.len(), 1);
    let tnum_b = cache.resolve("'tnum' 1", &[]);
    assert_eq!(cache.len(), 1, "repeat lookup must hit cache");
    assert_eq!(tnum_a.features(), tnum_b.features());
    assert_eq!(tnum_a.features().len(), 1);
    assert_eq!(tnum_a.features()[0].tag, parley::setting::Tag::new(b"tnum"));
    assert_eq!(tnum_a.ligated().expect("cached ligated").len(), 3);
    assert!(tnum_a.tracked());
    assert!(!tnum_a.stripped());

    let untrak = cache.resolve("'trak' 0, 'ss01' 1", &[]);
    assert!(!untrak.tracked());
    assert!(untrak.stripped());
    assert_eq!(untrak.features().len(), 1);
    assert_eq!(untrak.features()[0].tag, parley::setting::Tag::new(b"ss01"));

    let overridden = cache.resolve("'trak' 0, 'tnum' 0", &[(*b"trak", 1), (*b"tnum", 1)]);
    assert!(overridden.tracked());
    assert!(overridden.stripped());
    assert_eq!(overridden.features().len(), 1);
    assert_eq!(overridden.features()[0].value, 1);

    let mut text = TextSystem::default();
    let style = TextStyle {
        features: "'tnum' 1",
        ..TextStyle::new(14.0, 400.0)
    };
    let _ = text.layout_rich("0123456789", &[], style, 1.0, None);
    assert_eq!(text.feature_cache.len(), 1);
    text.trim_unused();
    assert_eq!(
        text.feature_cache.len(),
        1,
        "soft trim keeps feature cache warm"
    );
    text.rest();
    assert_eq!(
        text.feature_cache.len(),
        0,
        "idle rest clears feature cache"
    );
}
#[test]
fn feature_cache_stops_at_first_malformed_css_error_and_caps_oversized_entries() {
    let mut cache = super::span::FeatureCache::default();

    // Match Parley's `FontFeatures::Source` stop-at-first-error boundary: an out-of-range value
    // halts parsing instead of skipping ahead to subsequent valid tags.
    let err_first = cache.resolve("'liga' 65536, 'tnum' 1", &[]);
    assert!(
        err_first.features().is_empty(),
        "malformed first entry must stop before tnum"
    );

    let err_mid = cache.resolve("'ss01' 1, 'liga' 65536, 'tnum' 1", &[]);
    assert_eq!(err_mid.features().len(), 1);
    assert_eq!(
        err_mid.features()[0].tag,
        parley::setting::Tag::new(b"ss01")
    );

    // Oversized feature lists (>16 features) still resolve accurately without entering the cache.
    let len_before = cache.len();
    let bytes_before = cache.bytes();
    let huge = "'ss01' 1, 'ss02' 1, 'ss03' 1, 'ss04' 1, 'ss05' 1, 'ss06' 1, 'ss07' 1, 'ss08' 1, \
                'ss09' 1, 'ss10' 1, 'ss11' 1, 'ss12' 1, 'ss13' 1, 'ss14' 1, 'ss15' 1, 'ss16' 1, 'ss17' 1";
    let resolved = cache.resolve(huge, &[]);
    assert_eq!(resolved.features().len(), 17);
    assert_eq!(
        cache.len(),
        len_before,
        "oversized feature list must bypass cache"
    );
    assert_eq!(cache.bytes(), bytes_before);

    cache.clear();
    assert_eq!((cache.len(), cache.bytes()), (0, 0));
}

#[test]
fn shape_scratch_reuses_buffers_skips_plain_rebreak_and_drops_to_zero_on_trim_and_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    assert!(
        !text.family_stacks.has_shape_scratch(),
        "fresh TextSystem starts with 0 B shape scratch"
    );
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);

    // First cold shape with non-ASCII punctuation, emoji, zero-width control, spans, and no-wrap
    // populates and retains the boxed ShapeScratch.
    let rich_a = "Streaming\u{200B} token\u{2019}s \u{1F525} with bold and mono";
    let spans_a = [
        crate::Span {
            start: 0,
            end: 9,
            weight: Some(700.0),
            ..Default::default()
        },
        crate::Span {
            start: rich_a.find("mono").unwrap() as u32,
            end: rich_a.len() as u32,
            mono: true,
            ..Default::default()
        },
    ];
    let input_a = crate::TextInput {
        no_wrap_ranges: &[(0, 9)],
        ..crate::TextInput::plain(rich_a, &spans_a, style)
    };
    let _ = text.layout_input(
        &input_a,
        1.0,
        Some(240.0),
        parley::Alignment::Start,
        crate::Keep::Cached,
    );
    assert!(text.family_stacks.has_shape_scratch());
    let ptr_first = text
        .family_stacks
        .shape_scratch_ptr()
        .expect("scratch allocated on cold shape");
    assert!(text.family_stacks.shape_scratch_total_capacity() > 0);
    assert_eq!(text.family_stacks.scratch_reuses, 0);

    // Subsequent cold shapes reuse the exact same boxed ShapeScratch allocation.
    let rich_b = "Next\u{200B} update \u{2014} 1\u{FE0F}\u{20E3} and more text";
    let spans_b = [crate::Span {
        start: 0,
        end: 4,
        italic: true,
        ..Default::default()
    }];
    let input_b = crate::TextInput {
        no_wrap_ranges: &[(0, 4)],
        ..crate::TextInput::plain(rich_b, &spans_b, style)
    };
    let _ = text.layout_input(
        &input_b,
        1.0,
        Some(240.0),
        parley::Alignment::Start,
        crate::Keep::Cached,
    );
    assert_eq!(text.family_stacks.shape_scratch_ptr(), Some(ptr_first));
    assert_eq!(text.family_stacks.scratch_reuses, 1);

    // Plain single-line and multi-line re-breaks hit the cached fast path before taking scratch.
    let plain = "Re-break fast path skips scratch allocation on width changes";
    let held = text.layout_rich(plain, &[], style, 1.0, None);
    text.end_commit();
    text.trim_unused();
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "trim_unused must drop boxed ShapeScratch to 0 B"
    );
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);

    let rebroken_before = text.rebroken;
    let wide = text.layout_rich(plain, &[], style, 1.0, Some(2000.0));
    assert!(wide.lines().count() == 1);
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "plain_single single-line re-break must not allocate ShapeScratch"
    );
    let narrow = text.layout_rich(plain, &[], style, 1.0, Some(80.0));
    assert!(narrow.lines().count() > 1);
    assert_eq!(text.rebroken, rebroken_before + 1);
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "plain multi-line re-break without inline extras must not allocate ShapeScratch"
    );
    drop((held, wide, narrow));

    // Cold shape after trim_unused re-allocates scratch cleanly, and rest() drops it back to 0 B.
    let _ = text.layout_rich(
        "Fresh text \u{2014} \u{1F525} after trim",
        &[],
        style,
        1.0,
        None,
    );
    assert!(text.family_stacks.has_shape_scratch());
    assert!(text.family_stacks.shape_scratch_total_capacity() > 0);
    text.end_commit();
    text.rest();
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "rest() must drop boxed ShapeScratch to 0 B"
    );
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);

    // Keep::Secret uses a throwaway scratch box and never populates or reuses cached ShapeScratch.
    let secret_input = crate::TextInput::plain("Secret\u{200B} \u{1F525} passphrase", &[], style);
    let _ = text.layout_input(
        &secret_input,
        1.0,
        Some(200.0),
        parley::Alignment::Start,
        crate::Keep::Secret,
    );
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "Keep::Secret must not populate retained ShapeScratch"
    );

    // Shaping still works identically after rest(), Keep::Secret does not increment scratch_reuses
    // when scratch is already retained, and release_hidden() drops scratch back to 0 B.
    let rebuilt = text.layout_rich(
        "Post-rest \u{1F525} layout check",
        &[],
        style,
        1.0,
        Some(200.0),
    );
    assert_eq!(rebuilt.lines().count(), 1);
    assert!(text.family_stacks.has_shape_scratch());
    let reuses_before_secret = text.family_stacks.scratch_reuses;
    let ptr_before_secret = text.family_stacks.shape_scratch_ptr();
    let _ = text.layout_input(
        &secret_input,
        1.0,
        Some(200.0),
        parley::Alignment::Start,
        crate::Keep::Secret,
    );
    assert_eq!(text.family_stacks.scratch_reuses, reuses_before_secret);
    assert_eq!(text.family_stacks.shape_scratch_ptr(), ptr_before_secret);

    text.release_hidden();
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "release_hidden() must drop boxed ShapeScratch to 0 B"
    );
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);
}

const IBM_PLEX_MONO: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn plex_mono_font() -> FontInstance {
    FontInstance {
        font: FontData::new(Blob::new(Arc::new(IBM_PLEX_MONO)), 0),
        synthesis: Synthesis::default(),
    }
}

fn shape_with_options(
    shaper: &mut Shaper,
    text: &str,
    font: &FontInstance,
    font_size: f32,
    features: &[parley::FontFeature],
) -> ShapedText {
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    analyzer.analyze(text, &AnalysisOptions::default(), &mut analysis);
    let char_count = analysis.char_info().len();
    let styles = vec![0u16; char_count];
    let mut shaped = ShapedText::new();
    if char_count == 0 {
        return shaped;
    }
    let items = [Item {
        char_end: u32::try_from(char_count).expect("test text fits in u32"),
        options: ShapeOptions {
            font_size,
            language: None,
            features,
            variations: &[],
        },
    }];
    shaper.shape_text(
        text,
        &analysis,
        &styles,
        items,
        SingleFont(font.clone()),
        &mut shaped,
    );
    shaped
}

fn assert_shaped_bit_identical(expected: &ShapedText, actual: &ShapedText, label: &str) {
    let run_key = |r: &parley_engine::ShapedRun| {
        (
            r.range.clone(),
            r.font_size.to_bits(),
            r.font_index,
            r.characters_range.clone(),
            r.shaped_clusters_range.clone(),
            r.glyphs_range.clone(),
            r.normalized_coords_range.clone(),
            r.bidi_level,
            r.advance.to_bits(),
            r.font_metrics,
        )
    };
    let cluster_key = |c: &parley_engine::shape::ShapedCluster| {
        (
            c.chars_range(),
            c.style_index,
            c.glyph_offset,
            c.glyph_len(),
            c.has_inline_glyph(),
            c.is_grapheme_start(),
            c.is_soft_wrap_opportunity_before(),
            c.whitespace(),
            c.advance.to_bits(),
        )
    };
    assert_eq!(expected.runs().len(), actual.runs().len(), "{label}: runs");
    for (i, (er, ar)) in expected.runs().iter().zip(actual.runs()).enumerate() {
        assert_eq!(run_key(er), run_key(ar), "{label}: run[{i}]");
    }
    assert_eq!(expected.characters(), actual.characters(), "{label}: chars");
    assert_eq!(
        expected.shaped_clusters().len(),
        actual.shaped_clusters().len(),
        "{label}: clusters"
    );
    for (i, (ec, ac)) in expected
        .shaped_clusters()
        .iter()
        .zip(actual.shaped_clusters())
        .enumerate()
    {
        assert_eq!(cluster_key(ec), cluster_key(ac), "{label}: cluster[{i}]");
    }
    assert_eq!(
        expected.glyphs().len(),
        actual.glyphs().len(),
        "{label}: glyphs"
    );
    for (i, (eg, ag)) in expected.glyphs().iter().zip(actual.glyphs()).enumerate() {
        assert_eq!(
            (eg.id, eg.x.to_bits(), eg.y.to_bits(), eg.advance.to_bits()),
            (ag.id, ag.x.to_bits(), ag.y.to_bits(), ag.advance.to_bits()),
            "{label}: glyph[{i}]"
        );
    }
    assert_eq!(
        expected.normalized_coords(),
        actual.normalized_coords(),
        "{label}: coords"
    );
}

#[test]
fn ascii_shape_table_matches_harfrust_bit_for_bit_across_fonts_features_and_edge_cases() {
    let fonts = [
        ("Inter-Regular", inter_font()),
        (
            "Inter-SemiBold",
            FontInstance {
                font: FontData::new(Blob::new(Arc::new(DEFAULT_FONTS[2])), 0),
                synthesis: Synthesis::default(),
            },
        ),
        ("IBMPlexMono", plex_mono_font()),
    ];
    let samples = [
        "AVATAR Wait To Yo Va We Te Tr Ta Wo Ly Pa",
        "The quick brown fox jumps over the lazy dog. 0123456789!?,.",
        "fi fl ffi ffl office waffle efficient",
        "12:34 A-B (ABC) 2x3 a->b != === <= >=",
        "line one\nline two\r\nline three\rline four\n\r\n",
        " ",
        "   ",
        "\n",
        "\r\n",
        "VVVVAAAA",
        "Hello AVATAR \u{4E16}\u{754C} \u{0645}\u{0631}\u{062D}\u{0628}\u{0627} Wait To!",
    ];
    let kern_off = [parley::FontFeature::new(
        parley::setting::Tag::new(b"kern"),
        0,
    )];
    let tnum_zero = [
        parley::FontFeature::new(parley::setting::Tag::new(b"tnum"), 1),
        parley::FontFeature::new(parley::setting::Tag::new(b"zero"), 1),
    ];
    let lig_off = [
        parley::FontFeature::new(parley::setting::Tag::new(b"liga"), 0),
        parley::FontFeature::new(parley::setting::Tag::new(b"clig"), 0),
        parley::FontFeature::new(parley::setting::Tag::new(b"calt"), 0),
        parley::FontFeature::new(parley::setting::Tag::new(b"dlig"), 0),
    ];
    let feature_sets: [(&str, &[parley::FontFeature]); 4] = [
        ("default", &[]),
        ("kern=0", &kern_off),
        ("tnum+zero", &tnum_zero),
        ("lig_off", &lig_off),
    ];

    for (font_name, font) in &fonts {
        for (feat_name, feats) in feature_sets {
            let mut warm = Shaper::default();
            // Warm the shape plan past Cold(1..23) -> Ready (24th run builds AsciiShapeTable).
            for _ in 0..23 {
                let _ = shape_with_options(&mut warm, "warmup cold", font, 16.0, feats);
            }
            assert_eq!(
                warm.ascii_table_hits(),
                0,
                "{font_name}/{feat_name}: must stay Cold before the 24th plain-ASCII run"
            );
            let _ = shape_with_options(&mut warm, "warmup ready", font, 16.0, feats);
            let hits_before = warm.ascii_table_hits();
            assert_eq!(
                hits_before, 1,
                "{font_name}/{feat_name}: 24th ASCII run must build and hit AsciiShapeTable"
            );

            // Forced HarfRust reference shaper with the ASCII fast path explicitly disabled.
            let mut reference = Shaper::default();
            reference.set_ascii_fast_path_enabled(false);

            for &sample in &samples {
                for size in [11.0_f32, 16.0, 24.5] {
                    let expected = shape_with_options(&mut reference, sample, font, size, feats);
                    let hits_pre = warm.ascii_table_hits();
                    let actual = shape_with_options(&mut warm, sample, font, size, feats);
                    let label = format!("{font_name}/{feat_name}@{size} {sample:?}");
                    assert_shaped_bit_identical(&expected, &actual, &label);
                    if sample == "AVATAR Wait To Yo Va We Te Tr Ta Wo Ly Pa" {
                        assert_eq!(
                            warm.ascii_table_hits(),
                            hits_pre + 1,
                            "{label}: kerned ASCII sample must execute through AsciiShapeTable"
                        );
                    }
                }
            }
            assert_eq!(
                reference.ascii_table_hits(),
                0,
                "{font_name}/{feat_name}: reference shaper must bypass AsciiShapeTable"
            );
            assert!(
                warm.ascii_table_hits() > hits_before,
                "{font_name}/{feat_name}: warmed shaper must serve runs via AsciiShapeTable"
            );
        }
    }
}

#[test]
fn ascii_font_selection_preserves_primary_preference_and_style_splits() {
    // Primary font covers 'A' (not '!'); fallback font covers both '!' and 'A'.
    // Shaping "!A" must pick fallback for '!' and still prefer primary for 'A', with exact
    // per-grapheme callbacks and zero duplicate probes.
    struct FallbackPrioritySelector {
        primary: FontInstance,
        fallback: FontInstance,
        calls: usize,
    }
    impl FontSelector for &mut FallbackPrioritySelector {
        fn select_font(
            &mut self,
            _segment: &Segment,
            _options: &ShapeOptions<'_>,
            cluster: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            self.calls += 1;
            if cluster.chars()[0].ch == '!' {
                Some(self.fallback.as_ref())
            } else {
                Some(self.primary.as_ref())
            }
        }
    }

    struct StyleSelector {
        fonts: [FontInstance; 2],
        calls: usize,
    }
    impl FontSelector for &mut StyleSelector {
        fn select_font(
            &mut self,
            _segment: &Segment,
            _options: &ShapeOptions<'_>,
            cluster: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            self.calls += 1;
            let idx = usize::from(cluster.style_index()).min(1);
            Some(self.fonts[idx].as_ref())
        }
    }

    let inter = inter_font();
    let mono = plex_mono_font();
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    let mut shaper = Shaper::default();
    let mut shaped = ShapedText::new();

    let fallback_text = "!A";
    analyzer.analyze(fallback_text, &AnalysisOptions::default(), &mut analysis);
    let styles = vec![0u16; fallback_text.len()];
    let mut fb = FallbackPrioritySelector {
        primary: inter.clone(),
        fallback: mono.clone(),
        calls: 0,
    };
    shaper.shape_text(
        fallback_text,
        &analysis,
        &styles,
        [Item {
            char_end: 2,
            options: ShapeOptions {
                font_size: 16.0,
                language: None,
                features: &[],
                variations: &[],
            },
        }],
        &mut fb,
        &mut shaped,
    );
    assert_eq!(
        fb.calls, 2,
        "must invoke select_font once per grapheme without duplicates"
    );
    assert_eq!(
        shaped.runs().len(),
        2,
        "fallback '!' must not steal primary 'A'"
    );
    assert_eq!(shaped.runs()[0].range.byte_range, 0..1);
    assert_eq!(shaped.runs()[1].range.byte_range, 1..2);
    assert_eq!(shaped.fonts()[shaped.runs()[0].font_index], mono);
    assert_eq!(shaped.fonts()[shaped.runs()[1].font_index], inter);

    // Changing style_index mid-segment must split into two font runs.
    let mixed = "Hello world code";
    analyzer.analyze(mixed, &AnalysisOptions::default(), &mut analysis);
    let mut mixed_styles = vec![0u16; mixed.len()];
    mixed_styles[12..].fill(1);
    let mut style_sel = StyleSelector {
        fonts: [inter.clone(), mono.clone()],
        calls: 0,
    };
    shaper.shape_text(
        mixed,
        &analysis,
        &mixed_styles,
        [Item {
            char_end: u32::try_from(mixed.len()).unwrap(),
            options: ShapeOptions {
                font_size: 16.0,
                language: None,
                features: &[],
                variations: &[],
            },
        }],
        &mut style_sel,
        &mut shaped,
    );
    assert_eq!(style_sel.calls, mixed.len());
    assert_eq!(
        shaped.runs().len(),
        2,
        "style change must split into two font runs"
    );
    assert_eq!(shaped.runs()[0].range.byte_range, 0..12);
    assert_eq!(shaped.runs()[1].range.byte_range, 12..16);
    assert_eq!(shaped.fonts()[shaped.runs()[0].font_index], inter);
    assert_eq!(shaped.fonts()[shaped.runs()[1].font_index], mono);
}

#[test]
fn plain_ascii_cold_layout_fastpath_handles_empty_kerning_ligatures_crlf_and_wrapping() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Empty string still produces a valid single cursor-height line.
    let empty = text.layout_rich("", &[], style, 1.0, None);
    assert_eq!(empty.lines().count(), 1);

    // Warm the ASCII shape table and exercise the cold single-face ASCII post-pass short-circuit
    // across kerning, ligature triggers, CRLF newlines, and narrow wrapping.
    for sample in [
        "First warmup label",
        "Second warmup label",
        "AVATAR Wait To Yo Va We",
        "office waffle fi fl ffi",
        "alpha\r\nbeta\ngamma",
    ] {
        let layout = text.layout_rich(sample, &[], style, 1.0, None);
        assert!(layout.lines().count() >= 1);
        assert!(layout.width() > 0.0);
        assert!(
            !text.has_unresolved_fallback,
            "plain ASCII should never mark unresolved fallback"
        );
    }

    let wrapped = text.layout_rich(
        "The quick brown fox jumps over the lazy dog while testing AVATAR Wait To wrapping",
        &[],
        style,
        1.0,
        Some(120.0),
    );
    assert!(
        wrapped.lines().count() >= 3,
        "narrow max_width must wrap plain ASCII cleanly"
    );
}

#[test]
fn inter_prose_hits_ascii_table_and_falls_back_on_combining_and_case_context() {
    const MICRO_PARAGRAPH: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift under a \
        steady coastal breeze. Pebble willow ember tide along the breakwater while the text shaper \
        measures clusters, resolves font fallback, breaks wrapped lines, and computes glyph runs \
        deterministically across desktop platforms. Juniper kestrel lumen and nimbus opal prism keep \
        line metrics stable during interactive resizing and caret navigation.";
    let prefixed = format!("[000000] {MICRO_PARAGRAPH}");
    let inter = inter_font();
    let mut warm = Shaper::default();
    for _ in 0..24 {
        let _ = shape_with_options(&mut warm, "warmup prose", &inter, 14.0, &[]);
    }
    assert_eq!(
        warm.ascii_table_hits(),
        1,
        "24th run builds Inter AsciiShapeTable"
    );

    let mut reference = Shaper::default();
    reference.set_ascii_fast_path_enabled(false);
    let mut check = |sample: &str, expect_hit: bool| {
        let expected = shape_with_options(&mut reference, sample, &inter, 14.0, &[]);
        let hits_pre = warm.ascii_table_hits();
        let actual = shape_with_options(&mut warm, sample, &inter, 14.0, &[]);
        assert_shaped_bit_identical(&expected, &actual, sample);
        assert_eq!(
            warm.ascii_table_hits(),
            hits_pre + usize::from(expect_hit),
            "{sample:?}"
        );
    };

    // Pure-ASCII prose with 'i'/'j', lowercase brackets, and hyphens hits AsciiShapeTable (0-ULP).
    for s in [
        MICRO_PARAGRAPH,
        "Juniper kestrel jumps over quiet islands; [a] hello-world, a: b.",
        "fi fl ffi",
        "AVATAR Wait To Yo Va We Te Tr Ta Wo Ly Pa",
    ] {
        check(s, true);
    }
    // Combining marks after 'i'/'j' (ccmp Format2) and calt punctuation shifts fall back (0-ULP).
    for s in [
        prefixed.as_str(),
        "i\u{0301}",
        "j\u{0301}",
        "quiet i\u{0301} harbor",
        "[A]",
        ":-)",
        "a->b",
    ] {
        check(s, false);
    }

    // Cross-run ASCII boundary "A" | "(b)" triggers calt pre_context shift and matches HarfRust.
    let opts = || ShapeOptions {
        font_size: 14.0,
        language: None,
        features: &[],
        variations: &[],
    };
    let (mut analyzer, mut analysis) = (Analyzer::new(), Analysis::new());
    analyzer.analyze("A(b)", &AnalysisOptions::default(), &mut analysis);
    let (mut exp_b, mut act_b) = (ShapedText::new(), ShapedText::new());
    let b_items = || {
        [
            Item {
                char_end: 1,
                options: opts(),
            },
            Item {
                char_end: 4,
                options: opts(),
            },
        ]
    };
    reference.shape_text(
        "A(b)",
        &analysis,
        &[0, 1, 1, 1],
        b_items(),
        SingleFont(inter.clone()),
        &mut exp_b,
    );
    let boundary_hits_pre = warm.ascii_table_hits();
    warm.shape_text(
        "A(b)",
        &analysis,
        &[0, 1, 1, 1],
        b_items(),
        SingleFont(inter.clone()),
        &mut act_b,
    );
    assert_shaped_bit_identical(&exp_b, &act_b, "cross-run A|(b)");
    assert_eq!(
        warm.ascii_table_hits(),
        boundary_hits_pre + 1,
        "run 0 'A' hits AsciiShapeTable while run 1 '(b)' falls back on edge context"
    );

    // Opt-in FontSelector::select_ascii_run skips per-grapheme callbacks with bit-exact output.
    struct AsciiRunSelector {
        font: FontInstance,
        run_calls: usize,
        char_calls: usize,
    }
    impl FontSelector for &mut AsciiRunSelector {
        fn select_font(
            &mut self,
            _: &Segment,
            _: &ShapeOptions<'_>,
            _: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            self.char_calls += 1;
            Some(self.font.as_ref())
        }
        fn select_ascii_run(
            &mut self,
            _: &Segment,
            _: &ShapeOptions<'_>,
            styles: &[u16],
            _: u128,
        ) -> Option<FontInstanceRef<'_>> {
            self.run_calls += 1;
            let first = *styles.first()?;
            styles
                .iter()
                .all(|&s| s == first)
                .then_some(self.font.as_ref())
        }
    }
    analyzer.analyze(MICRO_PARAGRAPH, &AnalysisOptions::default(), &mut analysis);
    let mut fast_sel = AsciiRunSelector {
        font: inter.clone(),
        run_calls: 0,
        char_calls: 0,
    };
    let mut fast_shaped = ShapedText::new();
    let hits_pre = warm.ascii_table_hits();
    warm.shape_text(
        MICRO_PARAGRAPH,
        &analysis,
        &vec![0_u16; MICRO_PARAGRAPH.len()],
        [Item {
            char_end: MICRO_PARAGRAPH.len() as u32,
            options: opts(),
        }],
        &mut fast_sel,
        &mut fast_shaped,
    );
    assert_shaped_bit_identical(
        &shape_with_options(&mut reference, MICRO_PARAGRAPH, &inter, 14.0, &[]),
        &fast_shaped,
        "select_ascii_run",
    );
    assert_eq!(
        (fast_sel.run_calls, fast_sel.char_calls),
        (1, 0),
        "single ascii run callback"
    );
    assert_eq!(
        warm.ascii_table_hits(),
        hits_pre + 1,
        "select_ascii_run hits AsciiShapeTable"
    );
}
