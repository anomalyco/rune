//! Unit tests for Change 1 (`Transfer`): cross-width / alignment single-owner `ParagraphLayout`
//! and unique-row `Rc<BrokenParagraph>` transfer, `#7515` shared-row preservation, snapshot
//! immutability, inline glyph-mask invalidation on line-count growth, small-doc reversal cache hits,
//! and isolated `LAYOUTS_GAUGE` zeroing on teardown.

use std::time::Duration;

use super::*;
use crate::layout::cache::{Entry, LAYOUTS_GAUGE, STALE_BYTES};

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

fn expect_paragraphs(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("expected TextLayout::Paragraphs"),
    }
}

fn build_doc(lines: &[String]) -> String {
    lines.join("\n")
}

fn glyph_bits(l: &BrokenParagraph) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(run) = item {
                out.extend(run.positioned_glyphs().flat_map(|g| [g.id, g.x.to_bits(), g.y.to_bits()]));
            }
        }
    }
    out
}

fn quad_bits(quads: &[GlyphQuad]) -> Vec<[u32; 9]> {
    quads
        .iter()
        .map(|q| {
            let [x, y, w, h] = q.rect.map(f32::to_bits);
            [x, y, w, h, q.uv[0].to_bits(), q.uv[1].to_bits(), q.ink, q.byte, q.color]
        })
        .collect()
}

fn assert_shaped_rows_match_cold(
    pl: &ParagraphLayout,
    spec: &TextInput<'_>,
    input: bool,
    scale: f32,
    max_width: Option<f32>,
    align: Alignment,
    indices: &[usize],
) {
    let mut cold_ts = local_text_system();
    let mut cold = expect_paragraphs(cold_ts.layout_text(spec, input, scale, max_width, align, None));
    if cold.waiting() {
        let _ = cold_ts.fill_paragraphs_in_place(&mut cold, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!cold.waiting(), "cold drain must finish all paragraphs");
    }
    let mut drained = Rc::new(pl.clone());
    if drained.waiting() {
        let mut drain_ts = local_text_system();
        let _ = drain_ts.fill_paragraphs_in_place(&mut drained, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!drained.waiting(), "drained layout must finish all paragraphs");
    }
    assert_eq!(drained.paragraphs.len(), cold.paragraphs.len());
    assert_eq!(drained.height.to_bits(), cold.height.to_bits());
    for &i in indices {
        let a = drained.paragraph(i).unwrap();
        let b = cold.paragraph(i).unwrap();
        assert!(a.is_shaped() && b.is_shaped(), "row {i} must be shaped");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "row {i} y mismatch");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "row {i} height mismatch");
        assert_eq!(a.layout.len(), b.layout.len(), "row {i} line count mismatch");
        assert_eq!(glyph_bits(&a.layout), glyph_bits(&b.layout), "row {i} glyph mismatch");
    }
}

#[test]
fn owned_rebreak_transfers_unique_rows_in_place_and_preserves_shared_templates() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let lines: Vec<String> = (0..120)
        .map(|i| match i {
            0..4 => format!(
                "Unique header paragraph {i}: amber lantern orchard harbor meadow signal drift willow tide."
            ),
            4..24 => "SHARED_STATUS pipeline=transfer steady=true frame=active ok".to_owned(),
            96..120 => format!("Unique tail paragraph {i:03}: copper prism kestrel quiet harbor."),
            _ => format!("body line {i:03} short"),
        })
        .collect();
    let doc = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    let mut ts = local_text_system();
    let mut pl0 = expect_paragraphs(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl0.waiting(), "120-line editor doc must start waiting");
    let lh = pl0.waiting_ascii().expect("ascii metrics").height;
    let _ = ts.fill_paragraphs_in_place(&mut pl0, Duration::MAX, (4.0 * lh, 23.5 * lh), 0.0);
    assert!(pl0.waiting(), "middle body must remain waiting after partial fill");
    assert!(
        Rc::ptr_eq(&pl0.paragraphs[4].layout, &pl0.paragraphs[23].layout),
        "#7515 fill must share repeated rows 4..24"
    );

    let unique_ptrs0: Vec<*const BrokenParagraph> = (0..4)
        .map(|i| {
            assert_eq!(Rc::strong_count(&pl0.paragraphs[i].layout), 1);
            Rc::as_ptr(&pl0.paragraphs[i].layout)
        })
        .collect();
    let shared_ptr0 = Rc::as_ptr(&pl0.paragraphs[4].layout);
    let shaped_before = ts.shaped;

    let pl1 = expect_paragraphs(ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(320.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl0)),
    ));
    assert_eq!(ts.shaped, shaped_before, "cross-width transfer must rebreak without re-shaping");
    assert!(pl1.waiting(), "short waiting body lines must stay deferred at 320px");
    for (i, &ptr0) in unique_ptrs0.iter().enumerate() {
        assert_eq!(
            Rc::as_ptr(&pl1.paragraphs[i].layout),
            ptr0,
            "unique shaped row {i} must transfer its Rc<BrokenParagraph> in place"
        );
        assert!(pl1.paragraphs[i].layout.len() > 1, "row {i} must wrap at 320px");
    }
    assert!(
        Rc::ptr_eq(&pl1.paragraphs[4].layout, &pl1.paragraphs[23].layout),
        "#7515 shared rows 4..24 must still share one rebroken Rc<BrokenParagraph>"
    );
    assert_ne!(
        Rc::as_ptr(&pl1.paragraphs[4].layout),
        shared_ptr0,
        "shared template rows must not be mutated in place"
    );
    assert_eq!(pl1.cache_cost_fast(), pl1.cache_cost_parts_uncounted().0);
    assert_shaped_rows_match_cold(&pl1, &spec, true, 1.0, Some(320.0), Alignment::Start, &[0, 1, 2, 3, 4, 23, 96, 119]);
}

#[test]
fn owned_rebreak_leaves_external_row_span_proof_and_layout_snapshots_untouched() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let lines: Vec<String> = (0..120)
        .map(|i| match i {
            0..4 => format!(
                "Snapshot guard row {i}: amber lantern orchard harbor meadow signal drift pebble willow."
            ),
            _ => format!("line {i:03} plain"),
        })
        .collect();
    let doc = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    // 1. Externally held row Rc<BrokenParagraph> stays immutable while unheld sibling row 1 transfers.
    let mut ts_row = local_text_system();
    let pl_row0 = expect_paragraphs(ts_row.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl_row0.waiting());
    let held_row0 = Rc::clone(&pl_row0.paragraphs[0].layout);
    let row0_glyphs = glyph_bits(&held_row0);
    let row0_lines = held_row0.len();
    let row1_ptr = Rc::as_ptr(&pl_row0.paragraphs[1].layout);
    let pl_row1 = expect_paragraphs(ts_row.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(180.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_row0)),
    ));
    assert_eq!(held_row0.len(), row0_lines, "held row Rc line count must stay unchanged");
    assert_eq!(glyph_bits(&held_row0), row0_glyphs, "held row Rc glyphs must stay unchanged");
    assert!(!Rc::ptr_eq(&pl_row1.paragraphs[0].layout, &held_row0), "held row must clone on rebreak");
    assert!(pl_row1.paragraphs[0].layout.len() > row0_lines, "rebroken row 0 must wrap at 180px");
    assert_eq!(
        Rc::as_ptr(&pl_row1.paragraphs[1].layout),
        row1_ptr,
        "unheld unique sibling row 1 must still transfer in place"
    );

    // 2. Held Rc<Vec<Paragraph>> via `with_span_proof` prevents unwrapping and stays immutable.
    let mut ts_vec = local_text_system();
    let pl_vec0 = expect_paragraphs(ts_vec.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    let span_clone = pl_vec0.with_span_proof(pl_vec0.disjoint_spans, pl_vec0.span_proof);
    assert_eq!(Rc::strong_count(&pl_vec0.paragraphs), 2);
    let snap_vec_glyphs = glyph_bits(&span_clone.paragraphs[0].layout);
    let snap_vec_lines = span_clone.paragraphs[0].layout.len();
    let pl_vec1 = expect_paragraphs(ts_vec.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(180.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_vec0)),
    ));
    assert_eq!(span_clone.paragraphs[0].layout.len(), snap_vec_lines);
    assert_eq!(glyph_bits(&span_clone.paragraphs[0].layout), snap_vec_glyphs);
    assert!(!Rc::ptr_eq(&pl_vec1.paragraphs[0].layout, &span_clone.paragraphs[0].layout));

    // 3. Held Rc<ParagraphLayout> snapshot blocks sole-owner transfer and stays 100% immutable.
    let mut ts_pl = local_text_system();
    let pl_snap0 = expect_paragraphs(ts_pl.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    let held_pl = Rc::clone(&pl_snap0);
    let snap_pl_glyphs = glyph_bits(&held_pl.paragraphs[0].layout);
    let snap_pl_lines = held_pl.paragraphs[0].layout.len();
    let pl_snap1 = expect_paragraphs(ts_pl.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(180.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_snap0)),
    ));
    assert_eq!(held_pl.paragraphs[0].layout.len(), snap_pl_lines);
    assert_eq!(glyph_bits(&held_pl.paragraphs[0].layout), snap_pl_glyphs);
    assert!(!Rc::ptr_eq(&pl_snap1.paragraphs[0].layout, &held_pl.paragraphs[0].layout));
}

#[test]
fn owned_rebreak_invalidates_inline_masks_when_narrow_wrap_grows_line_count() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut lines: Vec<String> = (0..120).map(|i| format!("body row {i:03}")).collect();
    lines[0] = "Amber lantern orchard quiet harbor copper meadow signal drift pebble willow ember tide under a juniper kestrel nimbus opal prism.".to_owned();
    let doc = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    let mut ts = local_text_system();
    let pl0 = expect_paragraphs(ts.layout_text_owned(&spec, true, 1.0, Some(960.0), Alignment::Start, None));
    assert!(pl0.waiting());
    assert_eq!(pl0.paragraphs[0].layout.len(), 1, "row 0 must be single-line at 960px");

    let all = f32::NEG_INFINITY..f32::INFINITY;
    ts.begin_frame();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let mut quads_wide = Vec::new();
    ts.glyphs_in_band_cached(&pl0.paragraphs[0].layout, [0.0, 0.0], 1.0, false, all.clone(), &mut quads_wide);
    assert!(!quads_wide.is_empty());
    assert!(pl0.paragraphs[0].layout.has_inline_mask_stamp());
    assert_eq!(Rc::weak_count(&pl0.paragraphs[0].layout), 0, "inline masks require zero Weak handles");

    let row0_ptr = Rc::as_ptr(&pl0.paragraphs[0].layout);
    let pl1 = expect_paragraphs(ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(180.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl0)),
    ));
    assert_eq!(
        Rc::as_ptr(&pl1.paragraphs[0].layout),
        row0_ptr,
        "inline masks have zero Weak refs so Rc::make_mut transfers in place"
    );
    assert!(pl1.paragraphs[0].layout.len() >= 3, "row 0 must wrap to >= 3 lines at 180px");

    ts.begin_frame();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let mut cached_quads = Vec::new();
    let mut direct_quads = Vec::new();
    ts.glyphs_in_band_cached(&pl1.paragraphs[0].layout, [0.0, 0.0], 1.0, false, all.clone(), &mut cached_quads);
    ts.glyphs_in_band(&pl1.paragraphs[0].layout, [0.0, 0.0], 1.0, false, all, &mut direct_quads);
    assert_eq!(
        quad_bits(&cached_quads),
        quad_bits(&direct_quads),
        "post-transfer cached glyph replay must match fresh walk bit-for-bit"
    );
}

#[test]
fn small_settled_doc_keeps_reversal_cache_hit_while_oversized_and_same_commit_align_transfer() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let lines: Vec<String> = (0..6)
        .map(|i| format!("Small settled paragraph {i}: amber lantern orchard quiet harbor meadow."))
        .collect();
    let doc = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    // 1. Small settled doc: 760 -> 728 -> 760 keeps 760 warm for an O(1) cache hit.
    let mut ts = local_text_system();
    let pl_760 = expect_paragraphs(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(!pl_760.waiting());
    let id_760 = pl_760.id();
    let ptr_760 = Rc::as_ptr(&pl_760);
    let row0_760 = Rc::as_ptr(&pl_760.paragraphs[0].layout);
    ts.end_commit();

    let pl_728 = expect_paragraphs(ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(728.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_760)),
    ));
    assert_ne!(
        Rc::as_ptr(&pl_728.paragraphs[0].layout),
        row0_760,
        "small settled doc within cache budget must preserve prior width entry"
    );
    assert!(ts.paragraphs.len() >= 2);
    let pl_back = expect_paragraphs(ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(760.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_728)),
    ));
    assert_eq!(pl_back.id(), id_760, "760 -> 728 -> 760 reversal must hit cache in O(1)");
    assert_eq!(Rc::as_ptr(&pl_back), ptr_760);

    // 2. Same-commit Alignment::Start -> Alignment::Center at identical width transfers in place.
    let mut ts_align = local_text_system();
    let pl_start = expect_paragraphs(ts_align.layout_text_owned(&spec, true, 1.0, Some(520.0), Alignment::Start, None));
    let start_row0 = Rc::as_ptr(&pl_start.paragraphs[0].layout);
    let pl_center = expect_paragraphs(ts_align.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(520.0),
        Alignment::Center,
        Some(TextLayout::Paragraphs(pl_start)),
    ));
    assert_eq!(
        Rc::as_ptr(&pl_center.paragraphs[0].layout),
        start_row0,
        "same-commit Start -> Center upgrade must transfer rows in place"
    );
    assert_eq!(ts_align.paragraphs.len(), 1, "temporary Start entry must be replaced, not leaked");

    // 3. Budget helper and oversized settled doc transfer + promotion preservation across commits.
    let mut ts_big = local_text_system();
    let pl_big0 = expect_paragraphs(ts_big.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    let big_key = *ts_big.paragraphs.keys().next().expect("cached entry");
    let big_whole = pl_big0.whole;
    let g0 = ts_big.generation;
    let over_prob = 3 << 20;
    ts_big.paragraphs.insert(
        big_key,
        Entry::new(Rc::clone(&pl_big0), g0, 1, big_whole).with_min_cost(over_prob),
    );
    assert!(
        ts_big.paragraphs.exceeds_rebreak_cache_budget(ts_big.paragraphs.get(&big_key).unwrap()),
        "probationary entry over PROB_STALE_BYTES must exceed rebreak budget"
    );
    let over_stale = STALE_BYTES + (1 << 20);
    ts_big.paragraphs.insert(
        big_key,
        Entry::new(Rc::clone(&pl_big0), g0, 1, big_whole).with_min_cost(over_stale).with_promoted(true),
    );
    assert!(
        ts_big.paragraphs.exceeds_rebreak_cache_budget(ts_big.paragraphs.get(&big_key).unwrap()),
        "promoted entry over STALE_BYTES must exceed rebreak budget"
    );
    ts_big.end_commit();

    let big_row0 = Rc::as_ptr(&pl_big0.paragraphs[0].layout);
    let pl_big1 = expect_paragraphs(ts_big.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(640.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_big0)),
    ));
    assert_eq!(
        Rc::as_ptr(&pl_big1.paragraphs[0].layout),
        big_row0,
        "oversized settled doc must transfer unique rows in place"
    );
    let new_entry = ts_big.paragraphs.values().next().expect("rebroken entry");
    assert_eq!(ts_big.paragraphs.len(), 1, "oversized prior width must be evicted on transfer");
    assert!(new_entry.is_promoted(), "transferred entry must preserve SLRU promotion");
}

#[cfg(not(target_arch = "wasm32"))]
const TRANSFER_GAUGE_CHILD_ENV: &str = "RUNE_TEXT_TEST_TRANSFER_GAUGE_CHILD";

fn run_owned_transfer_gauge_check(isolated_process: bool) {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let lines: Vec<String> = (0..120)
        .map(|i| match i {
            0..4 => format!("Gauge header {i}: amber lantern orchard harbor meadow signal drift."),
            4..24 => "GAUGE_SHARED status=ok pipeline=transfer steady=true".to_owned(),
            _ => format!("tail {i:03}"),
        })
        .collect();
    let doc = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    let mut ts = local_text_system();
    let mut pl0 = expect_paragraphs(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl0.waiting());
    let lh = pl0.waiting_ascii().expect("ascii").height;
    let _ = ts.fill_paragraphs_in_place(&mut pl0, Duration::MAX, (4.0 * lh, 23.5 * lh), 0.0);
    let row0_ptr = Rc::as_ptr(&pl0.paragraphs[0].layout);

    let pl1 = expect_paragraphs(ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(360.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl0)),
    ));
    assert_eq!(Rc::as_ptr(&pl1.paragraphs[0].layout), row0_ptr);
    assert!(Rc::ptr_eq(&pl1.paragraphs[4].layout, &pl1.paragraphs[23].layout));
    if procwatch::gauges_enabled() {
        let active_bytes = ts.paragraphs.tracked_active_bytes();
        assert!(active_bytes > 0);
        assert!(LAYOUTS_GAUGE.get() >= active_bytes as i64);
    }

    drop(pl1);
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    ts.layouts.clear();
    ts.paragraphs.prune_detached();
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_count(), 0);
    assert_eq!(ts.paragraphs.detached_gauge_bytes(), 0);
    if isolated_process && procwatch::gauges_enabled() {
        let empty_map_bytes = (ts.paragraphs.map_bytes() + ts.layouts.map_bytes()) as i64;
        assert_eq!(LAYOUTS_GAUGE.get(), empty_map_bytes, "only empty cache maps remain before drop");
    }
    drop(ts);
    if isolated_process && procwatch::gauges_enabled() {
        assert_eq!(LAYOUTS_GAUGE.get(), 0, "process-wide LAYOUTS_GAUGE must return to 0 after teardown");
    }
}

#[test]
fn owned_rebreak_transfer_layouts_gauge_returns_to_zero_on_teardown() {
    run_owned_transfer_gauge_check(false);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let exe = std::env::current_exe().expect("test binary path");
        let child = std::process::Command::new(&exe)
            .args([
                "paragraphs::rebreak_transfer_tests::child_owned_rebreak_transfer_layouts_gauge_zero",
                "--exact",
                "--nocapture",
            ])
            .env(TRANSFER_GAUGE_CHILD_ENV, "1")
            .output()
            .expect("spawn isolated gauge child test");
        let stdout = String::from_utf8_lossy(&child.stdout);
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(
            child.status.success() && stdout.contains("1 passed"),
            "isolated LAYOUTS_GAUGE child failed:\n{stdout}\n{stderr}"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn child_owned_rebreak_transfer_layouts_gauge_zero() {
    if std::env::var_os(TRANSFER_GAUGE_CHILD_ENV).is_none() {
        return;
    }
    run_owned_transfer_gauge_check(true);
}