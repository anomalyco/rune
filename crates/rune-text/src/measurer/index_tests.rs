//! Parity and post-construction mutation-soundness tests for [`CustomTextLayout`]'s single-pass
//! cursor/line-index queries and `caret_x_on_line`.

use crate::{Affinity, BoundingBox};

use super::super::hit::caret_x_on_line;
use super::super::{
    CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, VisualCluster, finite_or_zero,
    non_neg_finite,
};
use super::CustomTextLayout;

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

fn ref_line_index_for_cursor(lines: &[MeasuredLine], at: usize, side: Affinity) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let target_side = CaretSide::from_affinity(side);
    if let Some(i) = lines
        .iter()
        .position(|l| l.carets.iter().any(|c| c.byte == at && c.side == target_side))
    {
        return Some(i);
    }
    if side == Affinity::Upstream
        && let Some(i) = lines.iter().position(|l| l.end == LineEnd::SoftWrap && l.bytes.end == at)
    {
        return Some(i);
    }
    if side == Affinity::Downstream
        && let Some(i) = lines.iter().position(|l| l.bytes.start == at)
    {
        return Some(i);
    }
    if let Some(i) = lines.iter().position(|l| l.bytes.start <= at && at < l.bytes.end) {
        return Some(i);
    }
    if let Some(i) = lines.iter().position(|l| l.bytes.start <= at && at == l.bytes.end) {
        return Some(i);
    }
    if at < lines[0].bytes.start {
        return Some(0);
    }
    let mut best = lines.len() - 1;
    for (i, l) in lines.iter().enumerate() {
        if l.bytes.start <= at {
            best = i;
        }
    }
    Some(best)
}

fn ref_line_index_for_y(lines: &[MeasuredLine], y_pt: f32) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let y_pt = finite_or_zero(y_pt);
    for (i, l) in lines.iter().enumerate() {
        let t = finite_or_zero(l.top);
        let b = t + non_neg_finite(l.height);
        if y_pt >= t && y_pt < b {
            return Some(i);
        }
    }
    if y_pt < finite_or_zero(lines[0].top) {
        return Some(0);
    }
    let mut best = lines.len() - 1;
    let mut best_dist = f32::INFINITY;
    for (i, l) in lines.iter().enumerate() {
        let t = finite_or_zero(l.top);
        let b = t + non_neg_finite(l.height);
        let dist = if y_pt < t { t - y_pt } else if y_pt > b { y_pt - b } else { 0.0 };
        if dist < best_dist {
            best_dist = dist;
            best = i;
        }
    }
    Some(best)
}

fn ref_caret_x_carets(carets: &[CaretStop], at: usize, side: Affinity) -> f32 {
    let target_side = CaretSide::from_affinity(side);
    if let Some(c) = carets.iter().find(|c| c.byte == at && c.side == target_side) {
        return finite_or_zero(c.x);
    }
    if let Some(c) = carets.iter().find(|c| c.byte == at) {
        return finite_or_zero(c.x);
    }
    let mut best = &carets[0];
    let mut best_dist = best.byte.abs_diff(at);
    for c in &carets[1..] {
        let dist = c.byte.abs_diff(at);
        if dist < best_dist
            || (dist == best_dist
                && ((side == Affinity::Upstream && c.byte < best.byte)
                    || (side == Affinity::Downstream && c.byte > best.byte)))
        {
            best = c;
            best_dist = dist;
        }
    }
    finite_or_zero(best.x)
}

fn ref_visible_byte_range(lines: &[MeasuredLine], s: f32, top: f32, bottom: f32) -> Option<(usize, usize)> {
    let mut range: Option<(usize, usize)> = None;
    for line in lines {
        let ly0 = finite_or_zero(line.top) * s;
        let ly1 = (finite_or_zero(line.top) + non_neg_finite(line.height)) * s;
        if ly1 < top || ly0 > bottom {
            continue;
        }
        let end = line.bytes.end.saturating_add(1);
        range = Some(match range {
            Some((lo, hi)) => (lo.min(line.bytes.start), hi.max(end)),
            None => (line.bytes.start, end),
        });
    }
    range
}

#[test]
fn post_construction_mutation_stays_sound() {
    let mut lines: Vec<MeasuredLine> = (0..12usize)
        .map(|i| {
            let mut line = make_line((i * 4)..(i * 4 + 4), LineEnd::SoftWrap, i as f32 * 10.0, 10.0, 32.0);
            line.carets = vec![
                CaretStop { byte: i * 4, side: CaretSide::Downstream, x: 0.0 },
                CaretStop { byte: i * 4 + 4, side: CaretSide::Upstream, x: 32.0 },
            ];
            line.clusters = vec![
                VisualCluster { bytes: (i * 4)..(i * 4 + 2), x: 0.0..16.0 },
                VisualCluster { bytes: (i * 4 + 2)..(i * 4 + 4), x: 16.0..32.0 },
            ];
            line
        })
        .collect();
    if let Some(last) = lines.last_mut() {
        last.end = LineEnd::EndOfText;
    }

    let mut layout = CustomTextLayout::new(MeasuredText { lines }, 2.0);
    // Mutate public fields after construction to invert order and inject non-finite geometry.
    layout.measured.lines.reverse();
    #[allow(clippy::reversed_empty_ranges)]
    let rev = 5..2;
    layout.measured.lines[0].bytes = rev;
    layout.measured.lines[1].top = f32::NAN;
    layout.measured.lines[2].height = -5.0;
    layout.measured.lines[3].carets.reverse();
    layout.measured.lines[3].clusters.reverse();

    let fresh = CustomTextLayout::new(layout.measured.clone(), layout.scale);
    for at in 0..=50usize {
        for side in AFFINITIES {
            assert_eq!(layout.line_index_for_cursor(at, side), fresh.line_index_for_cursor(at, side));
            assert!(bbox_same(layout.caret(at, side, 2.0), fresh.caret(at, side, 2.0)));
        }
    }
    for y in [f32::NEG_INFINITY, -10.0, 0.0, 5.0, 25.0, 60.0, 150.0, f32::INFINITY, f32::NAN] {
        assert_eq!(layout.line_index_for_y(y), fresh.line_index_for_y(y));
    }
    for (a, b) in [(0, 4), (4, 16), (20, 48), (0, 50)] {
        assert_eq!(layout.range_boxes_with_lines(a, b), fresh.range_boxes_with_lines(a, b));
        assert_eq!(layout.line_span(a, b, 16.0), fresh.line_span(a, b, 16.0));
    }
    for (top, bottom) in [(-10.0, 300.0), (0.0, 40.0), (100.0, 50.0), (f32::NAN, 80.0)] {
        assert_eq!(layout.visible_byte_range(top, bottom), fresh.visible_byte_range(top, bottom));
    }

    // Mutating public `scale` to negative or non-finite still matches the linear formula.
    for bad_scale in [-2.0f32, 0.0, f32::NAN] {
        layout.scale = bad_scale;
        for (top, bottom) in [(-200.0, 0.0), (0.0, 0.0), (10.0, 40.0), (f32::NAN, 10.0)] {
            assert_eq!(
                layout.visible_byte_range(top, bottom),
                ref_visible_byte_range(&layout.measured.lines, bad_scale, top, bottom),
            );
        }
    }
}

#[test]
fn edge_cases_empty_lines_ties_and_clusters() {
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

    let layout = CustomTextLayout::new(MeasuredText { lines }, 2.0);
    for at in [0, 1, 2, 4, 5, 6, 10, 11, 13, 14, 17, 18, 25] {
        for side in AFFINITIES {
            assert_eq!(
                layout.line_index_for_cursor(at, side),
                ref_line_index_for_cursor(&layout.measured.lines, at, side),
                "cursor({at}, {side:?})",
            );
        }
    }
    for y in [f32::NEG_INFINITY, -5.0, -0.0, 0.0, 9.5, 10.0, 10.5, 22.0, 26.0, 30.0, 50.0, f32::INFINITY, f32::NAN] {
        assert_eq!(
            layout.line_index_for_y(y),
            ref_line_index_for_y(&layout.measured.lines, y),
            "y({y})",
        );
    }

    // Floating-point subtraction rounding tie-break picks the earliest tied index.
    let tie_lines: Vec<MeasuredLine> = (0..12usize)
        .map(|i| make_line(i..(i + 1), LineEnd::SoftWrap, i as f32 * 1.0e-5, 0.0, 8.0))
        .collect();
    let tie_layout = CustomTextLayout::new(MeasuredText { lines: tie_lines }, 1.0);
    assert_eq!(tie_layout.line_index_for_y(1.0e10), Some(0));

    // Unsorted / duplicate clusters: Upstream prefers last `end == at`, Downstream prefers first
    // `start == at`, `min_by_key` keeps first minimum, `max_by_key` keeps last maximum.
    let mut cl_line = make_line(0..20, LineEnd::EndOfText, 0.0, 16.0, 100.0);
    cl_line.clusters = vec![
        VisualCluster { bytes: 4..8, x: 40.0..60.0 },
        VisualCluster { bytes: 2..4, x: 10.0..20.0 },
        VisualCluster { bytes: 2..4, x: 20.0..30.0 },
        VisualCluster { bytes: 10..14, x: 70.0..90.0 },
    ];
    assert_eq!(caret_x_on_line(&cl_line, 4, Affinity::Upstream), 30.0);
    assert_eq!(caret_x_on_line(&cl_line, 4, Affinity::Downstream), 40.0);
    assert_eq!(caret_x_on_line(&cl_line, 2, Affinity::Downstream), 10.0);
    assert_eq!(caret_x_on_line(&cl_line, 0, Affinity::Downstream), 10.0);
    assert_eq!(caret_x_on_line(&cl_line, 9, Affinity::Downstream), 60.0);
    assert_eq!(caret_x_on_line(&cl_line, 20, Affinity::Downstream), 90.0);

    // Reversed-span RTL cluster without carets.
    let mut rtl = make_line(0..4, LineEnd::EndOfText, 0.0, 16.0, 20.0);
    rtl.clusters = vec![
        VisualCluster { bytes: 0..2, x: 20.0..10.0 },
        VisualCluster { bytes: 2..4, x: 10.0..0.0 },
    ];
    assert_eq!(caret_x_on_line(&rtl, 0, Affinity::Downstream), 20.0);
    assert_eq!(caret_x_on_line(&rtl, 2, Affinity::Upstream), 10.0);
    assert_eq!(caret_x_on_line(&rtl, 4, Affinity::Upstream), 0.0);
}

#[test]
fn randomized_arbitrary_layout_parity() {
    let mut rng = XorShift64(0xA736_9E37_79B9_7F4A);
    let ends = [LineEnd::SoftWrap, LineEnd::HardBreak, LineEnd::EndOfText];
    let floats = [
        f32::NEG_INFINITY,
        -3.0e38,
        -10.0,
        -0.0,
        0.0,
        1.0e-5,
        1.0,
        5.0,
        10.0,
        1.0e10,
        3.0e38,
        f32::INFINITY,
        f32::NAN,
    ];

    for _ in 0..500 {
        let count = rng.next_usize(18);
        let mut lines = Vec::with_capacity(count);
        for _ in 0..count {
            let bs = rng.next_usize(14);
            let be = rng.next_usize(14);
            let mut line = make_line(bs..be, *rng.pick(&ends), *rng.pick(&floats), *rng.pick(&floats), 24.0);
            let nc = rng.next_usize(12);
            for _ in 0..nc {
                let side = if rng.next_u64() & 1 == 0 { CaretSide::Upstream } else { CaretSide::Downstream };
                line.carets.push(CaretStop { byte: rng.next_usize(14), side, x: *rng.pick(&floats) });
            }
            lines.push(line);
        }
        let layout = CustomTextLayout::new(MeasuredText { lines }, 1.0);
        for at in 0..=15usize {
            for side in AFFINITIES {
                assert_eq!(
                    layout.line_index_for_cursor(at, side),
                    ref_line_index_for_cursor(&layout.measured.lines, at, side),
                );
            }
        }
        for y in floats {
            assert_eq!(
                layout.line_index_for_y(y),
                ref_line_index_for_y(&layout.measured.lines, y),
            );
        }
        for line in &layout.measured.lines {
            if !line.carets.is_empty() {
                for at in [0, 4, 7, 13, 15] {
                    for side in AFFINITIES {
                        assert!(f32_same(
                            caret_x_on_line(line, at, side),
                            ref_caret_x_carets(&line.carets, at, side),
                        ));
                    }
                }
            }
        }
    }
}
