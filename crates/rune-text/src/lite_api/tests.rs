//! Smoke tests for the non-`text-full` `lite_api` surface (`--no-default-features --features`
//! `lite-api`, `lite-api,text-system-core`, and `text-system`).

use rune_core::tok::TextStyle;
use rune_paint::atlas::{FillDriftSource, GlyphAtlas, OutlineSurface};

use crate::{
    ATLAS_SIZE, Alignment, Atlas, Block, CertifiedSpans, CodeBlockLayout, ColorSpan, FontConfig,
    GlyphQuad, InlineBox, Span, TextInput, TextSystem, collapse_whitespace, engine, segmenter,
};

#[test]
fn lite_atlas_starts_unallocated_and_implements_paint_traits() {
    let mut atlas = Atlas::new();
    assert!(atlas.data.is_empty(), "atlas backing must allocate lazily");
    assert_eq!(atlas.page_count(), 1);
    assert_eq!(atlas.page_rows(0), 0);
    assert!(!atlas.page_needs_upload(0));
    assert_eq!(atlas.take_dirty_rect(0), None);

    let dyn_atlas: &dyn GlyphAtlas = &atlas;
    assert_eq!(dyn_atlas.page_count(), 1);
    let dyn_outlines: &dyn OutlineSurface = dyn_atlas.outlines();
    assert!(!dyn_outlines.has_records());
    assert!(!dyn_outlines.has_dirty_texels());

    let ts = TextSystem::default();
    let dyn_drift: &dyn FillDriftSource = &ts;
    assert_eq!(dyn_drift.gpu_fills_reconstructed().1, 0);
}

#[test]
fn lite_text_system_layout_and_value_types_smoke() {
    assert_eq!(ATLAS_SIZE, 2048);
    assert_eq!(std::mem::size_of::<ColorSpan>(), 24);
    assert_eq!(std::mem::size_of::<InlineBox>(), 20);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<engine::InlineBox>(), 48);

    let mut ts = TextSystem::with_config(FontConfig::new().families("Inter", "ui-monospace"));
    assert!(ts.is_isolated());

    let style = TextStyle::new(14.0, 400.0);
    let spec = TextInput::plain("Hello Rune", &[], style);
    let layout = ts.layout_text(&spec, false, 1.0, Some(400.0), Alignment::Start, None);
    let flow = layout.view();
    let mut quads: Vec<GlyphQuad> = Vec::new();
    for piece in flow.pieces() {
        ts.glyphs_for_layout(piece.layout, 1.0, [0.0, 0.0], false, &mut quads);
    }

    #[cfg(not(feature = "text-system-core"))]
    {
        assert!(quads.is_empty());
        assert!(ts.atlas.data.is_empty());
        assert_eq!(ts.atlas.take_dirty_rect(0), None);
    }

    #[cfg(feature = "text-system-core")]
    if !quads.is_empty() {
        assert!(ts.atlas.page_rows(0) > 0);
        assert!(ts.atlas.page_needs_upload(0));
        let rect = ts.atlas.take_dirty_rect(0).expect("dirty rect after glyph insert");
        assert!(rect.2 > rect.0 && rect.3 > rect.1);
        assert!(!ts.atlas.page_needs_upload(0));
        ts.atlas.resend_page(0);
        assert!(ts.atlas.page_needs_upload(0));
        let count_before = quads.len();
        ts.release_masks();
        assert!(ts.atlas.data.is_empty());
        // Retained layouts remain valid across release_masks() and re-rasterize cleanly.
        quads.clear();
        for piece in flow.pieces() {
            ts.glyphs_for_layout(piece.layout, 1.0, [0.0, 0.0], false, &mut quads);
        }
        assert_eq!(quads.len(), count_before);

        // measure() returns logical points regardless of display scale.
        let (w1, h1) = ts.measure("Hello Rune", style, 1.0);
        let (w2, h2) = ts.measure("Hello Rune", style, 2.0);
        assert!(w1 > 0.0 && w2 > 0.0);
        assert!((w1 - w2).abs() <= w1 * 0.25 + 2.0, "expected point widths near each other: {w1} vs {w2}");
        assert!((h1 - h2).abs() <= 2.0, "expected point heights near each other: {h1} vs {h2}");
    }

    let spans = CertifiedSpans::from_spans(vec![Span::new(0, 5).bold()]);
    assert!(!spans.is_paint_only());
    assert!(spans.is_sorted_disjoint());
    assert_eq!(collapse_whitespace("  a\t\nb  "), "a b");
    assert_eq!(segmenter::floor_grapheme_boundary("aé", 2), 1);
    assert_eq!(segmenter::ceil_grapheme_boundary("aé", 2), 3);
    assert!(Block::Heading(2).is_heading());
    assert!(CodeBlockLayout::DEFAULT.is_default());
    assert_eq!(crate::FontSmoothing::default(), crate::FontSmoothing::Off);
    assert_eq!(crate::FontSmoothing::classic(), crate::FontSmoothing::Off);
    assert_eq!(crate::FontSmoothing::Off.support(), crate::SmoothingSupport::Yes);
    assert_eq!(
        crate::FontSmoothing::Windfoil.support(),
        crate::SmoothingSupport::No("requires text-full")
    );
    assert_eq!(crate::Script::default(), crate::Script([0; 4]));
    assert_eq!(
        crate::fonts::locale::FallbackKey::default(),
        crate::fonts::locale::FallbackKey::new(crate::Script::default(), None)
    );
}

#[cfg(feature = "text-system-core")]
#[test]
fn lite_atlas_defers_overflow_reset_until_unpinned_frame() {
    use super::atlas::SysGlyphKey;
    use crate::GlyphMask;

    let mut atlas = Atlas::new();
    let big = GlyphMask { width: 1020, height: 1020, left: 0, top: 0, pixels: vec![255; 1020 * 1020] };
    // Four 1022x1022 padded slots fill the 2048x2048 single page; the fifth must miss without
    // wiping page 0 mid-frame.
    for i in 0..4u16 {
        let key = SysGlyphKey { font_id: 1, glyph_id: i, size_q: 16 };
        assert!(atlas.insert_glyph(key, &big).is_some(), "slot {i} should fit");
    }
    let resets_before = atlas.resets();
    let overflow_key = SysGlyphKey { font_id: 1, glyph_id: 4, size_q: 16 };
    assert!(atlas.insert_glyph(overflow_key, &big).is_none());
    assert_eq!(atlas.resets(), resets_before);
    assert_eq!(atlas.missed(), 1);
    assert!(atlas.missed_this_frame());
    assert_eq!(atlas.glyph_entries(), 4);

    // Pinned page 0 keeps existing placements across frame start.
    atlas.begin_frame_with_pins(1);
    assert_eq!(atlas.resets(), resets_before);
    assert!(!atlas.missed_this_frame());
    assert_eq!(atlas.glyph_entries(), 4);

    // Unpinned frame start executes the deferred reset.
    atlas.begin_frame_with_pins(0);
    assert_eq!(atlas.resets(), resets_before + 1);
    assert_eq!(atlas.glyph_entries(), 0);
    assert!(atlas.insert_glyph(overflow_key, &big).is_some());
}

#[test]
fn lite_inline_box_baseline_clamps_negative_and_non_finite() {
    for raw in [-4.0_f32, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let got = InlineBox::new(20.0, 12.0).baseline(raw).baseline_offset().unwrap();
        assert_eq!(got.to_bits(), 0.0_f32.to_bits(), "baseline({raw:?}) should clamp to +0.0");
    }
    assert_eq!(InlineBox::new(20.0, 12.0).baseline(6.0).baseline_offset(), Some(6.0));
}

#[test]
fn lite_text_flow_extent_reports_horizontal_span() {
    use super::engine::{BreakReason, BrokenParagraph, LineExtra, LineRecord};
    use super::flow::TextFlow;
    use super::measurer::{CustomTextLayout, LineEnd, MeasuredLine, MeasuredText, VisualCluster};

    let mut bp = BrokenParagraph::empty();
    bp.height = 40.0;
    assert_eq!(TextFlow::Single(&bp).extent(), None);

    bp.lines.push(LineRecord::new(0, 0, BreakReason::None, 0.0, 14.0, 20.0, 60.0));
    bp.lines.push(LineRecord::new(0, 0, BreakReason::None, 20.0, 34.0, 40.0, 120.0));
    bp.line_extras.push(LineExtra {
        line_index: 0,
        offset: 70.0,
        inline_min_coord: 70.0,
        inline_max_coord: 130.0,
        ..LineExtra::default()
    });
    bp.line_extras.push(LineExtra {
        line_index: 1,
        offset: 40.0,
        inline_min_coord: 40.0,
        inline_max_coord: 160.0,
        ..LineExtra::default()
    });
    bp.width = 120.0;
    bp.full_width = 120.0;
    bp.height = 400.0;
    assert_eq!(TextFlow::Single(&bp).extent(), Some((40.0, 160.0)));

    let empty_custom = CustomTextLayout::new(MeasuredText::default(), 2.0);
    assert_eq!(TextFlow::Custom(&empty_custom).extent(), None);

    let shifted_custom = CustomTextLayout::new(
        MeasuredText {
            lines: vec![MeasuredLine {
                bytes: 0..2,
                end: LineEnd::EndOfText,
                top: 0.0,
                height: 300.0,
                baseline: 14.0,
                advance: 50.0,
                full_advance: 50.0,
                clusters: vec![VisualCluster { bytes: 0..2, x: 25.0..75.0 }],
                carets: Vec::new(),
            }],
        },
        2.0,
    );
    assert_eq!(TextFlow::Custom(&shifted_custom).extent(), Some((50.0, 150.0)));

    let advance_custom = CustomTextLayout::new(
        MeasuredText {
            lines: vec![MeasuredLine {
                bytes: 0..3,
                end: LineEnd::EndOfText,
                top: 0.0,
                height: 300.0,
                baseline: 14.0,
                advance: 35.0,
                full_advance: 35.0,
                clusters: Vec::new(),
                carets: Vec::new(),
            }],
        },
        2.0,
    );
    assert_eq!(TextFlow::Custom(&advance_custom).extent(), Some((0.0, 70.0)));
}

#[test]
fn lite_line_view_extra_matches_linear_scan_across_layouts_and_hints() {
    use super::engine::{BreakReason, BrokenParagraph, LineExtra, LineRecord};

    const HAS_EXTRA: u16 = 1 << 2;
    const EXTRA_SHIFT: u32 = 3;
    const EXTRA_SENTINEL: u16 = 0x1FFF;

    let make_extra = |line_index: u32, offset: f32| LineExtra {
        line_index,
        offset,
        inline_min_coord: offset,
        inline_max_coord: offset + 40.0,
        ..LineExtra::default()
    };
    let make_lines = |count: usize| {
        (0..count)
            .map(|i| {
                let top = i as f32 * 16.0;
                LineRecord::new(0, 0, BreakReason::None, top, top + 12.0, top + 16.0, 40.0)
            })
            .collect::<Vec<_>>()
    };
    let assert_matches_linear = |bp: &BrokenParagraph, label: &str| {
        for li in 0..bp.lines.len() {
            let expected = bp.line_extras.iter().find(|e| e.line_index as usize == li).copied();
            assert_eq!(bp.line(li).unwrap().extra(), expected, "{label}: line {li}");
        }
    };

    // Empty `line_extras`.
    let mut empty = BrokenParagraph::empty();
    empty.lines = make_lines(16);
    assert_matches_linear(&empty, "empty");

    // Dense unflagged `line_extras` (as emitted by centered/right-aligned `lite_api` shaping).
    let mut dense = BrokenParagraph::empty();
    dense.lines = make_lines(32);
    dense.line_extras = (0..32u32).map(|i| make_extra(i, i as f32 + 1.0)).collect();
    assert_matches_linear(&dense, "dense");

    // Sparse unflagged `line_extras`.
    let mut sparse = BrokenParagraph::empty();
    sparse.lines = make_lines(64);
    for (slot, li) in [0u32, 3, 7, 16, 17, 31, 63].into_iter().enumerate() {
        sparse.line_extras.push(make_extra(li, (slot + 1) as f32 * 5.0));
    }
    assert_matches_linear(&sparse, "sparse-unflagged");

    // Valid `LF_HAS_EXTRA` hint preserves `BreakReason` bits and resolves directly.
    sparse.lines[17].flags = (BreakReason::Explicit as u16) | HAS_EXTRA | (4u16 << EXTRA_SHIFT);
    sparse.lines[63].flags = (BreakReason::Regular as u16) | HAS_EXTRA | (6u16 << EXTRA_SHIFT);
    assert!(sparse.lines[17].has_extra());
    assert_eq!(sparse.line(17).unwrap().break_reason(), BreakReason::Explicit);
    assert_eq!(sparse.line(63).unwrap().break_reason(), BreakReason::Regular);
    assert_matches_linear(&sparse, "sparse-hinted");

    // Stale, out-of-bounds, and sentinel hints fall back to exact linear scan.
    sparse.lines[3].flags = HAS_EXTRA | (5u16 << EXTRA_SHIFT);
    sparse.lines[16].flags = HAS_EXTRA | (99u16 << EXTRA_SHIFT);
    sparse.lines[31].flags = HAS_EXTRA | (EXTRA_SENTINEL << EXTRA_SHIFT);
    sparse.lines[10].flags = HAS_EXTRA | (2u16 << EXTRA_SHIFT);
    assert_matches_linear(&sparse, "sparse-stale-and-sentinel");

    // Unsorted manually populated `line_extras` (including `[1, 0]` and swapped hinted entries)
    // remain exact without assuming ascending order.
    let mut unsorted = BrokenParagraph::empty();
    unsorted.lines = make_lines(8);
    unsorted.line_extras = vec![make_extra(1, 12.0), make_extra(0, 7.0)];
    assert_eq!(unsorted.line(0).unwrap().extra().unwrap().offset, 7.0);
    assert_eq!(unsorted.line(1).unwrap().extra().unwrap().offset, 12.0);
    assert_matches_linear(&unsorted, "unsorted-pair");

    let mut swapped = BrokenParagraph::empty();
    swapped.lines = make_lines(10);
    swapped.line_extras = vec![make_extra(5, 50.0), make_extra(2, 20.0), make_extra(7, 70.0), make_extra(0, 5.0)];
    swapped.lines[0].flags = HAS_EXTRA | (0u16 << EXTRA_SHIFT);
    swapped.lines[5].flags = HAS_EXTRA | (3u16 << EXTRA_SHIFT);
    assert_matches_linear(&swapped, "unsorted-swapped-hint");

    // Duplicate `line_index` entries preserve first-match semantics for both unflagged unsorted
    // lists and adjacent duplicates hinted at the second slot.
    let mut dups = BrokenParagraph::empty();
    dups.lines = make_lines(8);
    dups.line_extras = vec![
        make_extra(4, 41.0),
        make_extra(1, 11.0),
        make_extra(1, 19.0),
        make_extra(4, 49.0),
    ];
    dups.lines[1].flags = HAS_EXTRA | (2u16 << EXTRA_SHIFT);
    assert_eq!(dups.line(1).unwrap().extra().unwrap().offset, 11.0);
    assert_eq!(dups.line(4).unwrap().extra().unwrap().offset, 41.0);
    assert_matches_linear(&dups, "duplicates");

    #[cfg(feature = "text-system-core")]
    {
        let mut ts = TextSystem::with_config(FontConfig::new().families("Inter", "ui-monospace"));
        let style = TextStyle::new(14.0, 400.0);
        let spec = TextInput::plain("Hi", &[], style);
        let layout = ts.layout_text(&spec, false, 1.0, Some(400.0), Alignment::Center, None);
        if let Some(bp) = layout.single() {
            for (slot, ex) in bp.line_extras.iter().enumerate() {
                let li = ex.line_index as usize;
                assert!(bp.lines[li].has_extra(), "shaped aligned line {li} must set has_extra()");
                let expected_hint = slot.min(EXTRA_SENTINEL as usize) as u16;
                assert_eq!(bp.lines[li].flags >> EXTRA_SHIFT, expected_hint);
                assert_eq!(bp.line(li).unwrap().extra(), Some(*ex));
            }
            assert_matches_linear(bp, "shaped-centered");
        }
    }
}
