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
    assert_eq!(size_of::<super::cache::Entry<std::rc::Rc<crate::Layout<crate::Ink>>>>(), 32);

    let font = inter_font();
    let mut shaper = Shaper::default();

    for text in ["abcde 12345 fghij", "α β γ δ ε ζ η θ"] {
        let char_count = text.chars().count();
        let shaped = shape_with_shaper(&mut shaper, text, &font);
        assert_eq!(shaped.characters().len(), char_count, "character count for {text:?}");
        assert_eq!(shaped.characters_capacity(), char_count, "exact character capacity for {text:?}");
        assert_eq!(
            shaped.shaped_clusters_capacity(),
            char_count,
            "exact cluster capacity for {text:?}",
        );
        assert!(shaped.glyphs().is_empty(), "single-glyph zero-offset runs inline glyphs for {text:?}");
        assert_eq!(shaped.glyphs_capacity(), 0, "glyphs vec stays unallocated for {text:?}");
        assert_eq!(shaped.runs().len(), 1);
        assert_eq!(shaped.runs_capacity(), 1, "1-run text avoids RawVec 4-slot over-allocation");
        assert_eq!(shaped.fonts().len(), 1);
        assert_eq!(shaped.fonts_capacity(), 1, "1-font text avoids RawVec 4-slot over-allocation");
    }

    // A multi-glyph combining-mark cluster still allocates `glyphs` on demand.
    let multi = shape_with_shaper(&mut shaper, "a\u{0301}\u{0302}\u{0303}", &font);
    assert_eq!(multi.characters().len(), 4);
    assert_eq!(multi.characters_capacity(), 4);
    assert!(!multi.glyphs().is_empty(), "multi-glyph cluster pushes out-of-line glyphs");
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
    assert_eq!(super::shaper_gauge::SHAPER_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let font = inter_font();
    let mut shaper = Shaper::default();
    assert_eq!(shaper.retained_bytes(), 0, "fresh shaper retains zero bytes");

    let _ = shape_with_shaper(&mut shaper, "Shaper retained bytes probe", &font);
    let retained = shaper.retained_bytes();
    assert!(retained > 0, "shaper caches retain bytes after shaping");
    assert!(Shaper::total_retained_bytes() >= retained);
    drop(shaper);

    // Populate thread-local FontMetrics memo, shape through TextSystem, and verify rest()
    // resets the shaper gauge and clears the thread-local FontMetrics memo.
    let _ = FontMetrics::from_font_instance(&font, 14.0, &[]);
    assert!(FontMetrics::memo_len() > 0, "FontMetrics::from_font_instance populates memo");

    let mut text = TextSystem::default();
    let _ = text.layout_rich("Shaper gauge lifecycle check", &[], TextStyle::new(14.0, 400.0), 1.0, None);
    text.end_commit();
    if procwatch::gauges_enabled() {
        assert!(super::shaper_gauge::SHAPER_GAUGE.get() > 0, "rune.text.shaper reports live shaper bytes");
    }

    text.rest();
    assert_eq!(FontMetrics::memo_len(), 0, "TextSystem::rest clears parley_engine thread memo");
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
    let style = TextStyle { features: "'tnum' 1", ..TextStyle::new(14.0, 400.0) };
    let _ = text.layout_rich("0123456789", &[], style, 1.0, None);
    assert_eq!(text.feature_cache.len(), 1);
    text.trim_unused();
    assert_eq!(text.feature_cache.len(), 1, "soft trim keeps feature cache warm");
    text.rest();
    assert_eq!(text.feature_cache.len(), 0, "idle rest clears feature cache");
}
#[test]
fn feature_cache_stops_at_first_malformed_css_error_and_caps_oversized_entries() {
    let mut cache = super::span::FeatureCache::default();

    // Match Parley's `FontFeatures::Source` stop-at-first-error boundary: an out-of-range value
    // halts parsing instead of skipping ahead to subsequent valid tags.
    let err_first = cache.resolve("'liga' 65536, 'tnum' 1", &[]);
    assert!(err_first.features().is_empty(), "malformed first entry must stop before tnum");

    let err_mid = cache.resolve("'ss01' 1, 'liga' 65536, 'tnum' 1", &[]);
    assert_eq!(err_mid.features().len(), 1);
    assert_eq!(err_mid.features()[0].tag, parley::setting::Tag::new(b"ss01"));

    // Oversized feature lists (>16 features) still resolve accurately without entering the cache.
    let len_before = cache.len();
    let bytes_before = cache.bytes();
    let huge = "'ss01' 1, 'ss02' 1, 'ss03' 1, 'ss04' 1, 'ss05' 1, 'ss06' 1, 'ss07' 1, 'ss08' 1, \
                'ss09' 1, 'ss10' 1, 'ss11' 1, 'ss12' 1, 'ss13' 1, 'ss14' 1, 'ss15' 1, 'ss16' 1, 'ss17' 1";
    let resolved = cache.resolve(huge, &[]);
    assert_eq!(resolved.features().len(), 17);
    assert_eq!(cache.len(), len_before, "oversized feature list must bypass cache");
    assert_eq!(cache.bytes(), bytes_before);

    cache.clear();
    assert_eq!((cache.len(), cache.bytes()), (0, 0));
}

#[test]
fn shape_scratch_reuses_buffers_skips_plain_rebreak_and_drops_to_zero_on_trim_and_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    assert!(!text.family_stacks.has_shape_scratch(), "fresh TextSystem starts with 0 B shape scratch");
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);

    // First cold shape with non-ASCII punctuation, emoji, zero-width control, spans, and no-wrap
    // populates and retains the boxed ShapeScratch.
    let rich_a = "Streaming\u{200B} token\u{2019}s \u{1F525} with bold and mono";
    let spans_a = [
        crate::Span { start: 0, end: 9, weight: Some(700.0), ..Default::default() },
        crate::Span { start: rich_a.find("mono").unwrap() as u32, end: rich_a.len() as u32, mono: true, ..Default::default() },
    ];
    let input_a = crate::TextInput {
        no_wrap_ranges: &[(0, 9)],
        ..crate::TextInput::plain(rich_a, &spans_a, style)
    };
    let _ = text.layout_input(&input_a, 1.0, Some(240.0), parley::Alignment::Start, crate::Keep::Cached);
    assert!(text.family_stacks.has_shape_scratch());
    let ptr_first = text.family_stacks.shape_scratch_ptr().expect("scratch allocated on cold shape");
    assert!(text.family_stacks.shape_scratch_total_capacity() > 0);
    assert_eq!(text.family_stacks.scratch_reuses, 0);

    // Subsequent cold shapes reuse the exact same boxed ShapeScratch allocation.
    let rich_b = "Next\u{200B} update \u{2014} 1\u{FE0F}\u{20E3} and more text";
    let spans_b = [crate::Span { start: 0, end: 4, italic: true, ..Default::default() }];
    let input_b = crate::TextInput {
        no_wrap_ranges: &[(0, 4)],
        ..crate::TextInput::plain(rich_b, &spans_b, style)
    };
    let _ = text.layout_input(&input_b, 1.0, Some(240.0), parley::Alignment::Start, crate::Keep::Cached);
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
    let _ = text.layout_rich("Fresh text \u{2014} \u{1F525} after trim", &[], style, 1.0, None);
    assert!(text.family_stacks.has_shape_scratch());
    assert!(text.family_stacks.shape_scratch_total_capacity() > 0);
    text.end_commit();
    text.rest();
    assert!(!text.family_stacks.has_shape_scratch(), "rest() must drop boxed ShapeScratch to 0 B");
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);

    // Keep::Secret uses a throwaway scratch box and never populates or reuses cached ShapeScratch.
    let secret_input = crate::TextInput::plain("Secret\u{200B} \u{1F525} passphrase", &[], style);
    let _ = text.layout_input(&secret_input, 1.0, Some(200.0), parley::Alignment::Start, crate::Keep::Secret);
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "Keep::Secret must not populate retained ShapeScratch"
    );

    // Shaping still works identically after rest(), Keep::Secret does not increment scratch_reuses
    // when scratch is already retained, and release_hidden() drops scratch back to 0 B.
    let rebuilt = text.layout_rich("Post-rest \u{1F525} layout check", &[], style, 1.0, Some(200.0));
    assert_eq!(rebuilt.lines().count(), 1);
    assert!(text.family_stacks.has_shape_scratch());
    let reuses_before_secret = text.family_stacks.scratch_reuses;
    let ptr_before_secret = text.family_stacks.shape_scratch_ptr();
    let _ = text.layout_input(&secret_input, 1.0, Some(200.0), parley::Alignment::Start, crate::Keep::Secret);
    assert_eq!(text.family_stacks.scratch_reuses, reuses_before_secret);
    assert_eq!(text.family_stacks.shape_scratch_ptr(), ptr_before_secret);

    text.release_hidden();
    assert!(
        !text.family_stacks.has_shape_scratch(),
        "release_hidden() must drop boxed ShapeScratch to 0 B"
    );
    assert_eq!(text.family_stacks.shape_scratch_total_capacity(), 0);
}
