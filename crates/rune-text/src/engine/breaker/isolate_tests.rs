//! Linear `O(E)` visit-count and oracle parity tests for [`IsolateCursor`].

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::GenericFamily;

use super::super::super::analyze::LineBreakConfig;
use super::super::super::bidi::reorder_visual;
use super::super::super::shaped::{L1Class, LogicalItem, ShapedParagraph};
use super::super::super::spans::SpanInput;
use super::super::super::{
    AnalysisMode, BaseDirection, BidiLevel, BreakReason, EngineScratch, FamilyStack, InlineBox,
};
use super::super::{BreakParams, BrokenParagraph, PendingItem};
use super::{IsolateCursor, apply_line_l1, last_isolate_visits};

const INTER_REG: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");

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
