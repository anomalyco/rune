//! Linear `O(E)` visit-count and oracle parity tests for [`IsolateCursor`].

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{GenericFamily, Synthesis};

use super::super::super::analyze::LineBreakConfig;
use super::super::super::bidi::reorder_visual;
use super::super::super::shaped::{
    L1Class, LogicalItem, RUN_FLAG_HAS_MULTI_SPAN, ShapedCluster, ShapedFace, ShapedInlineBox,
    ShapedParagraph, ShapedRare, ShapedRun,
};
use super::super::super::spans::{
    SPAN_FLAG_OVERFLOW_WRAP, SPAN_FLAG_TEXT_WRAP, SpanInput, SpanStyleMetrics,
};
use super::super::super::unicode::Whitespace;
use super::super::super::{
    Alignment, AlignmentOptions, AnalysisMode, BaseDirection, BidiLevel, BreakReason,
    EngineScratch, FamilyStack, FontMetrics, InlineBox, InlineBoxKind,
};
use super::super::{
    BreakParams, BreakerScratch, BrokenParagraph, LineConstraint, PendingItem,
    intact_atom_boundaries,
};
use super::{IsolateCursor, apply_line_l1, last_isolate_visits, slice_advance};

const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");

struct Harness {
    collection: FontCollection,
    scratch: EngineScratch,
    inter_id: FamilyId,
}

impl Harness {
    fn new() -> Self {
        let mut collection = FontCollection::new();
        collection.register_fonts(FontBlob::from_static(INTER_REG), None);
        let inter_id = collection.family_id("Inter").expect("Inter registered");
        collection.set_generic_families(GenericFamily::SansSerif, [inter_id]);
        Self { collection, scratch: EngineScratch::new(), inter_id }
    }

    fn shape(
        &mut self,
        text: &str,
        inline_boxes: &[InlineBox],
        base_dir: BaseDirection,
    ) -> Arc<ShapedParagraph> {
        let span = SpanInput::plain(FamilyStack::from_slice(&[self.inter_id]), 14.0);
        self.scratch.shape_paragraph(
            text,
            &span,
            &[],
            inline_boxes,
            &[],
            base_dir,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            true,
            &self.collection,
        )
    }

    fn rebreak(&mut self, target: &mut BrokenParagraph, shaped: Arc<ShapedParagraph>, width: f32) {
        let params = BreakParams { max_width: Some(width), ..BreakParams::default() };
        self.scratch.rebreak_into(target, shaped, &params);
    }
}

fn reference_has_unclosed_isolate(events: &[(u32, i8)], logical_items: &[PendingItem]) -> bool {
    if events.is_empty() {
        return false;
    }
    let Some(last_c) = logical_items
        .iter()
        .filter_map(|&it| match it {
            PendingItem::Text { cluster_end, .. } => Some(cluster_end),
            PendingItem::Box { .. } => None,
        })
        .max()
    else {
        return false;
    };
    let end = events.partition_point(|&(ci, _)| ci < last_c);
    let mut depth: usize = 0;
    for &(_, delta) in &events[..end] {
        if delta > 0 {
            depth += 1;
        } else {
            depth = depth.saturating_sub(1);
        }
    }
    depth > 0
}

fn reference_apply_line_l1(
    shaped: &ShapedParagraph,
    logical_items: &mut Vec<PendingItem>,
    para_level: BidiLevel,
    is_wrapped: bool,
) -> bool {
    if is_wrapped && reference_has_unclosed_isolate(&shaped.isolate_events, logical_items) {
        return logical_items.iter().any(|it| match *it {
            PendingItem::Text { bidi_level, .. } | PendingItem::Box { bidi_level, .. } => {
                bidi_level.to_u8() != 0
            }
        });
    }
    let mut committed: Option<(usize, u32)> = None;
    'scan: for i in (0..logical_items.len()).rev() {
        match logical_items[i] {
            PendingItem::Box { .. } => break 'scan,
            PendingItem::Text { cluster_start, cluster_end, .. } => {
                let mut cur = cluster_end;
                while cur > cluster_start {
                    let prev = cur - 1;
                    match shaped.l1_class(prev as usize) {
                        L1Class::Resettable => {
                            committed = Some((i, prev));
                            cur = prev;
                        }
                        L1Class::X9Transparent => cur = prev,
                        L1Class::Other => break 'scan,
                    }
                }
            }
        }
    }
    if let Some((commit_idx, split_cluster)) = committed {
        for item in &mut logical_items[(commit_idx + 1)..] {
            if let PendingItem::Text { bidi_level, .. } = item {
                *bidi_level = para_level;
            }
        }
        if let PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level } =
            logical_items[commit_idx]
            && bidi_level != para_level
        {
            if split_cluster == cluster_start {
                logical_items[commit_idx] =
                    PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level: para_level };
            } else {
                logical_items[commit_idx] = PendingItem::Text {
                    run_idx,
                    cluster_start,
                    cluster_end: split_cluster,
                    bidi_level,
                };
                logical_items.insert(
                    commit_idx + 1,
                    PendingItem::Text {
                        run_idx,
                        cluster_start: split_cluster,
                        cluster_end,
                        bidi_level: para_level,
                    },
                );
            }
        }
    }
    logical_items.iter().any(|it| match *it {
        PendingItem::Text { bidi_level, .. } | PendingItem::Box { bidi_level, .. } => {
            bidi_level.to_u8() != 0
        }
    })
}

fn pending_key(it: PendingItem) -> (u8, u32, u32, u32, u8) {
    match it {
        PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level } => {
            (0, run_idx, cluster_start, cluster_end, bidi_level.to_u8())
        }
        PendingItem::Box { box_idx, span_id, bidi_level, width } => {
            (1, box_idx, span_id, width.to_bits(), bidi_level.to_u8())
        }
    }
}

fn reconstruct_pre_l1_items(broken: &BrokenParagraph, line_idx: usize) -> Vec<PendingItem> {
    let shaped = &broken.shaped;
    let mut tagged: Vec<(usize, u32, PendingItem)> = Vec::new();
    for vi in &broken.items[broken.line_item_range(line_idx)] {
        if vi.is_inline_box() {
            let box_idx = vi.index;
            let sb = shaped.inline_boxes[box_idx as usize];
            let pos = shaped
                .logical_items
                .iter()
                .position(|&li| matches!(li, LogicalItem::InlineBox(bi) if bi == box_idx))
                .expect("inline box present in logical_items");
            tagged.push((
                pos,
                0,
                PendingItem::Box {
                    box_idx,
                    span_id: sb.span_id,
                    bidi_level: sb.bidi_level,
                    width: sb.inline_box.width,
                },
            ));
        } else {
            let sl = broken.glyph_slices[vi.index as usize];
            let run = &shaped.runs[sl.run_index as usize];
            let pos = shaped
                .logical_items
                .iter()
                .position(|&li| matches!(li, LogicalItem::TextRun(ri) if ri == sl.run_index))
                .expect("text run present in logical_items");
            tagged.push((
                pos,
                sl.cluster_start,
                PendingItem::Text {
                    run_idx: sl.run_index,
                    cluster_start: sl.cluster_start,
                    cluster_end: sl.cluster_end,
                    bidi_level: run.bidi_level,
                },
            ));
        }
    }
    tagged.sort_by_key(|&(pos, cs, _)| (pos, cs));
    let mut merged: Vec<PendingItem> = Vec::with_capacity(tagged.len());
    for (_, _, item) in tagged {
        if let (
            Some(PendingItem::Text { run_idx: pr, cluster_end: pe, .. }),
            PendingItem::Text { run_idx: nr, cluster_start: ns, cluster_end: ne, .. },
        ) = (merged.last_mut(), item)
            && *pr == nr
            && *pe == ns
        {
            *pe = ne;
            continue;
        }
        merged.push(item);
    }
    merged
}

fn assert_broken_matches_oracle(case: &str, broken: &BrokenParagraph) {
    let shaped = &broken.shaped;
    assert!(
        last_isolate_visits() <= shaped.isolate_events.len(),
        "[{case}] live rebreak visits {} exceeded E={}",
        last_isolate_visits(),
        shaped.isolate_events.len(),
    );

    let mut cursor = IsolateCursor::default();
    for li in 0..broken.line_count() {
        let pre = reconstruct_pre_l1_items(broken, li);
        let para_level = shaped.paragraph_level_at_byte(broken.line_byte_ranges[li].0);
        let is_wrapped =
            matches!(broken.lines[li].break_reason(), BreakReason::Regular | BreakReason::Emergency);

        let mut cursor_items = pre.clone();
        let mut oracle_items = pre;
        let cursor_reorder =
            apply_line_l1(shaped, &mut cursor_items, para_level, is_wrapped, &mut cursor);
        let oracle_reorder = reference_apply_line_l1(shaped, &mut oracle_items, para_level, is_wrapped);

        assert_eq!(cursor_reorder, oracle_reorder, "[{case}] line {li} reorder flag mismatch");
        let ck: Vec<_> = cursor_items.iter().copied().map(pending_key).collect();
        let ok: Vec<_> = oracle_items.iter().copied().map(pending_key).collect();
        assert_eq!(ck, ok, "[{case}] line {li} post-L1 items mismatch");

        if oracle_reorder && oracle_items.len() > 1 {
            reorder_visual(&mut oracle_items, |it| match *it {
                PendingItem::Text { bidi_level, .. } | PendingItem::Box { bidi_level, .. } => bidi_level,
            });
        }
        let actual_vis: Vec<_> = broken.items[broken.line_item_range(li)]
            .iter()
            .map(|vi| {
                if vi.is_inline_box() {
                    (1_u8, vi.index, 0_u32, 0_u32, vi.bidi_level().to_u8())
                } else {
                    let sl = broken.glyph_slices[vi.index as usize];
                    (0_u8, sl.run_index, sl.cluster_start, sl.cluster_end, vi.bidi_level().to_u8())
                }
            })
            .collect();
        let expected_vis: Vec<_> = oracle_items
            .iter()
            .map(|&it| match it {
                PendingItem::Box { box_idx, bidi_level, .. } => (1_u8, box_idx, 0, 0, bidi_level.to_u8()),
                PendingItem::Text { run_idx, cluster_start, cluster_end, bidi_level } => {
                    (0_u8, run_idx, cluster_start, cluster_end, bidi_level.to_u8())
                }
            })
            .collect();
        assert_eq!(actual_vis, expected_vis, "[{case}] line {li} live visual items mismatch");
    }
    assert!(
        cursor.visits <= shaped.isolate_events.len(),
        "[{case}] cursor visits {} exceeded E={}",
        cursor.visits,
        shaped.isolate_events.len(),
    );
}

#[test]
fn rebreak_isolate_visits_stay_linear_across_widths() {
    let mut h = Harness::new();
    let mut broken = BrokenParagraph::empty();
    for reps in [1024_usize, 4096_usize] {
        let text = "Item A \u{2066}USD 45.00\u{2069} • Order No. 241 ".repeat(reps);
        let shaped = h.shape(&text, &[], BaseDirection::Auto);
        let expected_events = reps * 2;
        assert_eq!(shaped.isolate_events.len(), expected_events, "reps={reps}");

        for width in [320.0_f32, 176.0, 504.0, 176.0, 320.0] {
            h.rebreak(&mut broken, Arc::clone(&shaped), width);
            let visits = last_isolate_visits();
            assert!(broken.line_count() > 1, "reps={reps} width={width} must wrap");
            assert!(
                visits > 0 && visits <= shaped.isolate_events.len(),
                "reps={reps} width={width}: expected 0 < visits <= {}, got {visits}",
                shaped.isolate_events.len(),
            );
        }
    }
}

#[test]
fn parity_nested_isolates_excess_pdi_and_mixed_rtl() {
    let mut h = Harness::new();
    let mut broken = BrokenParagraph::empty();

    let cases: &[(&str, &str, BaseDirection, &[f32])] = &[
        (
            "nested-lri-rli-fsi-3plus-lines",
            "Lead \u{2066}outer one two \u{2067}middle three four \u{2068}inner five six seven eight\u{2069} nine ten\u{2069} eleven twelve\u{2069} tail",
            BaseDirection::Auto,
            &[64.0, 96.0, 132.0, 180.0],
        ),
        (
            "excess-pdi-saturating-sub",
            "Prefix \u{2069}\u{2069} alpha beta \u{2066}gamma delta epsilon zeta eta\u{2069} theta iota",
            BaseDirection::Ltr,
            &[68.0, 108.0, 160.0],
        ),
        (
            "rtl-hebrew-arabic-currency-trailing-ws-rtl",
            "שלום \u{2066}USD 45.00\u{2069}   مرحبا بالعالم \u{2066}EUR 128.50   \u{2069}   שלום עולם ",
            BaseDirection::Rtl,
            &[72.0, 112.0, 148.0, 180.0],
        ),
        (
            "rtl-hebrew-arabic-currency-trailing-ws-auto",
            "مرحبا \u{2066}USD 19.99   \u{2069}   שלום \u{2066}GBP 84.00\u{2069}   بالعالم مرحبا שלום   ",
            BaseDirection::Auto,
            &[72.0, 104.0, 136.0, 168.0],
        ),
    ];

    for &(name, text, dir, widths) in cases {
        let shaped = h.shape(text, &[], dir);
        assert!(!shaped.isolate_events.is_empty(), "[{name}] expected isolate events");
        for &width in widths {
            h.rebreak(&mut broken, Arc::clone(&shaped), width);
            assert!(broken.line_count() >= 2, "[{name}] w={width} expected multi-line wrap");
            assert_broken_matches_oracle(&format!("{name}@w={width}"), &broken);
        }
    }
}

#[test]
fn parity_unclosed_isolate_across_soft_explicit_empty_and_inline_box_lines() {
    let mut h = Harness::new();
    let mut broken = BrokenParagraph::empty();
    let prefix = "Start \u{2066}alpha beta gamma ";
    let suffix = "delta epsilon\n\nzeta eta theta\niota kappa\u{2069} omega\n";
    let text = format!("{prefix}{suffix}");
    let box_at = prefix.len();
    let inline_boxes = [InlineBox::new(1, box_at, 140.0, 16.0)];
    let shaped = h.shape(&text, &inline_boxes, BaseDirection::Auto);

    let mut saw_box_only_line = false;
    let mut saw_empty_line = false;
    for width in [88.0_f32, 110.0, 148.0] {
        h.rebreak(&mut broken, Arc::clone(&shaped), width);
        for li in 0..broken.line_count() {
            let range = broken.line_item_range(li);
            if range.is_empty() {
                saw_empty_line = true;
            } else if broken.items[range].iter().all(|vi| vi.is_inline_box()) {
                saw_box_only_line = true;
            }
        }
        assert_broken_matches_oracle(&format!("inline-box-empty@w={width}"), &broken);
    }
    assert!(saw_box_only_line, "expected at least one inline-box-only line inside unclosed isolate");
    assert!(saw_empty_line, "expected at least one empty line inside unclosed isolate");
}

#[test]
fn cursor_non_monotonic_backward_queries_and_empty_lines_match_oracle() {
    let events: &[(u32, i8)] = &[(1, -1), (2, -1), (4, 1), (7, 1), (10, -1), (14, -1), (18, 1)];
    let mut cursor = IsolateCursor::default();
    let empty_slice: &[PendingItem] = &[];
    let box_only = [PendingItem::Box { box_idx: 0, span_id: 0, bidi_level: BidiLevel::new(0), width: 24.0 }];
    let text_item = |end: u32| {
        [PendingItem::Text { run_idx: 0, cluster_start: 0, cluster_end: end, bidi_level: BidiLevel::new(0) }]
    };

    // Empty events always return false without visiting.
    let probe_10 = text_item(10);
    assert!(!cursor.has_unclosed(&[], &probe_10));
    assert_eq!(cursor.visits, 0);

    // Forward -> empty & box-only (zero state mutation) -> exact boundary -> backward rewinds -> forward.
    let probes: &[Option<u32>] = &[
        Some(3),  // after excess PDIs (depth 0)
        Some(5),  // inside first LRI (depth 1)
        None,     // empty & box-only lines must return false without mutating (next_event, depth)
        Some(7),  // exact boundary ci == last_c (still depth 1, second LRI at 7 not consumed yet)
        Some(8),  // inside nested LRI (depth 2)
        Some(15), // both closed (depth 0)
        Some(12), // backward rewind across consumed (14, -1) -> depth 1
        Some(11), // backward within gap (10 < 11 < 12), no rewind needed -> still depth 1
        Some(2),  // backward rewind into excess PDI prefix -> depth 0
        Some(19), // forward past final unclosed LRI -> depth 1
        Some(4),  // backward rewind to exact start boundary of first LRI -> depth 0
    ];

    for (step, &probe) in probes.iter().enumerate() {
        if let Some(end) = probe {
            let text_buf = text_item(end);
            let got = cursor.has_unclosed(events, &text_buf);
            let want = reference_has_unclosed_isolate(events, &text_buf);
            assert_eq!(got, want, "step {step} end={end} mismatch");
        } else {
            let saved = (cursor.next_event, cursor.depth, cursor.visits);
            assert!(!cursor.has_unclosed(events, empty_slice), "step {step} empty slice");
            assert_eq!((cursor.next_event, cursor.depth, cursor.visits), saved);
            assert!(!cursor.has_unclosed(events, &box_only), "step {step} box-only slice");
            assert_eq!((cursor.next_event, cursor.depth, cursor.visits), saved);
        }
    }
}

fn assert_text_advances_match_slice(case: &str, broken: &BrokenParagraph) {
    let shaped = &broken.shaped;
    for li in 0..broken.line_count() {
        let mut expected_x = 0.0_f32;
        for vi in &broken.items[broken.line_item_range(li)] {
            assert_eq!(vi.x.to_bits(), expected_x.to_bits(), "[{case}] line {li} visual x mismatch");
            if !vi.is_inline_box() {
                let sl = broken.glyph_slices[vi.index as usize];
                let want = slice_advance(shaped, sl.cluster_start as usize, sl.cluster_end as usize);
                assert_eq!(
                    vi.advance.to_bits(),
                    want.to_bits(),
                    "[{case}] line {li} slice {}..{} advance mismatch: got {} ({:#x}), want {} ({:#x})",
                    sl.cluster_start,
                    sl.cluster_end,
                    vi.advance,
                    vi.advance.to_bits(),
                    want,
                    want.to_bits(),
                );
            }
            expected_x += vi.advance;
        }
    }
}

fn mk_cluster(
    byte_start: u32,
    byte_len: u16,
    advance: f32,
    ws: Whitespace,
    soft_wrap: bool,
    ligature_cont: bool,
) -> ShapedCluster {
    ShapedCluster::new(byte_start, byte_len, advance, 0, 0, false, ws, soft_wrap, false, ligature_cont, true)
}

fn mk_run(
    cluster_start: u32,
    cluster_end: u32,
    byte_start: u32,
    byte_end: u32,
    bidi_level: BidiLevel,
    flags: u16,
) -> ShapedRun {
    ShapedRun {
        byte_start,
        byte_end,
        cluster_start,
        cluster_end,
        glyph_start: 0,
        glyph_end: 0,
        face_id: 0,
        span_id: 0,
        font_size: 14.0,
        advance: 0.0,
        mono_shift_px: 0.0,
        metrics_index: 0,
        coords_start: 0,
        coords_len: 0,
        bidi_level,
        synth_bold: false,
        flags,
    }
}

fn synthetic_shaped(
    text_len: u32,
    base_level: BidiLevel,
    runs: Vec<ShapedRun>,
    clusters: Vec<ShapedCluster>,
    cluster_style_indices: Vec<u32>,
    ligature_advances: Vec<(u32, f32)>,
    inline_boxes: Vec<ShapedInlineBox>,
    logical_items: Vec<LogicalItem>,
    span_count: usize,
) -> Arc<ShapedParagraph> {
    let run_count = runs.len();
    let metrics = SpanStyleMetrics {
        ascent: 11.2,
        descent: 2.8,
        over: 11.2,
        under: 2.8,
        baseline_offset: 0.0,
        letter_spacing: 0.0,
        word_spacing: 0.0,
    };
    let mut shaped = ShapedParagraph {
        text_len,
        base_level,
        quantize: true,
        has_notdef: false,
        runs,
        clusters,
        glyphs: Vec::new(),
        faces: vec![ShapedFace {
            blob: FontBlob::from_static(INTER_REG),
            index: 0,
            synthesis: Synthesis::default(),
            family: None,
        }],
        font_metrics: vec![FontMetrics::fallback(14.0)],
        normalized_coords: Vec::new(),
        span_metrics: vec![metrics; span_count],
        span_flags: vec![SPAN_FLAG_TEXT_WRAP; span_count],
        style_span_ids: (0..span_count as u32).collect(),
        run_style_indices: vec![0; run_count],
        para_base_levels: Vec::new(),
        isolate_events: Vec::new(),
        inline_boxes,
        logical_items,
        rare: ShapedRare { cluster_style_indices, ligature_advances, ..ShapedRare::default() }
            .into_non_empty_box(),
    };
    let advs: Vec<f32> = shaped
        .runs
        .iter()
        .map(|r| slice_advance(&shaped, r.cluster_start as usize, r.cluster_end as usize))
        .collect();
    for (r, adv) in shaped.runs.iter_mut().zip(advs) {
        r.advance = adv;
    }
    Arc::new(shaped)
}

#[test]
fn single_run_advance_parity_soft_emergency_char_cap_and_final() {
    let mut h = Harness::new();
    let mut broken = BrokenParagraph::empty();

    // Soft wrap (`Regular`) + final line (`None`) on single-run lines.
    let prose = h.shape("alpha beta gamma delta epsilon zeta eta theta", &[], BaseDirection::Ltr);
    h.rebreak(&mut broken, Arc::clone(&prose), 72.0);
    assert!(broken.lines.iter().any(|l| l.break_reason() == BreakReason::Regular));
    assert_eq!(broken.lines.last().unwrap().break_reason(), BreakReason::None);
    assert_text_advances_match_slice("soft-and-final", &broken);

    // Emergency wrap (`Emergency`) + final line (`None`).
    let word = h.shape("supercalifragilisticexpialidocious", &[], BaseDirection::Ltr);
    let emerg_params = BreakParams { max_width: Some(44.0), wrap_anywhere: true, ..BreakParams::default() };
    h.scratch.rebreak_into(&mut broken, Arc::clone(&word), &emerg_params);
    assert!(broken.lines.iter().any(|l| l.break_reason() == BreakReason::Emergency));
    assert_eq!(broken.lines.last().unwrap().break_reason(), BreakReason::None);
    assert_text_advances_match_slice("emergency-and-final", &broken);

    // Per-line `char_cap` (`Emergency`) + final line (`None`).
    h.scratch.rebreak_into_with(&mut broken, word, &BreakParams::default(), |_, _| LineConstraint {
        char_cap: Some(5),
        ..LineConstraint::default()
    });
    assert!(broken.line_count() >= 4);
    assert!(broken.lines.iter().any(|l| l.break_reason() == BreakReason::Emergency));
    assert_eq!(broken.lines.last().unwrap().break_reason(), BreakReason::None);
    assert_text_advances_match_slice("char-cap-and-final", &broken);
}

#[test]
fn single_run_advance_parity_explicit_newlines_and_special_floats() {
    let mut scratch = BreakerScratch::default();
    let mut broken = BrokenParagraph::empty();

    // Explicit `\n` and `\r\n` carrying synthetic non-zero (`0.25_f32`) newline cluster advances.
    let nl_clusters = vec![
        mk_cluster(0, 1, 6.25, Whitespace::None, false, false),
        mk_cluster(1, 1, 5.5, Whitespace::None, false, false),
        mk_cluster(2, 1, 0.25, Whitespace::Newline, false, false),
        mk_cluster(3, 1, 4.75, Whitespace::None, false, false),
        mk_cluster(4, 1, 7.125, Whitespace::None, false, false),
        mk_cluster(5, 2, 0.25, Whitespace::Newline, false, false),
        mk_cluster(7, 1, 3.3, Whitespace::None, false, false),
        mk_cluster(8, 1, 2.7, Whitespace::None, false, false),
    ];
    let nl_shaped = synthetic_shaped(
        9,
        BidiLevel::new(0),
        vec![mk_run(0, 8, 0, 9, BidiLevel::new(0), 0)],
        nl_clusters,
        vec![],
        vec![],
        vec![],
        vec![LogicalItem::TextRun(0)],
        1,
    );
    broken.rebreak_into(nl_shaped, &BreakParams::default(), &mut scratch);
    assert_eq!(broken.line_count(), 3);
    assert_eq!(broken.lines[0].break_reason(), BreakReason::Explicit);
    assert_eq!(broken.lines[1].break_reason(), BreakReason::Explicit);
    assert_eq!(broken.lines[2].break_reason(), BreakReason::None);
    assert_eq!(broken.items[broken.line_item_range(0)][0].advance.to_bits(), (6.25_f32 + 5.5_f32 + 0.25_f32).to_bits());
    assert_eq!(broken.items[broken.line_item_range(1)][0].advance.to_bits(), (4.75_f32 + 7.125_f32 + 0.25_f32).to_bits());
    assert_text_advances_match_slice("explicit-lf-crlf-nonzero-adv", &broken);

    // `-0.0_f32`, `0.0_f32`, and fractional non-associative advances.
    let float_cases: &[(&str, &[f32])] = &[
        ("neg-zero-only", &[-0.0_f32]),
        ("zero-and-neg-zero", &[0.0_f32, -0.0_f32, 0.0_f32]),
        ("fractional-mix", &[0.1_f32, 0.2_f32, 1.0_f32 / 3.0_f32, -0.0_f32, 0.0_f32, 0.000_976_562_5_f32, 0.3_f32]),
    ];
    for &(name, advs) in float_cases {
        let clusters: Vec<_> = advs
            .iter()
            .enumerate()
            .map(|(i, &a)| mk_cluster(i as u32, 1, a, Whitespace::None, i > 0, false))
            .collect();
        let n = clusters.len() as u32;
        let shaped = synthetic_shaped(
            n,
            BidiLevel::new(0),
            vec![mk_run(0, n, 0, n, BidiLevel::new(0), 0)],
            clusters,
            vec![],
            vec![],
            vec![],
            vec![LogicalItem::TextRun(0)],
            1,
        );
        broken.rebreak_into(Arc::clone(&shaped), &BreakParams::default(), &mut scratch);
        assert_text_advances_match_slice(name, &broken);
        broken.rebreak_into(shaped, &BreakParams { max_width: Some(0.35), ..BreakParams::default() }, &mut scratch);
        assert_text_advances_match_slice(&format!("{name}-wrapped"), &broken);
    }
}

#[test]
fn single_run_advance_parity_intact_and_split_ligatures() {
    let mut scratch = BreakerScratch::default();
    let mut broken = BrokenParagraph::empty();

    // Intact 2-cluster ligature (`12.25` != `5.5 + 6.0`) followed by trailing cluster.
    let intact = synthetic_shaped(
        3,
        BidiLevel::new(0),
        vec![mk_run(0, 3, 0, 3, BidiLevel::new(0), 0)],
        vec![
            mk_cluster(0, 1, 5.5, Whitespace::None, false, false),
            mk_cluster(1, 1, 6.0, Whitespace::None, false, true),
            mk_cluster(2, 1, 4.1, Whitespace::None, true, false),
        ],
        vec![],
        vec![(0, 12.25)],
        vec![],
        vec![LogicalItem::TextRun(0)],
        1,
    );
    assert!(intact_atom_boundaries(&intact, 0, 3));
    assert!(intact_atom_boundaries(&intact, 0, 2));
    broken.rebreak_into(Arc::clone(&intact), &BreakParams::default(), &mut scratch);
    assert_text_advances_match_slice("intact-ligature-single-line", &broken);
    broken.rebreak_into_with(intact, &BreakParams::default(), &mut scratch, |_, _| LineConstraint {
        char_cap: Some(2),
        ..LineConstraint::default()
    });
    assert_eq!(broken.line_count(), 2);
    assert_eq!(broken.items[broken.line_item_range(0)][0].advance.to_bits(), 12.25_f32.to_bits());
    assert_text_advances_match_slice("intact-ligature-char-cap", &broken);

    // 3-cluster ligature split across two runs (`0..2` and `2..3`): `cur.x` on run 0 uses
    // `ligature_advances` (`19.25`), while `slice_advance(0, 2)` sums per-cluster shares (`11.5`).
    let split = synthetic_shaped(
        3,
        BidiLevel::new(0),
        vec![mk_run(0, 2, 0, 2, BidiLevel::new(0), 0), mk_run(2, 3, 2, 3, BidiLevel::new(0), 0)],
        vec![
            mk_cluster(0, 1, 5.5, Whitespace::None, false, false),
            mk_cluster(1, 1, 6.0, Whitespace::None, false, true),
            mk_cluster(2, 1, 6.5, Whitespace::None, false, true),
        ],
        vec![],
        vec![(0, 19.25)],
        vec![],
        vec![LogicalItem::TextRun(0), LogicalItem::TextRun(1)],
        1,
    );
    assert!(!intact_atom_boundaries(&split, 0, 2));
    assert!(!intact_atom_boundaries(&split, 2, 3));
    broken.rebreak_into_with(split, &BreakParams::default(), &mut scratch, |_, _| LineConstraint {
        char_cap: Some(2),
        ..LineConstraint::default()
    });
    assert_eq!(broken.line_count(), 2);
    assert_eq!(broken.items[broken.line_item_range(0)][0].advance.to_bits(), (5.5_f32 + 6.0_f32).to_bits());
    assert_eq!(broken.items[broken.line_item_range(1)][0].advance.to_bits(), 6.5_f32.to_bits());
    assert_text_advances_match_slice("split-ligature-runs", &broken);
}

#[test]
fn single_run_advance_parity_l1_bidi_inline_boxes_and_multi_span() {
    let mut h = Harness::new();
    let mut scratch = BreakerScratch::default();
    let mut broken = BrokenParagraph::empty();

    // Mixed LTR/RTL `apply_line_l1` trailing-whitespace split on an otherwise single-run line.
    let l1_split = synthetic_shaped(
        5,
        BidiLevel::new(0),
        vec![mk_run(0, 5, 0, 5, BidiLevel::new(1), 0)],
        vec![
            mk_cluster(0, 1, 5.1, Whitespace::None, false, false),
            mk_cluster(1, 1, 6.2, Whitespace::None, false, false),
            mk_cluster(2, 1, 4.3, Whitespace::None, false, false),
            mk_cluster(3, 1, 3.5, Whitespace::Space, false, false),
            mk_cluster(4, 1, 3.5, Whitespace::Space, false, false),
        ],
        vec![],
        vec![],
        vec![],
        vec![LogicalItem::TextRun(0)],
        1,
    );
    broken.rebreak_into(l1_split, &BreakParams::default(), &mut scratch);
    assert_eq!(broken.line_item_range(0).len(), 2, "L1 must split trailing RTL whitespace");
    assert_text_advances_match_slice("l1-rtl-trailing-ws-split", &broken);

    let bidi = h.shape("hello שלום   world مرحبا   tail", &[], BaseDirection::Ltr);
    h.rebreak(&mut broken, bidi, 96.0);
    assert_text_advances_match_slice("mixed-ltr-rtl-real", &broken);

    // `OutOfFlow` (single text run reused) vs `InFlow` (box + run fallback) inline boxes.
    let mut out_box = InlineBox::new(1, 0, 30.0, 12.0);
    out_box.kind = InlineBoxKind::OutOfFlow;
    let in_box = InlineBox::new(2, 0, 24.0, 12.0);
    let mk_sb = |inline_box| ShapedInlineBox {
        inline_box,
        bidi_level: BidiLevel::new(0),
        span_id: 0,
        ascent: 10.0,
        descent: 2.0,
        baseline_offset: 0.0,
    };
    for (name, boxes, items, expected_vis_len) in [
        (
            "out-of-flow-inline-box",
            vec![mk_sb(out_box), mk_sb(out_box)],
            vec![LogicalItem::InlineBox(0), LogicalItem::TextRun(0), LogicalItem::InlineBox(1)],
            1_usize,
        ),
        (
            "in-flow-inline-box",
            vec![mk_sb(in_box)],
            vec![LogicalItem::InlineBox(0), LogicalItem::TextRun(0)],
            2_usize,
        ),
    ] {
        let shaped = synthetic_shaped(
            3,
            BidiLevel::new(0),
            vec![mk_run(0, 3, 0, 3, BidiLevel::new(0), 0)],
            vec![
                mk_cluster(0, 1, 5.25, Whitespace::None, false, false),
                mk_cluster(1, 1, 6.75, Whitespace::None, false, false),
                mk_cluster(2, 1, 4.125, Whitespace::None, false, false),
            ],
            vec![],
            vec![],
            boxes,
            items,
            1,
        );
        broken.rebreak_into(shaped, &BreakParams::default(), &mut scratch);
        assert_eq!(broken.line_item_range(0).len(), expected_vis_len, "[{name}] item count");
        assert_text_advances_match_slice(name, &broken);
    }

    // Multi-span run: single-style per wrapped line (reused) vs multi-style on one line (fallback),
    // for both LTR and RTL runs.
    for (dir_name, level) in [("ltr", BidiLevel::new(0)), ("rtl", BidiLevel::new(1))] {
        let multi = synthetic_shaped(
            5,
            level,
            vec![mk_run(0, 5, 0, 5, level, RUN_FLAG_HAS_MULTI_SPAN)],
            vec![
                mk_cluster(0, 1, 4.1, Whitespace::None, false, false),
                mk_cluster(1, 1, 5.2, Whitespace::None, false, false),
                mk_cluster(2, 1, 6.3, Whitespace::None, false, false),
                mk_cluster(3, 1, 7.4, Whitespace::None, false, false),
                mk_cluster(4, 1, 8.5, Whitespace::None, false, false),
            ],
            vec![0, 0, 0, 1, 1],
            vec![],
            vec![],
            vec![LogicalItem::TextRun(0)],
            2,
        );
        broken.rebreak_into_with(Arc::clone(&multi), &BreakParams::default(), &mut scratch, |_, _| {
            LineConstraint { char_cap: Some(3), ..LineConstraint::default() }
        });
        assert_eq!(broken.line_count(), 2);
        assert_eq!(broken.line_item_range(0).len(), 1);
        assert_eq!(broken.line_item_range(1).len(), 1);
        assert_text_advances_match_slice(&format!("multi-span-single-style-{dir_name}"), &broken);

        broken.rebreak_into(multi, &BreakParams::default(), &mut scratch);
        assert_eq!(broken.line_count(), 1);
        assert_eq!(broken.line_item_range(0).len(), 2);
        assert_text_advances_match_slice(&format!("multi-span-multi-style-{dir_name}"), &broken);
    }
}
#[test]
fn uniform_multi_span_explicit_reuse_and_ltr_l1_isolate_cursor_parity() {
    let mut h = Harness::new();
    let mut scratch = BreakerScratch::default();
    let mut fast_bp = BrokenParagraph::empty();
    let mut slow_bp = BrokenParagraph::empty();

    // 1. Uniform multi-span run takes the fast loop and matches forced slow-loop output bit-for-bit.
    let mk_uniform = || {
        synthetic_shaped(
            14,
            BidiLevel::new(0),
            vec![mk_run(0, 10, 0, 14, BidiLevel::new(0), RUN_FLAG_HAS_MULTI_SPAN)],
            vec![
                mk_cluster(0, 1, 5.0, Whitespace::None, false, false),
                mk_cluster(1, 1, 5.0, Whitespace::None, false, false),
                mk_cluster(2, 1, 3.0, Whitespace::Space, false, false),
                mk_cluster(3, 3, 2.0, Whitespace::OtherSpaceSeparator, true, false), // U+202F
                mk_cluster(6, 3, 0.0, Whitespace::None, true, false),                // U+200B
                mk_cluster(9, 1, 6.0, Whitespace::None, false, false),
                mk_cluster(10, 1, 6.0, Whitespace::None, false, false),
                mk_cluster(11, 1, 0.0, Whitespace::Newline, false, false),
                mk_cluster(12, 1, 4.5, Whitespace::None, false, false),
                mk_cluster(13, 1, 4.5, Whitespace::None, false, false),
            ],
            vec![0, 0, 0, 1, 1, 1, 1, 1, 0, 1],
            vec![],
            vec![],
            vec![LogicalItem::TextRun(0)],
            2,
        )
    };
    let uniform = mk_uniform();
    let mut forced_slow = mk_uniform();
    {
        let s = Arc::get_mut(&mut forced_slow).unwrap();
        s.span_flags.push(0); // disables `uniform_span_props` without altering spans 0..=1
        s.span_metrics.push(s.span_metrics[0]);
    }
    for max_width in [None, Some(10.0), Some(15.0), Some(30.0)] {
        let params = BreakParams { max_width, ..BreakParams::default() };
        fast_bp.rebreak_into(Arc::clone(&uniform), &params, &mut scratch);
        slow_bp.rebreak_into(Arc::clone(&forced_slow), &params, &mut scratch);
        assert_eq!(fast_bp.lines, slow_bp.lines, "max_width={max_width:?}: lines");
        assert_eq!(fast_bp.line_byte_ranges, slow_bp.line_byte_ranges, "max_width={max_width:?}: ranges");
        assert_eq!(fast_bp.items, slow_bp.items, "max_width={max_width:?}: items");
        assert_eq!(fast_bp.glyph_slices, slow_bp.glyph_slices, "max_width={max_width:?}: slices");
        assert_eq!(fast_bp.line_extras, slow_bp.line_extras, "max_width={max_width:?}: extras");
        assert_text_advances_match_slice("uniform-multi-span", &fast_bp);
    }

    // Non-uniform `span_flags` stays on the slow loop and keeps `overflow_wrap` effective.
    let mut diff_wrap = mk_uniform();
    Arc::get_mut(&mut diff_wrap).unwrap().span_flags[1] = SPAN_FLAG_TEXT_WRAP | SPAN_FLAG_OVERFLOW_WRAP;
    fast_bp.rebreak_into(diff_wrap, &BreakParams { max_width: Some(10.0), ..BreakParams::default() }, &mut scratch);
    assert!(fast_bp.lines.iter().any(|l| l.break_reason() == BreakReason::Emergency));
    assert_text_advances_match_slice("non-uniform-multi-span", &fast_bp);

    // 2. Explicit newline `can_reuse_line_x` (zero-advance newlines) + `align_line_range` guards.
    let multiline = h.shape("alpha beta\ngamma\r\ndelta\n", &[], BaseDirection::Ltr);
    h.rebreak(&mut fast_bp, multiline, 400.0);
    assert_eq!(fast_bp.lines[0].break_reason(), BreakReason::Explicit);
    assert_eq!(fast_bp.lines[1].break_reason(), BreakReason::Explicit);
    assert_eq!(fast_bp.lines[2].break_reason(), BreakReason::Explicit);
    assert_text_advances_match_slice("explicit-zero-adv", &fast_bp);

    let last_right = BreakParams {
        max_width: Some(400.0),
        alignment: Alignment::Start,
        alignment_options: AlignmentOptions { align_when_overflowing: false, last_line_alignment: Some(Alignment::Right) },
        ..BreakParams::default()
    };
    let mut int_single = synthetic_shaped(
        2, BidiLevel::new(0), vec![mk_run(0, 2, 0, 2, BidiLevel::new(0), 0)],
        vec![mk_cluster(0, 1, 5.0, Whitespace::None, false, false), mk_cluster(1, 1, 5.0, Whitespace::None, false, false)],
        vec![], vec![], vec![], vec![LogicalItem::TextRun(0)], 1,
    );
    Arc::get_mut(&mut int_single).unwrap().span_metrics[0] = SpanStyleMetrics { ascent: 10.0, descent: 2.0, over: 10.0, under: 2.0, ..SpanStyleMetrics::default() };
    fast_bp.rebreak_into(Arc::clone(&int_single), &last_right, &mut scratch);
    assert!(fast_bp.line_extras.first().is_some_and(|e| e.offset > 0.0));
    fast_bp.rebreak_into(int_single, &BreakParams { max_width: Some(400.0), alignment: Alignment::Left, ..BreakParams::default() }, &mut scratch);
    assert!(fast_bp.line_extras.is_empty());

    // 3. All-LTR `apply_line_l1` short-circuit still advances `isolate_cursor` across U+2066..=U+2069.
    let mut iso_shaped = synthetic_shaped(
        8, BidiLevel::new(0), vec![mk_run(0, 8, 0, 8, BidiLevel::new(0), 0)],
        vec![
            mk_cluster(0, 1, 5.0, Whitespace::None, false, false),
            mk_cluster(1, 1, 3.0, Whitespace::Space, false, false),
            mk_cluster(2, 1, 0.0, Whitespace::None, false, false),                // U+2066 LRI
            mk_cluster(3, 1, 2.0, Whitespace::OtherSpaceSeparator, false, false), // U+202F
            mk_cluster(4, 1, 3.0, Whitespace::Space, true, false),
            mk_cluster(5, 1, 0.0, Whitespace::None, false, false),                // U+200B
            mk_cluster(6, 1, 0.0, Whitespace::None, false, false),                // U+2069 PDI
            mk_cluster(7, 1, 5.0, Whitespace::None, false, false),
        ],
        vec![], vec![], vec![], vec![LogicalItem::TextRun(0)], 1,
    );
    Arc::get_mut(&mut iso_shaped).unwrap().isolate_events = vec![(2, 1), (6, -1)];
    let mut cursor = IsolateCursor::default();
    let lines = [
        vec![PendingItem::Text { run_idx: 0, cluster_start: 0, cluster_end: 4, bidi_level: BidiLevel::new(0) }],
        vec![PendingItem::Text { run_idx: 0, cluster_start: 4, cluster_end: 5, bidi_level: BidiLevel::new(2) }],
        vec![PendingItem::Text { run_idx: 0, cluster_start: 5, cluster_end: 8, bidi_level: BidiLevel::new(0) }],
    ];
    for (idx, line) in lines.iter().enumerate() {
        let (mut got, mut want) = (line.clone(), line.clone());
        assert_eq!(apply_line_l1(&iso_shaped, &mut got, BidiLevel::new(0), true, &mut cursor), reference_apply_line_l1(&iso_shaped, &mut want, BidiLevel::new(0), true), "l1 line {idx}");
        assert_eq!(got.iter().copied().map(pending_key).collect::<Vec<_>>(), want.iter().copied().map(pending_key).collect::<Vec<_>>(), "l1 line {idx} items");
    }
    assert_eq!(cursor.visits, 2);

    let real_iso = h.shape("prefix \u{2066}\u{202F}beta\u{200B}gamma\u{202F}\u{2069} tail", &[], BaseDirection::Ltr);
    h.rebreak(&mut fast_bp, real_iso, 48.0);
    assert!(last_isolate_visits() <= 2);
    assert_text_advances_match_slice("real-ltr-iso-nnbsp-zwsp", &fast_bp);
}
