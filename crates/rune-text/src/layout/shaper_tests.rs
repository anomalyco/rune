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
