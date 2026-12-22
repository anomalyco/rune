//! Parity and invariant tests for [`CustomTextLayout`]'s monotonic binary-search indexing and
//! sorted `caret_x` lookup against the linear fallback paths.

use crate::{Affinity, BoundingBox};

use super::super::hit::{caret_x_on_line, caret_x_on_sorted_line};
use super::super::{CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, VisualCluster};
use super::{CustomTextLayout, LineOrder};

const AFFINITIES: [Affinity; 2] = [Affinity::Upstream, Affinity::Downstream];

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next_usize(items.len())]
    }
}

fn f32_same(a: f32, b: f32) -> bool {
    a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
}

fn bbox_same(a: BoundingBox, b: BoundingBox) -> bool {
    f32_same(a.x0, b.x0) && f32_same(a.y0, b.y0) && f32_same(a.x1, b.x1) && f32_same(a.y1, b.y1)
}

fn span_same(a: Option<(f32, f32)>, b: Option<(f32, f32)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((a0, a1)), Some((b0, b1))) => f32_same(a0, b0) && f32_same(a1, b1),
        _ => false,
    }
}

fn boxes_same(a: &[(BoundingBox, f32, usize)], b: &[(BoundingBox, f32, usize)]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|((ab, al, ai), (bb, bl, bi))| ai == bi && f32_same(*al, *bl) && bbox_same(*ab, *bb))
}

fn unindexed(layout: &CustomTextLayout) -> CustomTextLayout {
    let mut copy = layout.clone();
    copy.order = LineOrder { bytes: false, clusters: false, y: false };
    copy
}

fn make_line(
    bytes: std::ops::Range<usize>,
    end: LineEnd,
    top: f32,
    height: f32,
    advance: f32,
) -> MeasuredLine {
    MeasuredLine {
        bytes,
        end,
        top,
        height,
        baseline: top + height * 0.75,
        advance,
        full_advance: advance,
        clusters: Vec::new(),
        carets: Vec::new(),
    }
}

fn assert_layout_parity(
    indexed: &CustomTextLayout,
    linear: &CustomTextLayout,
    byte_queries: &[usize],
    y_queries: &[f32],
    range_pairs: &[(usize, usize)],
    band_pairs: &[(f32, f32)],
) {
    for &at in byte_queries {
        for side in AFFINITIES {
            assert_eq!(
                indexed.line_index_for_cursor(at, side),
                linear.line_index_for_cursor(at, side),
                "line_index_for_cursor({at}, {side:?})",
            );
            assert!(
                bbox_same(indexed.caret(at, side, 2.0), linear.caret(at, side, 2.0)),
                "caret({at}, {side:?})",
            );
            assert!(
                span_same(Some(indexed.line_bounds(at, side)), Some(linear.line_bounds(at, side))),
                "line_bounds({at}, {side:?})",
            );
            assert_eq!(
                indexed.line_edge_with_affinity(at, side, false),
                linear.line_edge_with_affinity(at, side, false),
                "line_edge start({at}, {side:?})",
            );
            assert_eq!(
                indexed.line_edge_with_affinity(at, side, true),
                linear.line_edge_with_affinity(at, side, true),
                "line_edge end({at}, {side:?})",
            );
            assert_eq!(
                indexed.visual_line(at, side),
                linear.visual_line(at, side),
                "visual_line({at}, {side:?})",
            );
        }
    }
    for &y in y_queries {
        assert_eq!(indexed.line_index_for_y(y), linear.line_index_for_y(y), "line_index_for_y({y})");
        let hi = indexed.hit(12.0, y);
        let hl = linear.hit(12.0, y);
        assert_eq!((hi.index, hi.side, hi.before), (hl.index, hl.side, hl.before), "hit({y})");
    }
    for &(a, b) in range_pairs {
        let ri = indexed.range_boxes_with_lines(a, b);
        let rl = linear.range_boxes_with_lines(a, b);
        assert!(boxes_same(&ri, &rl), "range_boxes_with_lines({a}, {b})");
        for line_px in [0.0f32, 16.0, -4.0, f32::NAN] {
            assert!(
                span_same(indexed.line_span(a, b, line_px), linear.line_span(a, b, line_px)),
                "line_span({a}, {b}, {line_px})",
            );
        }
    }
    for &(top, bottom) in band_pairs {
        assert_eq!(
            indexed.visible_byte_range(top, bottom),
            linear.visible_byte_range(top, bottom),
            "visible_byte_range({top}, {bottom})",
        );
    }
}

#[test]
fn monotonic_flags_accept_ordered_and_reject_violations() {
    let empty = CustomTextLayout::new(MeasuredText { lines: Vec::new() }, 1.0);
    assert_eq!(empty.order, LineOrder { bytes: true, clusters: true, y: true });

    let mut l0 = make_line(0..4, LineEnd::SoftWrap, -10.0, 10.0, 32.0);
    l0.carets = vec![
        CaretStop { byte: 0, side: CaretSide::Downstream, x: 0.0 },
        CaretStop { byte: 4, side: CaretSide::Upstream, x: 32.0 },
    ];
    l0.clusters = vec![
        VisualCluster { bytes: 0..2, x: 0.0..16.0 },
        VisualCluster { bytes: 2..4, x: 16.0..32.0 },
    ];
    let l1 = make_line(4..4, LineEnd::HardBreak, 0.0, 0.0, 0.0);
    let l2 = make_line(6..9, LineEnd::EndOfText, 4.0, 12.0, 24.0);
    let valid = CustomTextLayout::new(MeasuredText { lines: vec![l0, l1, l2] }, 2.0);
    assert_eq!(valid.order, LineOrder { bytes: true, clusters: true, y: true });
    assert_eq!(valid.clone().order, valid.order);

    let inv_bytes = CustomTextLayout::new(
        MeasuredText { lines: vec![make_line(5..2, LineEnd::EndOfText, 0.0, 10.0, 8.0)] },
        1.0,
    );
    assert_eq!(inv_bytes.order, LineOrder { bytes: false, clusters: true, y: true });

    let overlap_bytes = CustomTextLayout::new(
        MeasuredText {
            lines: vec![
                make_line(0..5, LineEnd::SoftWrap, 0.0, 10.0, 8.0),
                make_line(4..8, LineEnd::EndOfText, 10.0, 10.0, 8.0),
            ],
        },
        1.0,
    );
    assert_eq!(overlap_bytes.order, LineOrder { bytes: false, clusters: true, y: true });

    let mut unsorted_carets = make_line(0..6, LineEnd::EndOfText, 0.0, 10.0, 16.0);
    unsorted_carets.carets = vec![
        CaretStop { byte: 4, side: CaretSide::Downstream, x: 8.0 },
        CaretStop { byte: 2, side: CaretSide::Downstream, x: 4.0 },
    ];
    assert!(!CustomTextLayout::new(MeasuredText { lines: vec![unsorted_carets] }, 1.0).order.bytes);

    let mut oob_caret_hi = make_line(2..6, LineEnd::EndOfText, 0.0, 10.0, 16.0);
    oob_caret_hi.carets = vec![CaretStop { byte: 7, side: CaretSide::Downstream, x: 8.0 }];
    assert!(!CustomTextLayout::new(MeasuredText { lines: vec![oob_caret_hi] }, 1.0).order.bytes);

    let mut oob_caret_lo = make_line(2..6, LineEnd::EndOfText, 0.0, 10.0, 16.0);
    oob_caret_lo.carets = vec![CaretStop { byte: 1, side: CaretSide::Downstream, x: 0.0 }];
    assert!(!CustomTextLayout::new(MeasuredText { lines: vec![oob_caret_lo] }, 1.0).order.bytes);

    let mut overlap_clusters = make_line(0..6, LineEnd::EndOfText, 0.0, 10.0, 16.0);
    overlap_clusters.clusters = vec![
        VisualCluster { bytes: 0..4, x: 0.0..8.0 },
        VisualCluster { bytes: 3..6, x: 8.0..16.0 },
    ];
    assert_eq!(
        CustomTextLayout::new(MeasuredText { lines: vec![overlap_clusters] }, 1.0).order,
        LineOrder { bytes: true, clusters: false, y: true },
    );

    let bad_y_cases = [
        vec![
            make_line(0..2, LineEnd::SoftWrap, 0.0, 12.0, 8.0),
            make_line(2..4, LineEnd::EndOfText, 10.0, 12.0, 8.0),
        ],
        vec![make_line(0..2, LineEnd::EndOfText, 0.0, -1.0, 8.0)],
        vec![make_line(0..2, LineEnd::EndOfText, f32::NAN, 10.0, 8.0)],
        vec![make_line(0..2, LineEnd::EndOfText, 0.0, f32::INFINITY, 8.0)],
        vec![make_line(0..2, LineEnd::EndOfText, f32::NEG_INFINITY, 10.0, 8.0)],
        vec![make_line(0..2, LineEnd::EndOfText, 3.0e38, 3.0e38, 8.0)],
    ];
    for lines in bad_y_cases {
        assert_eq!(
            CustomTextLayout::new(MeasuredText { lines }, 1.0).order,
            LineOrder { bytes: true, clusters: true, y: false },
        );
    }
}

#[test]
fn edge_case_parity_empty_lines_gaps_affinities_and_special_floats() {
    let mut lines = vec![make_line(1..5, LineEnd::HardBreak, 0.0, 10.0, 32.0)];
    for i in 0..20usize {
        let end = if i == 11 { LineEnd::SoftWrap } else { LineEnd::HardBreak };
        let mut line = make_line(5..5, end, 10.0, 0.0, 0.0);
        if i == 15 {
            line.carets.push(CaretStop { byte: 5, side: CaretSide::Upstream, x: 99.0 });
        }
        lines.push(line);
    }
    lines.push(make_line(5..10, LineEnd::SoftWrap, 10.0, 12.0, 40.0));
    lines.push(make_line(14..18, LineEnd::EndOfText, 30.0, 12.0, 32.0));

    let indexed = CustomTextLayout::new(MeasuredText { lines }, 2.0);
    assert_eq!(indexed.order, LineOrder { bytes: true, clusters: true, y: true });
    let linear = unindexed(&indexed);

    let bytes = [0, 1, 2, 4, 5, 6, 10, 11, 13, 14, 17, 18, 25];
    let ys = [
        f32::NEG_INFINITY,
        -5.0,
        -0.0,
        0.0,
        9.5,
        10.0,
        10.5,
        22.0,
        26.0,
        30.0,
        50.0,
        f32::INFINITY,
        f32::NAN,
    ];
    let ranges = [(0, 0), (0, 1), (0, 5), (5, 5), (5, 6), (4, 6), (5, 10), (10, 14), (10, 15), (0, 30)];
    let bands = [
        (0.0, 0.0),
        (20.0, 20.0),
        (50.0, 20.0),
        (f32::NAN, 40.0),
        (20.0, f32::NAN),
        (f32::NAN, f32::NAN),
        (f32::NEG_INFINITY, f32::INFINITY),
        (100.0, 200.0),
    ];
    assert_layout_parity(&indexed, &linear, &bytes, &ys, &ranges, &bands);

    // Floating-point rounding tie-break in `line_index_for_y`: earliest tied index wins.
    let tie_lines: Vec<MeasuredLine> = (0..12usize)
        .map(|i| {
            let t = i as f32 * 1.0e-5;
            make_line(i..(i + 1), LineEnd::SoftWrap, t, 0.0, 8.0)
        })
        .collect();
    let tie_layout = CustomTextLayout::new(MeasuredText { lines: tie_lines }, 1.0);
    assert!(tie_layout.order.y);
    assert_eq!(tie_layout.line_index_for_y(1.0e10), unindexed(&tie_layout).line_index_for_y(1.0e10));

    // Monotonic `y` with non-monotonic `bytes` still narrows vertically and scans bytes accurately.
    let mixed_lines: Vec<MeasuredLine> = (0..12usize)
        .map(|i| {
            let start = if i == 6 { 0 } else { (12 - i) * 4 };
            make_line(start..(start + 3), LineEnd::HardBreak, i as f32 * 10.0, 10.0, 24.0)
        })
        .collect();
    let mixed = CustomTextLayout::new(MeasuredText { lines: mixed_lines }, 1.0);
    assert_eq!(mixed.order, LineOrder { bytes: false, clusters: true, y: true });
    let mixed_lin = unindexed(&mixed);
    for (top, bot) in [(0.0, 120.0), (25.0, 75.0), (60.0, 60.0), (200.0, 300.0)] {
        assert_eq!(mixed.visible_byte_range(top, bot), mixed_lin.visible_byte_range(top, bot));
    }

    // Near-`usize::MAX` saturating end in `visible_byte_range`.
    let mut max_lines: Vec<MeasuredLine> = (0..10usize)
        .map(|i| make_line(i..(i + 1), LineEnd::SoftWrap, i as f32 * 10.0, 10.0, 8.0))
        .collect();
    max_lines.push(make_line((usize::MAX - 2)..usize::MAX, LineEnd::EndOfText, 100.0, 10.0, 8.0));
    let max_layout = CustomTextLayout::new(MeasuredText { lines: max_lines }, 1.0);
    assert_eq!(max_layout.visible_byte_range(95.0, 120.0), Some((9, usize::MAX)));
}

#[test]
fn non_monotonic_fallback_preserves_linear_semantics() {
    let mut lines: Vec<MeasuredLine> = (0..12usize)
        .map(|i| make_line((i * 3)..(i * 3 + 5), LineEnd::SoftWrap, i as f32 * 8.0, 12.0, 20.0))
        .collect();
    lines[0].carets = (0..12usize)
        .rev()
        .map(|k| CaretStop {
            byte: k % 6,
            side: if k.is_multiple_of(2) { CaretSide::Upstream } else { CaretSide::Downstream },
            x: k as f32 * 2.0,
        })
        .collect();
    lines[0].clusters = vec![
        VisualCluster { bytes: 0..4, x: 0.0..10.0 },
        VisualCluster { bytes: 2..5, x: 10.0..20.0 },
    ];
    let layout = CustomTextLayout::new(MeasuredText { lines }, 1.5);
    assert_eq!(layout.order, LineOrder { bytes: false, clusters: false, y: false });
    let linear = unindexed(&layout);
    assert_layout_parity(
        &layout,
        &linear,
        &[0, 2, 3, 5, 10, 40],
        &[-1.0, 0.0, 10.0, 50.0, 200.0],
        &[(0, 5), (2, 12), (20, 40)],
        &[(0.0, 30.0), (40.0, 100.0)],
    );
}

#[test]
fn single_long_line_sorted_carets_and_clusters_parity() {
    let mut line = make_line(0..128, LineEnd::EndOfText, 0.0, 16.0, 256.0);
    for i in 0..32usize {
        let byte = i * 4;
        let x = if i == 10 { f32::NAN } else { i as f32 * 7.5 };
        line.carets.push(CaretStop { byte, side: CaretSide::Upstream, x });
        line.carets.push(CaretStop { byte, side: CaretSide::Downstream, x: i as f32 * 7.5 + 1.0 });
    }
    for at in 0..=132usize {
        for side in AFFINITIES {
            let fast = caret_x_on_sorted_line(&line, at, side, true, false);
            let slow = caret_x_on_line(&line, at, side);
            assert!(f32_same(fast, slow), "carets at={at} side={side:?}: fast={fast} slow={slow}");
        }
    }

    let mut cl_line = make_line(0..160, LineEnd::EndOfText, 0.0, 16.0, 320.0);
    let mut cursor = 2usize;
    for i in 0..48usize {
        let len = if i.is_multiple_of(7) {
            0
        } else if i.is_multiple_of(5) {
            4
        } else {
            2
        };
        let x0 = (48 - i) as f32 * 6.0;
        let x1 = if i.is_multiple_of(3) { x0 - 6.0 } else { x0 + 6.0 };
        cl_line.clusters.push(VisualCluster { bytes: cursor..(cursor + len), x: x0..x1 });
        cursor += len + usize::from(i.is_multiple_of(4));
    }
    for at in 0..=(cursor + 4) {
        for side in AFFINITIES {
            let fast = caret_x_on_sorted_line(&cl_line, at, side, false, true);
            let slow = caret_x_on_line(&cl_line, at, side);
            assert!(f32_same(fast, slow), "clusters at={at} side={side:?}: fast={fast} slow={slow}");
        }
    }

    let layout = CustomTextLayout::new(MeasuredText { lines: vec![cl_line] }, 1.5);
    assert_eq!(layout.order, LineOrder { bytes: true, clusters: true, y: true });
    let linear = unindexed(&layout);
    let pairs = [(0, 1), (0, 10), (15, 16), (20, 45), (cursor, cursor + 2), (0, cursor + 2)];
    assert_layout_parity(&layout, &linear, &[0, 2, 18, 40, cursor, cursor + 2], &[8.0], &pairs, &[(0.0, 30.0)]);
}

#[test]
fn randomized_monotonic_layout_parity() {
    let mut rng = XorShift64(0xA736_9E37_79B9_7F4A);
    let ends = [LineEnd::SoftWrap, LineEnd::HardBreak, LineEnd::EndOfText];
    let scales = [0.5f32, 1.0, 1.5, 2.0, f32::NAN, -1.0];
    let bgaps = [0usize, 0, 1, 2];
    let blens = [0usize, 0, 1, 2, 4, 6];
    let ygaps = [0.0f32, 0.0, 2.0, 8.0];
    let heights = [0.0f32, 0.0, 1.0, 12.0, 16.0];

    for _ in 0..400 {
        let count = rng.next_usize(24);
        let mut lines = Vec::with_capacity(count);
        let mut b_cur = rng.next_usize(3);
        let mut y_cur = *rng.pick(&[-12.0f32, 0.0, 4.0]);
        for _ in 0..count {
            let bs = b_cur + *rng.pick(&bgaps);
            let be = bs + *rng.pick(&blens);
            b_cur = be;
            let top = y_cur + *rng.pick(&ygaps);
            let height = *rng.pick(&heights);
            y_cur = top + height;
            let mut line = make_line(bs..be, *rng.pick(&ends), top, height, (be - bs) as f32 * 8.0);
            let nc = *rng.pick(&[0usize, 0, 1, 2, 5, 10, 13]);
            let mut cc = bs;
            for k in 0..nc {
                if cc < be {
                    cc += rng.next_usize(be - cc + 1);
                }
                let side = if rng.next_u64() & 1 == 0 { CaretSide::Upstream } else { CaretSide::Downstream };
                line.carets.push(CaretStop { byte: cc, side, x: k as f32 * 3.0 });
            }
            let ncl = *rng.pick(&[0usize, 0, 1, 4, 10, 13]);
            let mut cl_cur = bs;
            for k in 0..ncl {
                let cs = cl_cur + rng.next_usize(2);
                let ce = cs + rng.next_usize(3);
                cl_cur = ce;
                let x0 = k as f32 * 6.0;
                line.clusters.push(VisualCluster { bytes: cs..ce, x: x0..(x0 + 5.0) });
            }
            lines.push(line);
        }

        let scale = *rng.pick(&scales);
        let indexed = CustomTextLayout::new(MeasuredText { lines }, scale);
        assert_eq!(indexed.order, LineOrder { bytes: true, clusters: true, y: true });
        let linear = unindexed(&indexed);

        let max_b = b_cur + 2;
        let byte_queries: Vec<usize> = (0..12).map(|_| rng.next_usize(max_b + 1)).chain([0, max_b]).collect();
        let y_queries = [
            -20.0f32,
            -0.0,
            0.0,
            5.0,
            y_cur * 0.5,
            y_cur,
            y_cur + 10.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ];
        let range_pairs: Vec<(usize, usize)> = (0..10)
            .map(|_| (rng.next_usize(max_b + 1), rng.next_usize(max_b + 1)))
            .collect();
        let band_pairs = [
            (-50.0f32, y_cur * 4.0 + 10.0),
            (0.0, 0.0),
            (10.0, 40.0),
            (40.0, 10.0),
            (f32::NAN, 30.0),
            (10.0, f32::NAN),
        ];
        assert_layout_parity(&indexed, &linear, &byte_queries, &y_queries, &range_pairs, &band_pairs);
    }
}
