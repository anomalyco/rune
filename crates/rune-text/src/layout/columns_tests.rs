//! Unit tests for multi-column text flow (`ColumnPolicy`, `TextColumns`, `ColumnLayout`,
//! `TextFlow::Columns`).

use super::*;
use crate::{
    Direction, PaintedDeco, TextFlow, TextHighlight, TextLayout, resolved_family_of,
};
use rune_core::color::Color;

const PROSE: &str = "One two three four five six seven eight nine ten eleven twelve thirteen \
fourteen fifteen sixteen seventeen eighteen nineteen twenty twenty-one twenty-two twenty-three \
twenty-four twenty-five twenty-six twenty-seven twenty-eight twenty-nine thirty.";

fn body() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

#[test]
fn text_columns_normalizes_count_gap_and_policy() {
    assert!(!TextColumns::SINGLE.is_active());
    assert_eq!(TextColumns::SINGLE.count(), 1);
    assert_eq!(TextColumns::SINGLE.gap(), 0.0);
    assert_eq!(TextColumns::SINGLE.column_policy(), ColumnPolicy::Balanced);

    assert_eq!(TextColumns::new(0, 24.0), TextColumns::SINGLE);
    assert_eq!(TextColumns::new(1, 24.0), TextColumns::SINGLE);
    assert_eq!(
        TextColumns::new(1, 24.0).policy(ColumnPolicy::Sequential),
        TextColumns::SINGLE
    );

    assert_eq!(TextColumns::new(2, -12.0).gap(), 0.0);
    assert_eq!(TextColumns::new(2, f32::NAN).gap(), 0.0);
    assert_eq!(TextColumns::new(2, f32::INFINITY).gap(), 0.0);
    assert_eq!(TextColumns::new(2, -0.0).hash_bits(), TextColumns::new(2, 0.0).hash_bits());

    let seq = TextColumns::new(3, 18.0).policy(ColumnPolicy::Sequential);
    assert!(seq.is_active());
    assert_eq!(seq.count(), 3);
    assert_eq!(seq.gap(), 18.0);
    assert_eq!(seq.column_policy(), ColumnPolicy::Sequential);
    assert_ne!(
        seq.hash_bits(),
        TextColumns::new(3, 18.0).policy(ColumnPolicy::Balanced).hash_bits()
    );
}

#[test]
fn partition_balanced_minimizes_tallest_column_and_front_loads_ties() {
    let even = vec![
        (0.0, 20.0),
        (20.0, 40.0),
        (40.0, 60.0),
        (60.0, 80.0),
    ];
    assert_eq!(partition_balanced(&even, 2), vec![0..2, 2..4]);

    let odd7: Vec<(f32, f32)> = (0..7).map(|i| (i as f32 * 20.0, (i + 1) as f32 * 20.0)).collect();
    assert_eq!(partition_balanced(&odd7, 2), vec![0..4, 4..7]);

    let five: Vec<(f32, f32)> = (0..5).map(|i| (i as f32 * 20.0, (i + 1) as f32 * 20.0)).collect();
    assert_eq!(partition_balanced(&five, 3), vec![0..2, 2..4, 4..5]);

    // Variable line heights: [30, 10, 10, 10, 30] -> optimal max = 50 (front-loaded 3 + 2).
    let var = vec![
        (0.0, 30.0),
        (30.0, 40.0),
        (40.0, 50.0),
        (50.0, 60.0),
        (60.0, 90.0),
    ];
    assert_eq!(partition_balanced(&var, 2), vec![0..3, 3..5]);

    // Single tall line followed by two short ones that fit together within the tall line's height.
    let tall = vec![(0.0, 40.0), (40.0, 55.0), (55.0, 70.0)];
    assert_eq!(partition_balanced(&tall, 3), vec![0..1, 1..3]);

    // Fractional 22.4 px lines (checks f32 subtraction drift).
    let frac: Vec<(f32, f32)> = (0..6).map(|i| (i as f32 * 22.4, (i + 1) as f32 * 22.4)).collect();
    assert_eq!(partition_balanced(&frac, 3), vec![0..2, 2..4, 4..6]);
}

#[test]
fn partition_sequential_fills_to_height_and_retains_overflow_in_last_column() {
    let lines: Vec<(f32, f32)> = (0..8).map(|i| (i as f32 * 20.0, (i + 1) as f32 * 20.0)).collect();

    // Unconstrained height keeps all lines in column 0.
    assert_eq!(partition_sequential(&lines, 2, None), Vec::from([0..8]));
    assert_eq!(partition_sequential(&lines, 2, Some(f32::INFINITY)), Vec::from([0..8]));

    // Exact fit: 5 lines = 100 px in col 0, remaining 3 in col 1.
    assert_eq!(partition_sequential(&lines, 2, Some(100.0)), vec![0..5, 5..8]);

    // All lines fit in col 0 when height is generous.
    assert_eq!(partition_sequential(&lines, 3, Some(200.0)), Vec::from([0..8]));

    // Overflow beyond N * cap stays in the final column (no dropped lines).
    assert_eq!(partition_sequential(&lines, 2, Some(60.0)), vec![0..3, 3..8]);

    // Tiny cap shorter than one line still places at least 1 line per earlier column.
    assert_eq!(partition_sequential(&lines, 3, Some(4.0)), vec![0..1, 1..2, 2..8]);
}

#[test]
fn layout_columns_balanced_and_sequential_geometry() {
    let mut ts = TextSystem::default();
    let cfg = TextColumns::new(2, 20.0);
    let cl = ts.layout_columns(PROSE, &[], body(), 1.0, Some(340.0), None, cfg, RichLayoutOptions::new());
    assert_eq!(cl.col_width, 160.0);
    assert_eq!(cl.gap_px, 20.0);
    assert_eq!(cl.column_count(), 2);
    assert!(!cl.is_rtl());

    let c0 = &cl.columns[0];
    let c1 = &cl.columns[1];
    assert_eq!(c0.x, 0.0);
    assert_eq!(c1.x, 180.0);
    assert_eq!(c0.lines.start, 0);
    assert_eq!(c0.lines.end, c1.lines.start);
    assert_eq!(c1.lines.end, cl.layout.len());
    assert!(c0.lines.len() >= c1.lines.len());
    assert!(c0.lines.len() - c1.lines.len() <= 1);
    assert!(TextFlow::Columns(&cl).height() < cl.layout.height());

    // Sequential with enough height for all lines puts everything in col 0.
    let seq_cfg = TextColumns::new(2, 20.0).policy(ColumnPolicy::Sequential);
    let tall = ts.layout_columns(PROSE, &[], body(), 1.0, Some(340.0), Some(cl.layout.height() + 40.0), seq_cfg, RichLayoutOptions::new());
    assert_eq!(tall.column_count(), 1);
    assert_eq!(tall.columns[0].lines, 0..tall.layout.len());

    // Sequential with a shorter height fills col 0 up to the cap and overflows the rest to col 1.
    let cap = 60.0; // 3 lines at lh=20
    let seq = ts.layout_columns(PROSE, &[], body(), 1.0, Some(340.0), Some(cap), seq_cfg, RichLayoutOptions::new());
    assert_eq!(seq.column_count(), 2);
    assert!(seq.columns[0].height <= cap + 0.5);
    assert_eq!(seq.columns[0].lines.end, seq.columns[1].lines.start);
    assert_eq!(seq.columns[1].lines.end, seq.layout.len());

    // resolved_family_of supports TextLayout::Columns.
    assert!(resolved_family_of(&TextLayout::Columns(cl.clone())).is_some());
}

#[test]
fn rtl_columns_progress_right_to_left() {
    let mut ts = TextSystem::default();
    let cfg = TextColumns::new(2, 24.0);
    let opts = RichLayoutOptions::new().direction(Direction::Rtl);
    let cl = ts.layout_columns(PROSE, &[], body(), 1.0, Some(344.0), None, cfg, opts);
    assert!(cl.is_rtl());
    assert_eq!(cl.column_count(), 2);
    assert_eq!(cl.col_width, 160.0);
    assert_eq!(cl.columns[0].x, 184.0, "RTL column 0 starts on the right");
    assert_eq!(cl.columns[1].x, 0.0, "RTL column 1 flows to the left");
}

#[test]
fn hit_testing_caret_and_vertical_navigation_across_columns() {
    let mut ts = TextSystem::default();
    let cfg = TextColumns::new(2, 24.0);
    let cl = ts.layout_columns(PROSE, &[], body(), 1.0, Some(344.0), None, cfg, RichLayoutOptions::new());
    let flow = TextFlow::Columns(&cl);
    assert!(flow.is_multi_column());

    let c0 = &cl.columns[0];
    let c1 = &cl.columns[1];
    let break_byte = c1.byte_range.start;

    // Click inside column 0 top line hits a byte inside column 0.
    let h0 = flow.hit(c0.x + 12.0, 10.0);
    assert!(h0.index < break_byte, "col 0 hit {} must be < break {break_byte}", h0.index);

    // Click inside column 1 top line hits a byte inside column 1.
    let h1 = flow.hit(c1.x + 12.0, 10.0);
    assert!(h1.index >= break_byte, "col 1 hit {} must be >= break {break_byte}", h1.index);

    // Clicking above column 1 clamps to column 1's first line (never byte 0 in col 0).
    let above_c1 = flow.hit(c1.x + 2.0, -20.0);
    assert!(above_c1.index >= break_byte, "above col 1 must stay in col 1, got {}", above_c1.index);

    // Gutter midpoint splits cleanly: left side hits col 0, right side hits col 1.
    let gutter_left = c0.x + c0.col_width + 4.0;
    let gutter_right = c1.x - 4.0;
    assert!(flow.hit(gutter_left, 10.0).index < break_byte);
    assert!(flow.hit(gutter_right, 10.0).index >= break_byte);

    // Caret at soft-wrapped column break respects Upstream (end of col 0) vs Downstream (start of col 1).
    let up = flow.caret(break_byte, crate::Affinity::Upstream, 1.5);
    let down = flow.caret(break_byte, crate::Affinity::Downstream, 1.5);
    assert!(up.x0 <= c0.x + c0.col_width + 1.0, "upstream caret stays in col 0: {up:?}");
    assert!(down.x0 >= c1.x - 1.0, "downstream caret moves to col 1: {down:?}");
    assert!(up.y0 > down.y0, "col 0 bottom line is below col 1 top line");

    // Moving down from the last line of column 0 crosses to the first line of column 1.
    let c0_last_start = cl.layout.get(c0.lines.end - 1).unwrap().text_range().start;
    let (next_byte, next_goal) = flow.move_line(c0_last_start, true, None).expect("cross to col 1");
    assert!(next_byte >= break_byte, "move down from col 0 bottom must enter col 1");
    assert!(next_goal >= c1.x - 1.0, "goal x translates into col 1");
    let (back_byte, back_goal) = flow.move_line(next_byte, false, Some(next_goal)).expect("back to col 0");
    assert!(back_byte < break_byte, "move up from col 1 top must return to col 0");
    assert!(back_goal <= c0.x + c0.col_width + 1.0, "goal x translates back into col 0");
}

#[test]
fn range_boxes_highlights_and_glyphs_stay_inside_their_column_never_bridging_gutter() {
    let mut ts = TextSystem::default();
    let cfg = TextColumns::new(2, 24.0);
    let span_end = PROSE.len();
    let spans = [Span::new(0, span_end).bg(Color { r: 0.2, g: 0.4, b: 0.8, a: 0.3 }, 2.0).underline(Color::WHITE)];
    let cl = ts.layout_columns(PROSE, &spans, body(), 1.0, Some(344.0), None, cfg, RichLayoutOptions::new());
    let flow = TextFlow::Columns(&cl);
    let c0 = &cl.columns[0];
    let c1 = &cl.columns[1];
    let gutter_lo = c0.x + c0.col_width;
    let gutter_hi = c1.x;

    // Range spanning the column break produces boxes in both columns and none overlapping the gutter.
    let break_byte = c1.byte_range.start;
    let a = break_byte.saturating_sub(10);
    let b = (break_byte + 10).min(PROSE.len());
    let boxes = flow.range_boxes(a, b, false);
    assert!(boxes.len() >= 2, "expected boxes on both sides of column break");
    let in_c0 = boxes.iter().filter(|(bb, _)| (bb.x1) <= gutter_lo + 0.5).count();
    let in_c1 = boxes.iter().filter(|(bb, _)| (bb.x0) >= gutter_hi - 0.5).count();
    assert!(in_c0 >= 1 && in_c1 >= 1, "expected boxes in both columns: {boxes:?}");
    for (bb, _) in &boxes {
        let bridges = (bb.x0) < gutter_lo - 0.5 && (bb.x1) > gutter_hi + 0.5;
        assert!(!bridges, "range box bridged column gutter: {bb:?}");
    }

    // Highlight spanning the break produces per-column PaintedDecos without bridging.
    let mut decos: Vec<PaintedDeco> = Vec::new();
    let hl = [TextHighlight::new(a..b, Color { r: 1.0, g: 0.9, b: 0.2, a: 0.5 })];
    ts.highlight_decorations_flow(flow, &hl, PROSE.len(), 1.0, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut decos);
    assert!(decos.len() >= 2);
    for d in &decos {
        let x0 = d.rect[0];
        let x1 = d.rect[0] + d.rect[2];
        assert!(!(x0 < gutter_lo - 1.0 && x1 > gutter_hi + 1.0), "highlight bridged gutter: {:?}", d.rect);
    }

    // Per-column glyph emission emits every glyph once (uncached == cached total count).
    let mut all_single = Vec::new();
    ts.glyphs_for_layout(&cl.layout, 1.0, [0.0, 0.0], false, &mut all_single);
    let mut col_direct = Vec::new();
    let mut col_cached = Vec::new();
    for piece in flow.pieces() {
        ts.glyphs_in_lines(piece.layout, piece.line_range(), [piece.x, piece.y], 1.0, false, &mut col_direct);
        ts.glyphs_in_lines_cached(
            piece.shared.unwrap(),
            piece.line_range(),
            [piece.x, piece.y],
            1.0,
            false,
            &mut col_cached,
        );
    }
    assert_eq!(col_direct.len(), all_single.len(), "direct per-column glyph count must match single layout");
    assert_eq!(col_cached.len(), all_single.len(), "cached per-column glyph count must match single layout");

    // Extent covers both columns.
    let (lo, hi) = flow.extent().expect("non-empty extent");
    assert!(lo <= 1.0 && hi > gutter_hi, "extent ({lo}, {hi}) must span both columns past {gutter_hi}");
}

#[test]
fn empty_and_single_line_columns_do_not_panic() {
    let mut ts = TextSystem::default();
    let cfg = TextColumns::new(3, 16.0);
    let empty = ts.layout_columns("", &[], body(), 1.0, Some(300.0), None, cfg, RichLayoutOptions::new());
    let flow = TextFlow::Columns(&empty);
    assert_eq!(flow.width(), 0.0);
    assert_eq!(flow.hit(50.0, 10.0).index, 0);

    let short = ts.layout_columns("Hi", &[], body(), 1.0, Some(300.0), None, cfg, RichLayoutOptions::new());
    assert_eq!(short.column_count(), 1);
    assert_eq!(short.columns[0].lines, 0..1);

    // Gap wider than total container clamps col_width to 0.0 without NaN or panic.
    let squeezed = ts.layout_columns("Alpha beta gamma", &[], body(), 1.0, Some(20.0), None, TextColumns::new(4, 30.0), RichLayoutOptions::new());
    assert_eq!(squeezed.col_width, 0.0);
    assert!(TextFlow::Columns(&squeezed).height().is_finite());
}

#[test]
fn text_columns_normalizes_orphans_widows_and_hash_bits() {
    assert_eq!(TextColumns::SINGLE.orphan_lines(), 1);
    assert_eq!(TextColumns::SINGLE.widow_lines(), 1);
    assert_eq!(TextColumns::SINGLE.hash_bits(), (1, 0, 0, 1, 1));

    // Single-column configs ignore orphans/widows and stay normalized to SINGLE.
    assert_eq!(TextColumns::new(0, 24.0).orphans(3).widows(4), TextColumns::SINGLE);
    assert_eq!(TextColumns::new(1, 24.0).orphans(3).widows(4), TextColumns::SINGLE);
    assert_eq!(TextColumns::SINGLE.orphans(2).widows(2), TextColumns::SINGLE);

    // Zero clamps to 1 on active configs.
    let base = TextColumns::new(2, 16.0);
    assert_eq!(base.orphan_lines(), 1);
    assert_eq!(base.widow_lines(), 1);
    assert_eq!(base.orphans(0).orphan_lines(), 1);
    assert_eq!(base.widows(0).widow_lines(), 1);
    assert_eq!(base.orphans(0).widows(0), base);
    assert_eq!(base.orphans(0).widows(0).hash_bits(), base.hash_bits());

    // Distinct orphans/widows values produce distinct hash_bits.
    let with_o = base.orphans(2);
    let with_w = base.widows(2);
    let with_both = base.orphans(2).widows(3);
    assert_eq!(with_o.orphan_lines(), 2);
    assert_eq!(with_o.widow_lines(), 1);
    assert_eq!(with_w.orphan_lines(), 1);
    assert_eq!(with_w.widow_lines(), 2);
    assert_eq!(with_both.orphan_lines(), 2);
    assert_eq!(with_both.widow_lines(), 3);
    assert_ne!(with_o.hash_bits(), base.hash_bits());
    assert_ne!(with_w.hash_bits(), base.hash_bits());
    assert_ne!(with_o.hash_bits(), with_w.hash_bits());
    assert_ne!(with_both.hash_bits(), with_o.hash_bits());
    assert_ne!(with_both.hash_bits(), with_w.hash_bits());
}

#[test]
fn orphans_and_widows_one_match_default_partitions_bit_for_bit() {
    let bounds: Vec<(f32, f32)> = (0..11).map(|i| (i as f32 * 20.0, (i + 1) as f32 * 20.0)).collect();
    let para = vec![
        (0, 3), (0, 3), (0, 3),
        (3, 7), (3, 7), (3, 7), (3, 7),
        (7, 11), (7, 11), (7, 11), (7, 11),
    ];
    for count in 1..=4 {
        assert_eq!(
            partition_balanced(&bounds, count),
            partition_balanced_constrained(&bounds, &para, count, 1, 1),
            "balanced parity for {count} columns"
        );
        for cap in [None, Some(40.0), Some(60.0), Some(100.0)] {
            assert_eq!(
                partition_sequential(&bounds, count, cap),
                partition_sequential_constrained(&bounds, &para, count, cap, 1, 1),
                "sequential parity for {count} columns at cap={cap:?}"
            );
        }
    }

    let mut ts = TextSystem::default();
    let text = format!("{PROSE}\n{PROSE}");
    for count in 1..=4 {
        for policy in [ColumnPolicy::Balanced, ColumnPolicy::Sequential] {
            let cap = (policy == ColumnPolicy::Sequential).then_some(80.0);
            let default_cfg = TextColumns::new(count, 16.0).policy(policy);
            let explicit_cfg = default_cfg.orphans(1).widows(1);
            let a = ts.layout_columns(&text, &[], body(), 1.0, Some(640.0), cap, default_cfg, RichLayoutOptions::new());
            let b = ts.layout_columns(&text, &[], body(), 1.0, Some(640.0), cap, explicit_cfg, RichLayoutOptions::new());
            assert_eq!(a.columns, b.columns, "layout parity for {count} cols ({policy:?})");
        }
    }
}

#[test]
fn constrained_partitions_enforce_orphans_widows_and_degrade_gracefully() {
    let lines = |n: usize| -> Vec<(f32, f32)> {
        (0..n).map(|i| (i as f32 * 20.0, (i + 1) as f32 * 20.0)).collect()
    };

    // Two paragraphs: [0..2] (2 lines) + [2..5] (3 lines).
    let two_para = vec![(0, 2), (0, 2), (2, 5), (2, 5), (2, 5)];
    let b5 = lines(5);
    // Unconstrained balanced front-loads 3 + 2, stranding 1 line of para 1 at bottom of col 0.
    assert_eq!(partition_balanced(&b5, 2), vec![0..3, 3..5]);
    // orphans(2) pushes para 1's first line to col 1 so para 1 starts cleanly in col 1.
    assert_eq!(partition_balanced_constrained(&b5, &two_para, 2, 2, 1), vec![0..2, 2..5]);
    // Sequential at 60px (3 lines) would take 0..3; orphans(2) pushes line 2 to col 1.
    assert_eq!(partition_sequential(&b5, 2, Some(60.0)), vec![0..3, 3..5]);
    assert_eq!(
        partition_sequential_constrained(&b5, &two_para, 2, Some(60.0), 2, 1),
        vec![0..2, 2..5]
    );

    // Single 5-line paragraph: widows(2) in Sequential at 80px (4 lines) pulls line 3 into col 1.
    let one_para5 = vec![(0, 5); 5];
    assert_eq!(partition_sequential(&b5, 2, Some(80.0)), vec![0..4, 4..5]);
    assert_eq!(
        partition_sequential_constrained(&b5, &one_para5, 2, Some(80.0), 1, 2),
        vec![0..3, 3..5]
    );
    // Balanced with widows(3) pulls line 2 into col 1 so col 1 starts with 3 lines.
    assert_eq!(
        partition_balanced_constrained(&b5, &one_para5, 2, 1, 3),
        vec![0..2, 2..5]
    );

    // Single 3-line paragraph under orphans(2) + widows(2):
    // Balanced keeps the 3-line paragraph whole when room permits.
    let b3 = lines(3);
    let one_para3 = vec![(0, 3); 3];
    assert_eq!(
        partition_balanced_constrained(&b3, &one_para3, 2, 2, 2),
        vec![0..3]
    );
    // Sequential under tight 40px (2 lines) falls back to orphans-first (0..2, 2..3), never empty.
    assert_eq!(
        partition_sequential_constrained(&b3, &one_para3, 2, Some(40.0), 2, 2),
        vec![0..2, 2..3]
    );
    // Sequential under ultra-tight 20px (1 line) falls back to max_end (0..1, 1..3), never empty.
    assert_eq!(
        partition_sequential_constrained(&b3, &one_para3, 2, Some(20.0), 2, 2),
        vec![0..1, 1..3]
    );
}

#[test]
fn layout_columns_orphans_widows_and_hit_testing_across_adjusted_breaks() {
    use crate::Affinity;

    let mut ts = TextSystem::default();
    let p0 = "Alpha beta gamma delta epsilon zeta eta theta.";
    let multi = format!("{p0}\n{PROSE} {PROSE}");

    // Shape once at col_w = 150px (max_width = 320, gap = 20, count = 2) to read exact paragraph bounds.
    let base_cfg = TextColumns::new(2, 20.0);
    let base = ts.layout_columns(&multi, &[], body(), 1.0, Some(320.0), None, base_cfg, RichLayoutOptions::new());
    let para = paragraph_bounds(&base.layout, base.layout.len());
    let n0 = para[0].1;
    assert!(n0 >= 2, "expected first paragraph to wrap to >= 2 lines, got {n0}");
    let clamped = 2 * n0 + 1;
    assert!(base.layout.len() >= clamped, "expected enough lines for clamped test");

    // 1. Balanced orphans(2): clamped to 2*n0 + 1 lines, unconstrained splits at n0 + 1 (1 orphan
    //    line of para 1 in col 0); orphans(2) moves the break to the paragraph boundary n0.
    let bal_default = ColumnLayout::build_clamped(base.layout.clone(), base_cfg, 1.0, Some(320.0), None, clamped);
    assert_eq!(bal_default.columns[0].lines, 0..(n0 + 1));
    assert_eq!(bal_default.columns[1].lines, (n0 + 1)..clamped);

    let bal_orphans = ColumnLayout::build_clamped(
        base.layout.clone(),
        base_cfg.orphans(2),
        1.0,
        Some(320.0),
        None,
        clamped,
    );
    assert_eq!(bal_orphans.column_count(), 2);
    assert_eq!(bal_orphans.columns[0].lines, 0..n0);
    assert_eq!(bal_orphans.columns[1].lines, n0..clamped);

    // 2. Sequential orphans(2): cap exactly fits n0 + 1 lines; orphans(2) pushes line n0 to col 1.
    let top0 = base.layout.get(0).unwrap().metrics().block_min_coord;
    let bot_n0 = base.layout.get(n0).unwrap().metrics().block_max_coord;
    let orphan_cap = bot_n0 - top0;
    let seq_cfg = base_cfg.policy(ColumnPolicy::Sequential);
    let seq_default = ColumnLayout::build_clamped(base.layout.clone(), seq_cfg, 1.0, Some(320.0), Some(orphan_cap), clamped);
    assert_eq!(seq_default.columns[0].lines, 0..(n0 + 1));

    let seq_orphans = ColumnLayout::build_clamped(
        base.layout.clone(),
        seq_cfg.orphans(2),
        1.0,
        Some(320.0),
        Some(orphan_cap),
        clamped,
    );
    assert_eq!(seq_orphans.column_count(), 2);
    assert_eq!(seq_orphans.columns[0].lines, 0..n0);
    assert_eq!(seq_orphans.columns[1].lines, n0..clamped);

    // 3. Sequential widows(2) on a single wrapped paragraph: cap leaving 1 widow line pulls a line
    //    into col 1 so col 1 starts with 2 lines.
    let single = ts.layout_columns(PROSE, &[], body(), 1.0, Some(320.0), None, base_cfg, RichLayoutOptions::new());
    let total = single.layout.len();
    assert!(total >= 4, "expected PROSE to wrap to >= 4 lines, got {total}");
    let s_top = single.layout.get(0).unwrap().metrics().block_min_coord;
    let s_bot = single.layout.get(total - 2).unwrap().metrics().block_max_coord;
    let widow_cap = s_bot - s_top;
    let seq_widow_default = ColumnLayout::build(single.layout.clone(), seq_cfg, 1.0, Some(320.0), Some(widow_cap));
    assert_eq!(seq_widow_default.columns[0].lines, 0..(total - 1));
    assert_eq!(seq_widow_default.columns[1].lines, (total - 1)..total);

    let seq_widow = ColumnLayout::build(single.layout.clone(), seq_cfg.widows(2), 1.0, Some(320.0), Some(widow_cap));
    assert_eq!(seq_widow.column_count(), 2);
    assert_eq!(seq_widow.columns[0].lines, 0..(total - 2));
    assert_eq!(seq_widow.columns[1].lines, (total - 2)..total);

    // 4. 3-line paragraph under orphans(2).widows(2): stays whole in Balanced and degrades cleanly
    //    without empty columns under tight Sequential max_height.
    let keep3_bal = ColumnLayout::build_clamped(
        single.layout.clone(),
        base_cfg.orphans(2).widows(2),
        1.0,
        Some(320.0),
        None,
        3,
    );
    assert_eq!(keep3_bal.column_count(), 1);
    assert_eq!(keep3_bal.columns[0].lines, 0..3);

    let tight_cap = single.layout.get(1).unwrap().metrics().block_max_coord - s_top;
    let keep3_seq = ColumnLayout::build_clamped(
        single.layout.clone(),
        seq_cfg.orphans(2).widows(2),
        1.0,
        Some(320.0),
        Some(tight_cap),
        3,
    );
    assert_eq!(keep3_seq.column_count(), 2);
    assert_eq!(keep3_seq.columns[0].lines, 0..2);
    assert_eq!(keep3_seq.columns[1].lines, 2..3);

    // 5. column_for_byte, hit-testing, and range_boxes remain continuous across adjusted breaks.
    for (label, cl, src) in [
        ("orphans-adjusted", &bal_orphans, multi.as_str()),
        ("widows-adjusted", &seq_widow, PROSE),
    ] {
        let c0 = &cl.columns[0];
        let c1 = &cl.columns[1];
        assert_eq!(c0.lines.end, c1.lines.start, "{label}: contiguous lines");
        assert_eq!(c0.byte_range.end, c1.byte_range.start, "{label}: contiguous bytes");
        let break_byte = c1.byte_range.start;

        for b in c0.byte_range.start..c0.byte_range.end {
            if src.is_char_boundary(b) {
                let col = cl.column_for_byte(b, Affinity::Downstream).expect("col 0 byte");
                assert_eq!(col.lines, c0.lines, "{label}: byte {b} should resolve to col 0");
            }
        }
        for b in c1.byte_range.start..c1.byte_range.end {
            if src.is_char_boundary(b) {
                let col = cl.column_for_byte(b, Affinity::Downstream).expect("col 1 byte");
                assert_eq!(col.lines, c1.lines, "{label}: byte {b} should resolve to col 1");
            }
        }

        let flow = TextFlow::Columns(cl);
        assert!(flow.hit(c0.x + 12.0, 10.0).index < break_byte, "{label}: col 0 hit");
        assert!(flow.hit(c1.x + 12.0, 10.0).index >= break_byte, "{label}: col 1 hit");

        let a = break_byte.saturating_sub(8);
        let b = (break_byte + 8).min(c1.byte_range.end);
        let boxes = flow.range_boxes(a, b, false);
        let gutter_lo = c0.x + c0.col_width;
        let gutter_hi = c1.x;
        let in_c0 = boxes.iter().filter(|(bb, _)| (bb.x1) <= gutter_lo + 0.5).count();
        let in_c1 = boxes.iter().filter(|(bb, _)| (bb.x0) >= gutter_hi - 0.5).count();
        assert!(in_c0 >= 1 && in_c1 >= 1, "{label}: expected boxes in both columns: {boxes:?}");
        for (bb, _) in &boxes {
            let bridges = (bb.x0) < gutter_lo - 0.5 && (bb.x1) > gutter_hi + 0.5;
            assert!(!bridges, "{label}: range box bridged gutter: {bb:?}");
        }
    }
}

#[test]
fn constrained_dp_solves_three_column_widows_and_non_greedy_heights() {
    // 1. 3-column widows: 5 equal-height lines, 3 columns, widows(2), 2-line (40px) budget.
    //    Greedy produces 2+1+2 (violating widows(2) on the middle column); DP finds 1+2+2.
    let eq5: Vec<(f32, f32)> = (0..5).map(|i| (i as f32 * 20.0, (i + 1) as f32 * 20.0)).collect();
    let para5 = vec![(0, 5); 5];
    assert_eq!(
        partition_sequential_constrained(&eq5, &para5, 3, Some(40.0), 1, 2),
        vec![0..1, 1..3, 3..5]
    );
    assert_eq!(
        partition_balanced_constrained(&eq5, &para5, 3, 1, 2),
        vec![0..1, 1..3, 3..5]
    );

    // 2. Non-greedy variable heights: [20, 20, 20, 30, 40, 40], 3 columns, orphans(2) + widows(2),
    //    80px budget. Greedy packs 0..3 (60px) and gets stuck (3+2+1 violates widows or 90px
    //    balanced); DP finds 2+2+2 ([0..2, 2..4, 4..6]) fitting strictly within 80px.
    let heights = [20.0f32, 20.0, 20.0, 30.0, 40.0, 40.0];
    let mut y = 0.0f32;
    let var6: Vec<(f32, f32)> = heights
        .iter()
        .map(|&h| {
            let pair = (y, y + h);
            y += h;
            pair
        })
        .collect();
    let para6 = vec![(0, 6); 6];
    let seq = partition_sequential_constrained(&var6, &para6, 3, Some(80.0), 2, 2);
    assert_eq!(seq, vec![0..2, 2..4, 4..6]);
    for col in &seq {
        assert!(span_height(&var6, col.start, col.end) <= 80.0);
    }
    let bal = partition_balanced_constrained(&var6, &para6, 3, 2, 2);
    assert_eq!(bal, vec![0..2, 2..4, 4..6]);
    for col in &bal {
        assert!(span_height(&var6, col.start, col.end) <= 80.0);
    }
}

#[test]
fn constrained_dp_caps_extreme_column_line_product_without_overflow_or_hang() {
    let n_over = 513usize;
    let bounds: Vec<(f32, f32)> = (0..n_over).map(|i| (i as f32 * 10.0, (i + 1) as f32 * 10.0)).collect();
    let para = vec![(0, n_over); n_over];
    assert!(n_over * n_over > MAX_CONSTRAINED_DP_CELLS);
    let mut scratch = DpScratch::default();
    assert!(DpRun::new(&mut scratch, &bounds, &para, n_over, 2, 2).is_none());
    assert!(DpRun::new(&mut scratch, &bounds, &para, 512, 2, 2).is_none());
    assert!(DpRun::new(&mut scratch, &bounds, &para, usize::MAX, 2, 2).is_none());
    assert!(DpRun::new(&mut scratch, &bounds, &para, 0, 2, 2).is_none());
    assert!(DpRun::new(&mut scratch, &[], &[], 2, 2, 2).is_none());

    assert_eq!(
        partition_sequential_constrained(&bounds, &para, n_over, Some(20.0), 2, 2),
        partition_sequential(&bounds, n_over, Some(20.0)),
    );
    assert_eq!(
        partition_balanced_constrained(&bounds, &para, n_over, 2, 2),
        partition_balanced(&bounds, n_over),
    );

    // Exact cap (512 * 512 == 262_144) remains eligible and reconstructs losslessly via `Vec<u32>`.
    let n_exact = 512usize;
    let para_exact = vec![(0, n_exact); n_exact];
    let exact = DpRun::new(&mut scratch, &bounds[..n_exact], &para_exact, n_exact + 1, 1, 1)
        .and_then(|mut dp| dp.solve(10.0, false, true))
        .expect("exact cap should run DP");
    assert_eq!(exact.len(), n_exact);
    assert_eq!(exact.first(), Some(&(0..1)));
    assert_eq!(exact.last(), Some(&((n_exact - 1)..n_exact)));
}

#[test]
fn column_layout_sanitizes_non_finite_scale_width_and_hit_x() {
    let cfg = TextColumns::new(3, 12.0);
    let zero_gap = TextColumns::new(2, 0.0);
    let huge_gap = TextColumns::new(3, f32::MAX);

    assert_eq!(ColumnLayout::column_width_for(None, cfg, 1.0), None);
    assert_eq!(ColumnLayout::column_width_for(Some(f32::INFINITY), cfg, 1.0), None);
    assert_eq!(ColumnLayout::column_width_for(Some(f32::INFINITY), TextColumns::SINGLE, 1.0), None);
    for w in [f32::NAN, f32::NEG_INFINITY, -20.0, 0.0] {
        assert_eq!(ColumnLayout::column_width_for(Some(w), cfg, 1.0), Some(0.0));
        assert_eq!(ColumnLayout::column_width_for(Some(w), TextColumns::SINGLE, 1.0), Some(0.0));
    }
    for bad_scale in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -4.0] {
        assert_eq!(ColumnLayout::column_width_for(Some(324.0), cfg, bad_scale), Some(100.0));
    }
    assert_eq!(ColumnLayout::column_width_for(Some(200.0), zero_gap, f32::INFINITY), Some(100.0));
    assert_eq!(ColumnLayout::column_width_for(Some(f32::MAX), huge_gap, f32::MAX), Some(0.0));

    let mut ts = TextSystem::default();
    let laid = ts.layout_rich(PROSE, &[], body(), 1.0, Some(180.0));
    let built_bad = ColumnLayout::build(laid.clone(), cfg, f32::NAN, Some(f32::INFINITY), None);
    assert_eq!(built_bad.gap_px, 12.0);
    assert_eq!(built_bad.col_width, laid.full_width());
    assert!(built_bad.width.is_finite() && built_bad.full_width.is_finite());

    let built_neg = ColumnLayout::build(laid.clone(), cfg, -2.0, Some(f32::NAN), None);
    assert_eq!(built_neg.gap_px, 12.0);
    assert_eq!(built_neg.col_width, 0.0);
    assert!(built_neg.width.is_finite() && built_neg.full_width.is_finite());

    let built_zero_inf = ColumnLayout::build(laid.clone(), zero_gap, f32::INFINITY, Some(200.0), None);
    assert_eq!(built_zero_inf.gap_px, 0.0);
    assert_eq!(built_zero_inf.col_width, 100.0);

    let built_huge = ColumnLayout::build(laid.clone(), huge_gap, f32::MAX, Some(f32::MAX), None);
    assert_eq!(built_huge.gap_px, f32::MAX);
    assert!(built_huge.col_width.is_finite() && built_huge.width.is_finite() && built_huge.full_width.is_finite());
    assert!(built_huge.columns.iter().all(|c| c.x.is_finite() && c.col_width.is_finite()));

    let ltr = ColumnLayout::build(laid, TextColumns::new(2, 16.0), 1.0, Some(400.0), None);
    assert_eq!(ltr.columns.len(), 2);
    assert!(ltr.columns[0].x < ltr.columns[1].x);
    assert_eq!(ltr.column_for_x(f32::NEG_INFINITY), Some(&ltr.columns[0]));
    assert_eq!(ltr.column_for_x(f32::INFINITY), Some(&ltr.columns[1]));
    assert_eq!(ltr.column_for_x(f32::NAN), Some(&ltr.columns[0]));

    let rtl = ts.layout_columns(
        PROSE,
        &[],
        body(),
        1.0,
        Some(344.0),
        None,
        TextColumns::new(2, 24.0),
        RichLayoutOptions::new().direction(Direction::Rtl),
    );
    assert_eq!(rtl.columns.len(), 2);
    assert!(rtl.columns[1].x < rtl.columns[0].x);
    assert_eq!(rtl.column_for_x(f32::NEG_INFINITY), Some(&rtl.columns[1]));
    assert_eq!(rtl.column_for_x(f32::INFINITY), Some(&rtl.columns[0]));
    assert_eq!(rtl.column_for_x(f32::NAN), Some(&rtl.columns[0]));
}

#[test]
fn column_entry_points_sanitize_invalid_scale_before_shaping() {
    let check = |label: &str, bad: f32, got: &ColumnLayout, want: &ColumnLayout| {
        assert!(
            got.col_width.is_finite()
                && got.gap_px.is_finite()
                && got.width.is_finite()
                && got.full_width.is_finite()
                && got.height.is_finite(),
            "{label} ({bad}): non-finite column layout bounds",
        );
        assert_eq!(got.col_width, want.col_width, "{label} ({bad}): col_width");
        assert_eq!(got.gap_px, want.gap_px, "{label} ({bad}): gap_px");
        assert_eq!(got.width, want.width, "{label} ({bad}): width");
        assert_eq!(got.full_width, want.full_width, "{label} ({bad}): full_width");
        assert_eq!(got.height, want.height, "{label} ({bad}): height");
        assert_eq!(got.columns, want.columns, "{label} ({bad}): columns");
        assert!(
            got.columns.iter().all(|c| {
                c.x.is_finite()
                    && c.y_offset.is_finite()
                    && c.col_width.is_finite()
                    && c.height.is_finite()
            }),
            "{label} ({bad}): non-finite column slice",
        );
        let glyphs = |cl: &ColumnLayout| {
            let mut out = Vec::new();
            for line in cl.layout.lines() {
                for run in line.glyph_runs() {
                    for g in run.positioned_glyphs() {
                        assert!(
                            g.x.is_finite() && g.y.is_finite() && g.advance.is_finite(),
                            "{label} ({bad}): non-finite glyph {g:?}",
                        );
                        out.push((g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()));
                    }
                }
            }
            out
        };
        let got_glyphs = glyphs(got);
        assert!(!got_glyphs.is_empty(), "{label} ({bad}): expected shaped glyphs");
        assert_eq!(got_glyphs, glyphs(want), "{label} ({bad}): glyphs");
    };

    let cfg = TextColumns::new(2, 20.0);
    let bad_scales = [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0.0, -2.0];

    let mut ts = TextSystem::default();
    let bad_cols = bad_scales.map(|s| {
        ts.layout_columns(PROSE, &[], body(), s, Some(340.0), None, cfg, RichLayoutOptions::new())
    });
    let want_cols =
        ts.layout_columns(PROSE, &[], body(), 1.0, Some(340.0), None, cfg, RichLayoutOptions::new());
    for (s, got) in bad_scales.into_iter().zip(&bad_cols) {
        check("layout_columns", s, got, &want_cols);
    }

    let mut ts_spec = TextSystem::default();
    let spec = TextInput::plain(PROSE, &[], body());
    let bad_spec = bad_scales.map(|s| {
        ts_spec.layout_text_columns(&spec, cfg, s, Some(340.0), Some(340.0), None, 0, Alignment::Start)
    });
    let want_spec =
        ts_spec.layout_text_columns(&spec, cfg, 1.0, Some(340.0), Some(340.0), None, 0, Alignment::Start);
    for (s, got) in bad_scales.into_iter().zip(&bad_spec) {
        check("layout_text_columns", s, got, &want_spec);
    }
}

#[test]
fn build_clamped_handles_inline_and_spilled_bounds_and_ranges() {
    let mut ts = TextSystem::default();
    let text = (0..40).map(|i| format!("Line {i}")).collect::<Vec<_>>().join("\n");
    let base = ts.layout_columns(
        &text,
        &[],
        body(),
        1.0,
        Some(400.0),
        None,
        TextColumns::SINGLE,
        RichLayoutOptions::new(),
    );
    assert_eq!(base.layout.len(), 40);
    assert_eq!(base.column_count(), 1);
    assert_eq!(base.columns[0].lines, 0..40);

    // Exercise the 32-line inline `bounds` boundary and heap spill (33, 40) across
    // inline single-column, inline multi-column (3), and >4-column (6) ranges.
    for (max_lines, expected_len) in [(32usize, 32usize), (33, 33), (0, 40)] {
        let single = ColumnLayout::build_clamped(
            base.layout.clone(),
            TextColumns::SINGLE,
            1.0,
            Some(400.0),
            None,
            max_lines,
        );
        assert_eq!(single.column_count(), 1);
        assert_eq!(single.columns[0].lines, 0..expected_len);

        let line_bounds: Vec<(f32, f32)> = (0..expected_len)
            .map(|li| {
                let m = base.layout.get(li).expect("line").metrics();
                (m.block_min_coord, m.block_max_coord.max(m.block_min_coord))
            })
            .collect();
        for col_count in [3usize, 6] {
            let built = ColumnLayout::build_clamped(
                base.layout.clone(),
                TextColumns::new(col_count, 12.0),
                1.0,
                Some(600.0),
                None,
                max_lines,
            );
            let got: Vec<Range<usize>> = built.columns.iter().map(|c| c.lines.clone()).collect();
            assert_eq!(got, partition_balanced(&line_bounds, col_count));
        }
    }

    // Sequential columns with no finite height cap stay in one column, even with orphans/widows.
    for cfg in [
        TextColumns::new(3, 12.0).policy(ColumnPolicy::Sequential),
        TextColumns::new(3, 12.0).policy(ColumnPolicy::Sequential).orphans(2).widows(2),
    ] {
        for cap in [None, Some(f32::INFINITY), Some(f32::NEG_INFINITY), Some(f32::NAN)] {
            let built = ColumnLayout::build(base.layout.clone(), cfg, 1.0, Some(600.0), cap);
            assert_eq!(built.column_count(), 1);
            assert_eq!(built.columns[0].lines, 0..40);
        }
    }
}

#[test]
fn dp_scratch_reuse_matches_fresh_runs_and_paragraph_bounds_matches_two_pass() {
    let uniform = |n: usize, h: f32| -> Vec<(f32, f32)> {
        (0..n).map(|i| (i as f32 * h, (i + 1) as f32 * h)).collect()
    };
    let mut scratch = DpScratch::default();

    // 1. Growing/shrinking inputs, constraint flips, and mixed reconstruct flags reuse capacity
    //    without leaving stale state, and defer allocating `next` until `reconstruct == true`.
    let b12 = uniform(12, 10.0);
    let p12 = vec![
        (0, 4), (0, 4), (0, 4), (0, 4),
        (4, 7), (4, 7), (4, 7),
        (7, 12), (7, 12), (7, 12), (7, 12), (7, 12),
    ];
    let (probe_miss, probe_hit) = {
        let mut dp = DpRun::new(&mut scratch, &b12, &p12, 3, 2, 2).expect("valid dp");
        (dp.solve(40.0, false, false), dp.solve(50.0, false, false))
    };
    assert_eq!(probe_miss, None);
    assert_eq!(probe_hit, Some(Vec::new()));
    assert_eq!(scratch.next.capacity(), 0);
    let mut caps_12 = [
        scratch.valid_start.capacity(),
        scratch.end_ok.capacity(),
        scratch.max_end.capacity(),
        scratch.prev_reach.capacity(),
        scratch.cur_reach.capacity(),
        scratch.prev_good.capacity(),
        scratch.prev_good_ok.capacity(),
    ];

    let b6 = uniform(6, 10.0);
    let p6 = vec![(0, 6); 6];
    let p1 = [(0usize, 1usize)];
    let cases = [
        (&b6[..], &p6[..], 3usize, 2usize, 2usize, 15.0f64, false, true),
        (&b6[..], &p6[..], 3, 2, 2, 20.0, false, true),
        (&b6[..], &p6[..], 2, 2, 3, 30.0, true, false),
        (&b12[..], &p12[..], 3, 2, 2, 50.0, false, true),
        (&b12[..], &p12[..], 4, 3, 2, 30.0, true, true),
        (&b12[..], &p12[..], 4, 1, 1, 30.0, false, true),
        (&b6[..1], &p1[..], 5, 2, 2, 10.0, false, true),
    ];
    for (b, p, cols, o, w, cap, overflow, rec) in cases {
        let reused = DpRun::new(&mut scratch, b, p, cols, o, w)
            .and_then(|mut dp| dp.solve(cap, overflow, rec));
        let mut fresh_scratch = DpScratch::default();
        let fresh = DpRun::new(&mut fresh_scratch, b, p, cols, o, w)
            .and_then(|mut dp| dp.solve(cap, overflow, rec));
        assert_eq!(reused, fresh);
    }
    let mut caps_end = [
        scratch.valid_start.capacity(),
        scratch.end_ok.capacity(),
        scratch.max_end.capacity(),
        scratch.prev_reach.capacity(),
        scratch.cur_reach.capacity(),
        scratch.prev_good.capacity(),
        scratch.prev_good_ok.capacity(),
    ];
    caps_12.sort_unstable();
    caps_end.sort_unstable();
    assert_eq!(caps_end, caps_12);
    assert!(scratch.next.capacity() >= 48);

    // 2. Large constrained balanced input across 1..=5 columns plus zero-height and cols >= n.
    let n = 120usize;
    let big_b = uniform(n, 16.0);
    let mut big_p = Vec::with_capacity(n);
    for i in 0..n {
        let ps = (i / 10) * 10;
        big_p.push((ps, (ps + 10).min(n)));
    }
    for cols in 1..=5 {
        let got = partition_balanced_constrained(&big_b, &big_p, cols, 2, 3);
        assert!(!got.is_empty() && got.len() <= cols);
        assert_eq!(got[0].start, 0);
        assert_eq!(got[got.len() - 1].end, n);
        for pair in got.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
            assert!(pair[0].start < pair[0].end);
        }
        for slice in &got {
            assert!(slice.start < slice.end);
            let (ps, pe) = big_p[slice.start];
            if slice.start > ps {
                assert!(pe - slice.start >= 3);
            }
            let (qs, qe) = big_p[slice.end - 1];
            if slice.end < qe {
                assert!(slice.end - qs >= 2);
            }
        }
    }
    let zero_b = vec![(5.0f32, 5.0f32); 4];
    let zero_p = vec![(0, 4); 4];
    assert_eq!(partition_balanced_constrained(&zero_b, &zero_p, 8, 2, 2), vec![0..4]);

    // 3. One-pass `paragraph_bounds` matches two-pass explicit-break scanning on real layouts.
    let mut ts = TextSystem::default();
    let samples = ["", "Solo", "Solo\n", "A\nB\n\nC", "A\nB\n\nC\n", PROSE];
    for text in samples {
        let laid = ts.layout_rich(text, &[], body(), 1.0, Some(120.0));
        for lc in [0, 1, laid.len() / 2, laid.len(), laid.len() + 2] {
            let explicit: Vec<bool> = (0..lc)
                .filter_map(|li| laid.get(li).map(|l| l.break_reason() == BreakReason::Explicit))
                .collect();
            let mut want = vec![(0usize, 0usize); explicit.len()];
            let mut ps = 0usize;
            while ps < explicit.len() {
                let mut pe = ps + 1;
                while pe < explicit.len() && !explicit[pe - 1] {
                    pe += 1;
                }
                want[ps..pe].fill((ps, pe));
                ps = pe;
            }
            assert_eq!(paragraph_bounds(&laid, lc), want, "text={text:?} lc={lc}");
        }
    }
}
