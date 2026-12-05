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
    let up = flow.caret(break_byte, parley::layout::Affinity::Upstream, 1.5);
    let down = flow.caret(break_byte, parley::layout::Affinity::Downstream, 1.5);
    assert!(up.x0 as f32 <= c0.x + c0.col_width + 1.0, "upstream caret stays in col 0: {up:?}");
    assert!(down.x0 as f32 >= c1.x - 1.0, "downstream caret moves to col 1: {down:?}");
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
    let in_c0 = boxes.iter().filter(|(bb, _)| (bb.x1 as f32) <= gutter_lo + 0.5).count();
    let in_c1 = boxes.iter().filter(|(bb, _)| (bb.x0 as f32) >= gutter_hi - 0.5).count();
    assert!(in_c0 >= 1 && in_c1 >= 1, "expected boxes in both columns: {boxes:?}");
    for (bb, _) in &boxes {
        let bridges = (bb.x0 as f32) < gutter_lo - 0.5 && (bb.x1 as f32) > gutter_hi + 0.5;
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