//! Exact-capacity pre-sizing and heap-accounting tests for fresh vs. recycled
//! [`ShapedParagraph`] and [`BrokenParagraph`] allocations.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::sync::Arc;

use crate::engine::breaker::{GlyphSliceRecord, LineExtra, LineRecord, VisualItem};
use crate::engine::{
    AnalysisMode, BaseDirection, BreakParams, BrokenParagraph, EngineScratch, FamilyStack,
    InlineBox, LineBreakConfig, LineConstraint, SpanInput,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{FontWeight, GenericFamily};

use super::{ShapedParagraph, ShapedRare, vec_heap_bytes};

const INTER_REG: &[u8] = include_bytes!("../../../rune-text-fonts/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
const IBM_MONO: &[u8] = include_bytes!("../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

fn make_collection() -> (FontCollection, FamilyId, FamilyId) {
    let mut col = FontCollection::new();
    for bytes in [INTER_REG, INTER_SEMI, IBM_MONO] {
        col.register_fonts(FontBlob::from_static(bytes), None);
    }
    let inter = col.family_id("Inter").expect("Inter registered");
    let mono = col
        .family_id("IBM Plex Mono")
        .expect("IBM Plex Mono registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    col.set_generic_families(GenericFamily::Monospace, [mono]);
    (col, inter, mono)
}

fn push_span<'a>(
    text: &mut String,
    overrides: &mut Vec<SpanInput<'a>>,
    segment: &str,
    mut style: SpanInput<'a>,
) {
    let start = text.len();
    text.push_str(segment);
    style.range = start..text.len();
    overrides.push(style);
}

fn shape_fresh(
    scratch: &mut EngineScratch,
    col: &FontCollection,
    text: &str,
    default_span: &SpanInput<'_>,
    overrides: &[SpanInput<'_>],
    inline_boxes: &[InlineBox],
) -> Arc<ShapedParagraph> {
    scratch.shape_paragraph(
        text,
        default_span,
        overrides,
        inline_boxes,
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        col,
    )
}

fn build_multi_run_prose<'a>(
    inter: FamilyId,
    mono: FamilyId,
) -> (String, SpanInput<'a>, Vec<SpanInput<'a>>) {
    let plain = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut bold = plain.clone();
    bold.weight = FontWeight::new(600.0);
    let mut pad = plain.clone();
    pad.letter_spacing = 0.5;
    let code = SpanInput::plain(FamilyStack::from_slice(&[mono]), 12.6);

    let mut text = String::new();
    let mut overrides = Vec::new();
    text.push_str("Paragraph 100 describes the ");
    push_span(&mut text, &mut overrides, "key invariants", bold);
    text.push_str(" for ");
    for chip in ["reserve_exact", "LineSink::commit", "ShapedParagraph"] {
        push_span(&mut text, &mut overrides, "\u{202f}\u{202f}", pad.clone());
        text.push('\u{2066}');
        push_span(&mut text, &mut overrides, chip, code.clone());
        text.push('\u{2069}');
        push_span(&mut text, &mut overrides, "\u{202f}\u{202f}", pad.clone());
        text.push_str(" and steady ");
    }
    (text, plain, overrides)
}

fn expected_shaped_heap_bytes(s: &ShapedParagraph) -> usize {
    let rare_bytes = s.rare.as_deref().map_or(0, |r| {
        size_of::<ShapedRare>()
            + vec_heap_bytes(&r.cluster_style_indices)
            + vec_heap_bytes(&r.ligature_advances)
            + vec_heap_bytes(&r.large_cluster_byte_lens)
            + vec_heap_bytes(&r.large_cluster_glyph_lens)
            + vec_heap_bytes(&r.large_run_coords)
            + vec_heap_bytes(&r.l1_resettable_clusters)
    });
    size_of::<ShapedParagraph>()
        + vec_heap_bytes(&s.runs)
        + vec_heap_bytes(&s.clusters)
        + vec_heap_bytes(&s.glyphs)
        + vec_heap_bytes(&s.faces)
        + vec_heap_bytes(&s.font_metrics)
        + vec_heap_bytes(&s.normalized_coords)
        + vec_heap_bytes(&s.span_metrics)
        + vec_heap_bytes(&s.span_flags)
        + vec_heap_bytes(&s.style_span_ids)
        + vec_heap_bytes(&s.run_style_indices)
        + vec_heap_bytes(&s.para_base_levels)
        + vec_heap_bytes(&s.isolate_events)
        + vec_heap_bytes(&s.inline_boxes)
        + vec_heap_bytes(&s.logical_items)
        + rare_bytes
}

fn expected_broken_heap_bytes(b: &BrokenParagraph) -> usize {
    size_of::<BrokenParagraph>()
        + b.lines.capacity() * size_of::<LineRecord>()
        + b.line_byte_ranges.capacity() * size_of::<(u32, u32)>()
        + b.items.capacity() * size_of::<VisualItem>()
        + b.glyph_slices.capacity() * size_of::<GlyphSliceRecord>()
        + b.line_extras.capacity() * size_of::<LineExtra>()
        + b.large_line_item_lens.capacity() * size_of::<(u32, u32)>()
        + b.inline_glyphs.borrow().heap_bytes()
}

#[test]
fn fresh_multi_run_shaped_paragraph_presizes_and_recycled_keeps_headroom() {
    let (col, inter, mono) = make_collection();
    let mut scratch = EngineScratch::new();
    let (text, plain, overrides) = build_multi_run_prose(inter, mono);

    // 1. Fresh multi-run paragraph (bold + inline-code isolates): exact capacity, zero doubling.
    let multi = shape_fresh(&mut scratch, &col, &text, &plain, &overrides, &[]);
    assert_eq!(multi.clusters.len(), text.chars().count());
    assert_eq!(multi.clusters.capacity(), multi.clusters.len());
    assert!(
        multi.runs.len() >= 10,
        "expected >= 10 runs, got {}",
        multi.runs.len()
    );
    assert_eq!(multi.runs.capacity(), multi.runs.len());
    assert_eq!(
        multi.run_style_indices.capacity(),
        multi.run_style_indices.len()
    );
    assert_eq!(multi.logical_items.capacity(), multi.logical_items.len());
    assert_eq!(multi.inline_boxes.capacity(), 0);
    assert!(multi.cluster_style_indices().is_empty());
    assert_eq!(
        multi
            .rare
            .as_deref()
            .map_or(0, |r| r.cluster_style_indices.capacity()),
        0,
    );
    assert_eq!(multi.heap_bytes(), expected_shaped_heap_bytes(&multi));

    // 2. Fresh single-style ASCII paragraph: faces/font_metrics/runs/logical_items all cap == 1.
    let plain_text = "Plain single-run paragraph of 48 characters here";
    let single = shape_fresh(&mut scratch, &col, plain_text, &plain, &[], &[]);
    assert_eq!(single.clusters.len(), plain_text.len());
    assert_eq!(single.clusters.capacity(), plain_text.len());
    assert_eq!((single.runs.len(), single.runs.capacity()), (1, 1));
    assert_eq!(
        (
            single.run_style_indices.len(),
            single.run_style_indices.capacity()
        ),
        (1, 1)
    );
    assert_eq!(
        (single.logical_items.len(), single.logical_items.capacity()),
        (1, 1)
    );
    assert_eq!((single.faces.len(), single.faces.capacity()), (1, 1));
    assert_eq!(
        (single.font_metrics.len(), single.font_metrics.capacity()),
        (1, 1)
    );
    assert!(single.rare.is_none());
    assert_eq!(single.heap_bytes(), expected_shaped_heap_bytes(&single));

    // 3. Multi-span run differing only by span_id keeps cluster_style_indices exact-sized.
    let link_text = "Read the highlighted guide section carefully today";
    let mut link = plain.clone();
    link.span_id = 7;
    link.range = 9..26;
    let multi_span = shape_fresh(&mut scratch, &col, link_text, &plain, &[link.clone()], &[]);
    assert_eq!(multi_span.runs.len(), 1);
    assert!(multi_span.runs[0].has_multi_span());
    let rare = multi_span
        .rare
        .as_deref()
        .expect("multi-span run populates rare table");
    assert_eq!(rare.cluster_style_indices.len(), link_text.len());
    assert_eq!(rare.cluster_style_indices.capacity(), link_text.len());
    assert_eq!(multi_span.clusters.capacity(), link_text.len());
    assert_eq!(
        multi_span.heap_bytes(),
        expected_shaped_heap_bytes(&multi_span)
    );

    // 4. Mid-run isolate bidi transitions overrun est_runs=1 and are trimmed to exact len.
    let iso_text = "alpha \u{2066}beta\u{2069} gamma \u{2066}delta\u{2069} epsilon";
    let iso = shape_fresh(&mut scratch, &col, iso_text, &plain, &[], &[]);
    assert!(
        iso.runs.len() >= 3,
        "expected isolate bidi splits, got {}",
        iso.runs.len()
    );
    assert_eq!(iso.runs.capacity(), iso.runs.len());
    assert_eq!(
        iso.run_style_indices.capacity(),
        iso.run_style_indices.len()
    );
    assert_eq!(iso.clusters.capacity(), iso_text.chars().count());

    // 5. CRLF collapses to fewer clusters than scalars without reallocation or over-doubling.
    let crlf_text = "line1\r\nline2";
    let crlf = shape_fresh(&mut scratch, &col, crlf_text, &plain, &[], &[]);
    assert_eq!(crlf.clusters.len(), 11);
    assert_eq!(crlf.clusters.capacity(), crlf_text.chars().count());

    // 6. Empty paragraph stays zero-capacity across stage-1 text arrays.
    let empty = shape_fresh(&mut scratch, &col, "", &plain, &[], &[]);
    assert_eq!(empty.clusters.capacity(), 0);
    assert_eq!(empty.runs.capacity(), 0);
    assert_eq!(empty.run_style_indices.capacity(), 0);
    assert_eq!(empty.faces.capacity(), 0);
    assert_eq!(empty.font_metrics.capacity(), 0);
    assert_eq!(empty.logical_items.capacity(), 0);
    assert_eq!(empty.inline_boxes.capacity(), 0);
    assert!(empty.rare.is_none());
    assert_eq!(empty.heap_bytes(), expected_shaped_heap_bytes(&empty));

    // 7. Inline boxes reserve exact capacity on fresh paragraphs.
    let boxes = [
        InlineBox::new(1, 10, 16.0, 12.0),
        InlineBox::new(2, 14, 16.0, 12.0),
    ];
    let with_boxes = shape_fresh(&mut scratch, &col, &text, &plain, &overrides, &boxes);
    assert_eq!(
        (
            with_boxes.inline_boxes.len(),
            with_boxes.inline_boxes.capacity()
        ),
        (2, 2)
    );
    assert_eq!(with_boxes.logical_items.len(), with_boxes.runs.len() + 2);
    assert_eq!(
        with_boxes.logical_items.capacity(),
        with_boxes.logical_items.len()
    );
    assert_eq!(with_boxes.runs.capacity(), with_boxes.runs.len());
    assert_eq!(
        with_boxes.heap_bytes(),
        expected_shaped_heap_bytes(&with_boxes)
    );

    // 8. Recycled unique Arc retains all prior larger capacities (including boxes & logical_items).
    let big_ptr = Arc::as_ptr(&with_boxes);
    let big_clusters_cap = with_boxes.clusters.capacity();
    let big_runs_cap = with_boxes.runs.capacity();
    let big_run_styles_cap = with_boxes.run_style_indices.capacity();
    let big_logical_cap = with_boxes.logical_items.capacity();
    let big_boxes_cap = with_boxes.inline_boxes.capacity();
    let reused = scratch.shape_paragraph_with_recycled(
        "hi",
        &plain,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
        Some(with_boxes),
    );
    assert_eq!(Arc::as_ptr(&reused), big_ptr);
    assert_eq!(reused.clusters.capacity(), big_clusters_cap);
    assert_eq!(reused.runs.capacity(), big_runs_cap);
    assert_eq!(reused.run_style_indices.capacity(), big_run_styles_cap);
    assert_eq!(reused.logical_items.capacity(), big_logical_cap);
    assert_eq!(reused.inline_boxes.capacity(), big_boxes_cap);
    assert_eq!(reused.heap_bytes(), expected_shaped_heap_bytes(&reused));

    // 9. Recycled multi-span Arc keeps cluster_style_indices headroom on shorter multi-span text.
    let big_csi_cap = multi_span
        .rare
        .as_deref()
        .unwrap()
        .cluster_style_indices
        .capacity();
    link.range = 4..7;
    let reused_multi = scratch.shape_paragraph_with_recycled(
        "See top now",
        &plain,
        &[link],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
        Some(multi_span),
    );
    assert_eq!(
        reused_multi
            .rare
            .as_deref()
            .unwrap()
            .cluster_style_indices
            .capacity(),
        big_csi_cap,
    );
    assert_eq!(
        reused_multi.heap_bytes(),
        expected_shaped_heap_bytes(&reused_multi)
    );

    // 10. Shared (non-unique) recycled Arc falls back to exact-sized fresh allocation.
    let shared_fallback = scratch.shape_paragraph_with_recycled(
        "hi",
        &plain,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
        Some(Arc::clone(&reused)),
    );
    assert!(!Arc::ptr_eq(&shared_fallback, &reused));
    assert_eq!(shared_fallback.clusters.capacity(), 2);
    assert_eq!(shared_fallback.runs.capacity(), 1);
    assert_eq!(shared_fallback.logical_items.capacity(), 1);
    assert_eq!(shared_fallback.inline_boxes.capacity(), 0);
}

#[test]
fn fresh_broken_paragraph_presizes_keeps_extras_lazy_and_tracks_heap_bytes() {
    let (col, inter, mono) = make_collection();
    let mut scratch = EngineScratch::new();
    let plain = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let unbounded = BreakParams::default();

    // 1. Empty shaped paragraph: 1 exact line record, zero-capacity item/slice/extra vecs.
    let empty_bp = scratch.break_paragraph(ShapedParagraph::empty(), &unbounded);
    assert_eq!((empty_bp.lines.len(), empty_bp.lines.capacity()), (1, 1));
    assert_eq!(
        (
            empty_bp.line_byte_ranges.len(),
            empty_bp.line_byte_ranges.capacity()
        ),
        (1, 1)
    );
    assert_eq!(empty_bp.items.capacity(), 0);
    assert_eq!(empty_bp.glyph_slices.capacity(), 0);
    assert_eq!(empty_bp.line_extras.capacity(), 0);
    assert_eq!(empty_bp.heap_bytes(), expected_broken_heap_bytes(&empty_bp));

    // 2. Single-word 1-line paragraph with no leading/indent/spaces: lazy line_extras stays 0.
    let word = shape_fresh(&mut scratch, &col, "Status", &plain, &[], &[]);
    let word_bp = scratch.break_paragraph(Arc::clone(&word), &unbounded);
    assert_eq!((word_bp.lines.len(), word_bp.lines.capacity()), (1, 1));
    assert_eq!(
        (
            word_bp.line_byte_ranges.len(),
            word_bp.line_byte_ranges.capacity()
        ),
        (1, 1)
    );
    assert_eq!((word_bp.items.len(), word_bp.items.capacity()), (1, 1));
    assert_eq!(
        (word_bp.glyph_slices.len(), word_bp.glyph_slices.capacity()),
        (1, 1)
    );
    assert!(word_bp.line_extras.is_empty());
    assert_eq!(word_bp.line_extras.capacity(), 0);
    assert_eq!(word_bp.heap_bytes(), expected_broken_heap_bytes(&word_bp));

    // 3. Single-line paragraph with an interior space allocates line_extras cap == 1 (not 4).
    let two_words = shape_fresh(&mut scratch, &col, "Hello world", &plain, &[], &[]);
    let space_bp = scratch.break_paragraph(two_words, &unbounded);
    assert_eq!((space_bp.lines.len(), space_bp.lines.capacity()), (1, 1));
    assert_eq!(
        (space_bp.line_extras.len(), space_bp.line_extras.capacity()),
        (1, 1)
    );
    assert_eq!(space_bp.heap_bytes(), expected_broken_heap_bytes(&space_bp));

    // 4. Multi-run single-line paragraph reserves exact items and glyph_slices (no doubling).
    let (prose_text, _, overrides) = build_multi_run_prose(inter, mono);
    let prose = shape_fresh(&mut scratch, &col, &prose_text, &plain, &overrides, &[]);
    let prose_bp = scratch.break_paragraph(Arc::clone(&prose), &unbounded);
    assert_eq!((prose_bp.lines.len(), prose_bp.lines.capacity()), (1, 1));
    assert_eq!(prose_bp.items.len(), prose.logical_items.len());
    assert_eq!(prose_bp.items.capacity(), prose_bp.items.len());
    assert_eq!(prose_bp.glyph_slices.len(), prose.runs.len());
    assert_eq!(
        prose_bp.glyph_slices.capacity(),
        prose_bp.glyph_slices.len()
    );
    assert_eq!(
        (prose_bp.line_extras.len(), prose_bp.line_extras.capacity()),
        (1, 1)
    );
    assert_eq!(prose_bp.heap_bytes(), expected_broken_heap_bytes(&prose_bp));

    // 5. Late need_extra sizes only for remaining uncommitted line slots, not prior lines.
    let four_lines = shape_fresh(
        &mut scratch,
        &col,
        "alpha\nbeta\ngamma\ndelta",
        &plain,
        &[],
        &[],
    );
    let mut late_bp = BrokenParagraph::empty();
    scratch.rebreak_into_with(&mut late_bp, four_lines, &unbounded, |para_idx, _| {
        LineConstraint {
            indent: if para_idx == 3 { 4.0 } else { 0.0 },
            ..LineConstraint::default()
        }
    });
    assert_eq!(late_bp.lines.len(), 4);
    assert_eq!(late_bp.line_extras.len(), 1);
    assert_eq!(
        late_bp.line_extras.capacity(),
        late_bp.lines.capacity().saturating_sub(3).max(1)
    );
    assert_eq!(late_bp.heap_bytes(), expected_broken_heap_bytes(&late_bp));

    // 6. Edge max_width values never panic; infinite width collapses to est_lines == 1.
    for edge in [0.0_f32, -10.0, f32::NAN, f32::INFINITY] {
        let params = BreakParams {
            max_width: Some(edge),
            ..BreakParams::default()
        };
        let bp = scratch.break_paragraph(Arc::clone(&prose), &params);
        if edge.is_infinite() {
            assert_eq!((bp.lines.len(), bp.lines.capacity()), (1, 1));
        } else {
            assert!(!bp.lines.is_empty());
        }
        assert_eq!(bp.heap_bytes(), expected_broken_heap_bytes(&bp));
    }

    // 7. Recycled BrokenParagraph keeps prior larger capacities across rebreak_into.
    let mut reused = BrokenParagraph::empty();
    let narrow = BreakParams {
        max_width: Some(120.0),
        ..BreakParams::default()
    };
    scratch.rebreak_into(&mut reused, Arc::clone(&prose), &narrow);
    assert!(reused.lines.len() >= 3);
    assert!(!reused.line_extras.is_empty());
    let caps = (
        reused.lines.capacity(),
        reused.line_byte_ranges.capacity(),
        reused.items.capacity(),
        reused.glyph_slices.capacity(),
        reused.line_extras.capacity(),
    );
    assert_eq!(reused.heap_bytes(), expected_broken_heap_bytes(&reused));

    scratch.rebreak_into(&mut reused, word, &unbounded);
    assert_eq!(reused.lines.len(), 1);
    assert_eq!(
        (
            reused.lines.capacity(),
            reused.line_byte_ranges.capacity(),
            reused.items.capacity(),
            reused.glyph_slices.capacity(),
            reused.line_extras.capacity(),
        ),
        caps,
    );
    assert_eq!(reused.heap_bytes(), expected_broken_heap_bytes(&reused));

    // 8. Shaper retained_bytes stays accounted for and returns to 0 after clear_caches.
    let retained = scratch.shaper.retained_bytes();
    assert!(retained > 0);
    assert!(super::super::shaper::total_retained_bytes() >= retained);
    scratch.clear_caches();
    assert_eq!(scratch.shaper.retained_bytes(), 0);
}

#[test]
fn has_notdef_tracks_ascii_harf_recycled_and_size() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(size_of::<ShapedParagraph>(), 352);
    #[cfg(target_pointer_width = "32")]
    assert_eq!(size_of::<ShapedParagraph>(), 180);
    assert!(!ShapedParagraph::empty().has_notdef);

    let (col, inter, _mono) = make_collection();
    let plain = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut scratch = EngineScratch::new();

    // Warm ASCII + punct tables and confirm mapped glyphs leave `has_notdef == false`.
    let warm = "The quick brown fox jumps over the lazy dog and warms the ASCII table!";
    scratch.shaper.clear_last_ascii_table();
    let warmed = shape_fresh(&mut scratch, &col, warm, &plain, &[], &[]);
    assert!(!warmed.has_notdef);
    let (table, _) = scratch
        .shaper
        .take_last_ascii_table()
        .expect("ASCII table built");
    assert!(!table.has_notdef_for(crate::engine::ascii_table::PRINTABLE_MASK));

    assert!(!shape_fresh(&mut scratch, &col, "a\u{202F}b", &plain, &[], &[]).has_notdef);
    let hits_before = scratch.shaper.ascii_hits;
    let mapped = shape_fresh(
        &mut scratch,
        &col,
        "Run \u{202F}\u{202F}\u{2066}code\u{2069}\u{202F}\u{202F} and \u{200B}\u{202F}\u{202F}\u{2066}y\u{2069}\u{202F}\u{202F}\u{200B} in text.",
        &plain,
        &[],
        &[],
    );
    assert!(scratch.shaper.ascii_hits > hits_before);
    assert!(!mapped.has_notdef);

    // Synthetic ASCII `.notdef` glyph sets `notdef_mask` and propagates via `emit_ascii_run`.
    let notdef_table = table
        .clone_with_overrides(&[], &[])
        .with_test_notdef_byte(b'X');
    assert!(notdef_table.has_notdef_for(1_u128 << b'X'));
    assert!(!notdef_table.has_notdef_for(1_u128 << b'a'));
    assert!(
        notdef_table
            .clone_with_overrides(&[], &[])
            .has_notdef_for(1_u128 << b'X')
    );
    for (sample, expect_notdef) in [("hi a", false), ("hi X", true)] {
        scratch.analyze_paragraph(
            sample,
            &[],
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
        );
        let mask = crate::engine::ascii_table::scan_plain_ascii(sample.as_bytes())
            .expect("plain ASCII");
        let mut builder = super::ShapedParagraphBuilder::new(
            sample.len() as u32,
            crate::engine::BidiLevel::new(0),
            true,
        );
        crate::engine::shaper::cluster_map::emit_ascii_run(
            &mut builder,
            sample,
            0..sample.len(),
            0..sample.len(),
            scratch.analysis.char_info(),
            &[],
            &plain,
            0,
            0,
            0,
            1000.0,
            crate::engine::BidiLevel::new(0),
            &notdef_table,
            mask,
        );
        assert_eq!(builder.has_notdef, expect_notdef, "sample={sample:?}");
    }

    // Unmapped CJK codepoint in Inter-only collection shapes to `.notdef` via HarfRust.
    let notdef_para = shape_fresh(&mut scratch, &col, "\u{6F22}\u{5B57}", &plain, &[], &[]);
    assert!(notdef_para.has_notdef);

    // Recycling a `.notdef` paragraph resets `has_notdef` to `false`.
    let ptr = Arc::as_ptr(&notdef_para);
    let reused = scratch.shape_paragraph_with_recycled(
        "ok",
        &plain,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
        Some(notdef_para),
    );
    assert_eq!(Arc::as_ptr(&reused), ptr);
    assert!(!reused.has_notdef);

    let mut to_clear = shape_fresh(&mut scratch, &col, "\u{6F22}", &plain, &[], &[]);
    assert!(to_clear.has_notdef);
    Arc::get_mut(&mut to_clear).expect("unique").clear();
    assert!(!to_clear.has_notdef);
}

#[test]
fn emit_punct_nnbsp_and_isolates_match_harf_l1_and_events() {
    let (col, inter, _mono) = make_collection();
    let plain = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut fast = EngineScratch::new();
    let mut reference = EngineScratch::new();
    reference.shaper.ascii_fast_path = false;

    let warm = "The quick brown fox jumps over the lazy dog and warms the ASCII table!";
    let _ = shape_fresh(&mut fast, &col, warm, &plain, &[], &[]);
    let _ = shape_fresh(&mut fast, &col, "a\u{202F}b", &plain, &[], &[]);

    let sample = "Run \u{202F}\u{202F}\u{2066}code\u{2069}\u{202F}\u{202F} and \u{200B}\u{202F}\u{202F}\u{2066}y\u{2069}\u{202F}\u{202F}\u{200B} in text.";
    for no_wrap in [false, true] {
        let mode = AnalysisMode { byte_order_ltr: false, no_wrap };
        let hits0 = fast.shaper.ascii_hits;
        let got = fast.shape_paragraph(
            sample,
            &plain,
            &[],
            &[],
            &[],
            BaseDirection::Ltr,
            mode,
            LineBreakConfig::default(),
            true,
            &col,
        );
        let exp = reference.shape_paragraph(
            sample,
            &plain,
            &[],
            &[],
            &[],
            BaseDirection::Ltr,
            mode,
            LineBreakConfig::default(),
            true,
            &col,
        );
        assert!(fast.shaper.ascii_hits > hits0, "no_wrap={no_wrap}: expected fast hit");
        assert_eq!(got.l1_resettable_clusters(), exp.l1_resettable_clusters());
        assert_eq!(got.isolate_events, exp.isolate_events);
        assert_eq!(got.has_notdef, exp.has_notdef);
    }
}

#[test]
fn multi_span_paragraph_single_span_runs_match_slow_breaker() {
    let (col, inter, mono) = make_collection();
    let plain = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut link = plain.clone();
    link.span_id = 7;
    let mut code = SpanInput::plain(FamilyStack::from_slice(&[mono]), 12.6);
    code.text_wrap = false;
    let mut bold = plain.clone();
    bold.weight = FontWeight::new(600.0);
    bold.overflow_wrap = true;

    let mut text = String::new();
    let mut overrides = Vec::new();
    text.push_str("Read the ");
    push_span(&mut text, &mut overrides, "linked phrase", link);
    text.push_str(" then ");
    push_span(&mut text, &mut overrides, "nowrap_token", code);
    text.push_str(" and ");
    push_span(&mut text, &mut overrides, "superlongoverflowword\nnext line", bold);

    let mut scratch = EngineScratch::new();
    let fast_shaped = shape_fresh(&mut scratch, &col, &text, &plain, &overrides, &[]);
    assert!(!fast_shaped.cluster_style_indices().is_empty());
    assert!(fast_shaped.runs.iter().any(|r| r.has_multi_span()));
    assert!(fast_shaped.runs.iter().any(|r| !r.has_multi_span()));

    let mut slow_shaped = shape_fresh(&mut scratch, &col, &text, &plain, &overrides, &[]);
    for r in &mut Arc::get_mut(&mut slow_shaped).expect("unique").runs {
        r.flags |= super::RUN_FLAG_HAS_MULTI_SPAN;
    }

    for max_width in [None, Some(48.0), Some(110.0), Some(220.0)] {
        let params = BreakParams { max_width, ..BreakParams::default() };
        let got = scratch.break_paragraph(Arc::clone(&fast_shaped), &params);
        let exp = scratch.break_paragraph(Arc::clone(&slow_shaped), &params);
        assert_eq!(got.lines, exp.lines, "max_width={max_width:?}: lines");
        assert_eq!(got.line_byte_ranges, exp.line_byte_ranges, "max_width={max_width:?}: ranges");
        assert_eq!(got.items, exp.items, "max_width={max_width:?}: items");
        assert_eq!(got.glyph_slices, exp.glyph_slices, "max_width={max_width:?}: slices");
    }
}
