//! Counting-allocator regression tests proving warmed shaper cache hits perform zero per-run
//! cache-key or normalized-coord heap allocations across mixed-script variable-font RTL,
//! plain ASCII, and segmented ASCII shaping (`#7874`).

#![forbid(unsafe_code)]

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

use std::fmt::Write as _;
use std::sync::Mutex;

use rune_text::engine::shaped::ShapedParagraphBuilder;
use rune_text::engine::spans::{SpanScratch, flatten_spans};
use rune_text::engine::{
    Analysis, AnalysisMode, Analyzer, BaseDirection, FamilyStack, Feature, LineBreakConfig,
    Shaper, SpanInput, Variation,
};
use rune_text::fonts::locale::FontWeight;
use rune_text::{FontBlob, FontCollection, GenericFamily, Language};

/// Serialize thread-allocation assertions across tests sharing the process-wide counting allocator.
static SERIAL: Mutex<()> = Mutex::new(());

const INTER_REG: &[u8] = include_bytes!("../../rune-text-fonts/assets/Inter-Regular.ttf");
const INTER_VAR: &[u8] = include_bytes!("../../../themes/opencode/assets/fonts/InterVariable.ttf");

const CLEAN_GAP: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift \
    under a steady coastal breeze. Pebble willow ember tide along the breakwater ";

fn clear_builder(b: &mut ShapedParagraphBuilder, text_len: usize) {
    b.text_len = text_len as u32;
    b.runs.clear();
    b.run_style_indices.clear();
    b.clusters.clear();
    b.glyphs.clear();
    b.faces.clear();
    b.font_metrics.clear();
    b.normalized_coords.clear();
    b.span_metrics.clear();
    b.span_flags.clear();
    b.style_span_ids.clear();
    b.cluster_style_indices.clear();
    b.has_multi_span_cluster = false;
    b.ligature_advances.clear();
    b.large_cluster_byte_lens.clear();
    b.large_cluster_glyph_lens.clear();
    b.large_run_coords.clear();
    b.para_base_levels.clear();
    b.l1_resettable_clusters.clear();
    b.isolate_events.clear();
}

#[test]
fn mixed_script_variable_font_rtl_hit_performs_zero_per_run_allocations() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_VAR), None);
    let inter = col.family_id("Inter").expect("InterVariable registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);

    let feats = [Feature::new(*b"kern", 1), Feature::new(*b"ss01", 1)];
    let vars = [Variation::new(*b"opsz", 18.0)];
    let mut span = SpanInput::plain(FamilyStack::from_slice(&[inter]), 16.0);
    span.weight = FontWeight::new(650.0);
    // `<= 8` bytes stays inline in `harfrust::Language`'s `SmallVec<[u8; 8]>`.
    span.locale = Some(Language::parse("en-US").expect("valid locale"));
    span.features = &feats;
    span.variations = &vars;
    span.letter_spacing = 0.5;

    // Each repetition produces 5 itemized runs (Latn/Cyrl/Grek LTR + Hebr/Arab RTL).
    // Both 4x (~20 runs) and 6x (~30 runs) sit inside the same `Vec<ItemizedSegment>` geometric
    // capacity bucket (`17..=32`), so any per-run cache-key or `coords` allocation surfaces
    // immediately as `allocs_high > allocs_low`.
    let unit = "Hello Привет Γειά שלום مرحبا ";
    let low_text = unit.repeat(4);
    let high_text = unit.repeat(6);

    let mut analyzer = Analyzer::new();
    let mut low_analysis = Analysis::default();
    let mut high_analysis = Analysis::default();
    analyzer.analyze(
        &low_text, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[],
        &mut low_analysis,
    );
    analyzer.analyze(
        &high_text, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[],
        &mut high_analysis,
    );

    let mut low_scratch = SpanScratch::default();
    let mut high_scratch = SpanScratch::default();
    let low_flat = flatten_spans(&low_text, &span, &[], &mut low_scratch);
    let high_flat = flatten_spans(&high_text, &span, &[], &mut high_scratch);

    let mut shaper = Shaper::new();
    let mut builder = ShapedParagraphBuilder::new(high_text.len() as u32, high_analysis.paragraph_level(), true);

    // Warm all shaper caches (including the 128-glyph-per-plan lazy GPOS pair LUT gate across
    // every script; 6 × 6 × 5 = 180 glyphs >= 128), scratch buffers, and builder Vec capacities.
    for _ in 0..6 {
        clear_builder(&mut builder, high_text.len());
        shaper.shape_into(&high_text, &high_analysis, &high_flat, &[], &col, &mut builder);
    }
    let high_runs = builder.runs.len();
    assert!((17..=32).contains(&high_runs), "expected 17..=32 runs for high_text, got {high_runs}");
    assert!(
        !builder.normalized_coords.is_empty(),
        "InterVariable must emit non-empty normalized_coords"
    );
    assert!(builder.runs.iter().any(|r| r.bidi_level.is_rtl()), "expected RTL runs");
    assert!(builder.runs.iter().any(|r| r.bidi_level.is_ltr()), "expected LTR runs");

    clear_builder(&mut builder, low_text.len());
    shaper.shape_into(&low_text, &low_analysis, &low_flat, &[], &col, &mut builder);
    let low_runs = builder.runs.len();
    assert!((17..=32).contains(&low_runs), "expected 17..=32 runs for low_text, got {low_runs}");
    assert!(
        high_runs >= low_runs + 8,
        "expected >= 8 extra runs in high_text ({high_runs} vs {low_runs})"
    );

    let retained_before = shaper.retained_bytes();

    clear_builder(&mut builder, low_text.len());
    let before_low = procwatch::alloc::thread_allocations();
    shaper.shape_into(&low_text, &low_analysis, &low_flat, &[], &col, &mut builder);
    let allocs_low = procwatch::alloc::thread_allocations() - before_low;

    clear_builder(&mut builder, high_text.len());
    let before_high = procwatch::alloc::thread_allocations();
    shaper.shape_into(&high_text, &high_analysis, &high_flat, &[], &col, &mut builder);
    let allocs_high = procwatch::alloc::thread_allocations() - before_high;

    assert_eq!(shaper.retained_bytes(), retained_before, "warmed hits must not grow shaper caches");
    assert_eq!(
        allocs_high,
        allocs_low,
        "adding {} warmed mixed-script/variable-font/RTL runs must perform 0 per-run allocations \
         (low={allocs_low}, high={allocs_high})",
        high_runs - low_runs
    );
    assert!(
        allocs_high <= 5,
        "expected only O(log R) itemize_segments Vec growth (<= 5 allocs) for {high_runs} runs, \
         got {allocs_high}"
    );
}

#[test]
fn plain_ascii_and_segmented_ascii_hits_perform_zero_cache_key_allocations() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_REG), None);
    let inter = col.family_id("Inter").expect("Inter registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);

    let kern_off = [Feature::new(*b"kern", 0)];
    let wght_var = [Variation::new(*b"wght", 600.0)];
    let mut span = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    span.features = &kern_off;
    span.variations = &wght_var;

    let mut analyzer = Analyzer::new();
    let mut shaper = Shaper::new();

    // 1. Plain ASCII hit: warm AsciiShapeTable to Ready, then assert <= 1 alloc (itemize Vec only).
    let mut plain_analysis = Analysis::default();
    analyzer.analyze(
        CLEAN_GAP, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[],
        &mut plain_analysis,
    );
    let mut plain_scratch = SpanScratch::default();
    let plain_flat = flatten_spans(CLEAN_GAP, &span, &[], &mut plain_scratch);
    let mut builder = ShapedParagraphBuilder::new(CLEAN_GAP.len() as u32, plain_analysis.paragraph_level(), true);
    for _ in 0..5 {
        clear_builder(&mut builder, CLEAN_GAP.len());
        shaper.shape_into(CLEAN_GAP, &plain_analysis, &plain_flat, &[], &col, &mut builder);
    }

    let hits_before = shaper.ascii_hits;
    clear_builder(&mut builder, CLEAN_GAP.len());
    let before_plain = procwatch::alloc::thread_allocations();
    shaper.shape_into(CLEAN_GAP, &plain_analysis, &plain_flat, &[], &col, &mut builder);
    let allocs_plain = procwatch::alloc::thread_allocations() - before_plain;

    assert_eq!(shaper.ascii_hits - hits_before, 1, "expected plain ASCII fast-path hit");
    assert!(
        allocs_plain <= 1,
        "warmed plain ASCII hit must allocate at most 1 itemize Vec (0 key allocs), got {allocs_plain}"
    );

    // 2. Segmented ASCII reuse hit: 4 dirty spans stay inline in SegmentPlan (<= 8).
    let mut seg_a = String::new();
    for i in 0..4 {
        write!(&mut seg_a, "[{i:06}] {CLEAN_GAP}").expect("write to String");
    }
    let mut seg_b = seg_a.clone();
    let edit_pos = seg_b.find("[000002] ").expect("mid tag") + 9 + 90;
    seg_b.insert_str(edit_pos, "steady ");

    let mut seg_a_analysis = Analysis::default();
    let mut seg_b_analysis = Analysis::default();
    analyzer.analyze(
        &seg_a, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[],
        &mut seg_a_analysis,
    );
    analyzer.analyze(
        &seg_b, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[],
        &mut seg_b_analysis,
    );
    let mut seg_a_scratch = SpanScratch::default();
    let mut seg_b_scratch = SpanScratch::default();
    let seg_a_flat = flatten_spans(&seg_a, &span, &[], &mut seg_a_scratch);
    let seg_b_flat = flatten_spans(&seg_b, &span, &[], &mut seg_b_scratch);

    // Prime segmented scratch on `seg_b` (longer text) so builder capacities cover both.
    clear_builder(&mut builder, seg_b.len());
    shaper.shape_into(&seg_b, &seg_b_analysis, &seg_b_flat, &[], &col, &mut builder);

    let calls_before = shaper.ascii_segmented_harf_calls();
    let reused_before = shaper.ascii_segmented_reused_spans();
    let seg_hits_before = shaper.ascii_hits;

    clear_builder(&mut builder, seg_a.len());
    let before_seg = procwatch::alloc::thread_allocations();
    shaper.shape_into(&seg_a, &seg_a_analysis, &seg_a_flat, &[], &col, &mut builder);
    let allocs_seg = procwatch::alloc::thread_allocations() - before_seg;

    assert_eq!(shaper.ascii_hits - seg_hits_before, 1, "expected segmented ASCII hit");
    assert_eq!(shaper.ascii_segmented_harf_calls() - calls_before, 0, "expected 0 HarfRust calls");
    assert_eq!(shaper.ascii_segmented_reused_spans() - reused_before, 4, "expected 4 reused spans");
    assert!(
        allocs_seg <= 1,
        "warmed segmented ASCII reuse hit must allocate at most 1 itemize Vec (0 key allocs), \
         got {allocs_seg}"
    );
}