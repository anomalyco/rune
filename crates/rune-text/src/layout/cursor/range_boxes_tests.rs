//! Parity and scratch-buffer reuse tests for `range_boxes_into`, `range_boxes_unclamped_into`,
//! `RangeBoxCache::range_boxes_into`, and `TextFlow::Columns::inline_range_boxes`.

use super::selection::{INLINE_INTERVALS, finish_line_intervals, range_boxes_unclamped_into};
use super::*;

const PROSE: &str = "Selected text highlighting must tile cleanly across wrapped lines and columns without leaving stray boxes when reusable scratch buffers are shared across ranges of varying sizes and empty queries.";

fn bb_bits(bb: BoundingBox) -> [u32; 4] {
    [
        bb.x0.to_bits(),
        bb.y0.to_bits(),
        bb.x1.to_bits(),
        bb.y1.to_bits(),
    ]
}

fn pairs_bits(boxes: &[(BoundingBox, usize)]) -> Vec<([u32; 4], usize)> {
    boxes.iter().map(|&(bb, li)| (bb_bits(bb), li)).collect()
}

fn reference_column_inline_boxes(cl: &ColumnLayout, a: usize, b: usize) -> Vec<BoundingBox> {
    let raw = TextFlow::Single(&cl.layout).inline_range_boxes(a, b);
    let lines = range_boxes(&cl.layout, a, b, false)
        .into_iter()
        .map(|(_, li)| li);
    raw.into_iter()
        .zip(lines)
        .filter_map(|(mut bb, li)| {
            let col = cl.column_for_line(li)?;
            bb.x0 += col.x;
            bb.x1 += col.x;
            bb.y0 += col.y_offset;
            bb.y1 += col.y_offset;
            Some(bb)
        })
        .collect()
}

#[test]
fn range_boxes_into_matches_allocating_and_reuses_buffers() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.5, 400.0).lh(23.0);
    let empty = ts.layout_rich("", &[], style, 1.5, Some(330.0));
    let single = ts.layout_rich("Single line sample", &[], style, 1.5, None);
    let multi = ts.layout_rich(PROSE, &[], style, 1.5, Some(330.0));
    assert!(multi.len() >= 4, "expected wrapped multi-line layout");

    let mut rects = Vec::with_capacity(multi.len() + 16);
    let mut intervals = Vec::with_capacity(PROSE.len() + 16);
    let rp = (rects.as_ptr(), rects.capacity());
    let ip = (intervals.as_ptr(), intervals.capacity());
    let n = PROSE.len();
    let cases: [(&BrokenParagraph, &[(usize, usize)]); 3] = [
        (&empty, &[(0, 0), (0, 5), (5, 0)]),
        (&single, &[(0, 0), (3, 3), (8, 2), (0, 6), (2, 11), (0, 18)]),
        (
            &multi,
            &[
                (0, n),
                (0, 8),
                (14, 96),
                (50, 50),
                (80, 12),
                (n - 9, n),
                (0, 0),
            ],
        ),
    ];

    for pill in [false, true] {
        for &(layout, ranges) in &cases {
            for &(a, b) in ranges {
                for clamped in [true, false] {
                    intervals.push((99.0, 100.0, 1.0, 2.0));
                    let want = if clamped {
                        range_boxes_into(layout, a, b, pill, &mut rects, &mut intervals);
                        range_boxes(layout, a, b, pill)
                    } else {
                        range_boxes_unclamped_into(layout, a, b, pill, &mut rects, &mut intervals);
                        range_boxes_unclamped(layout, a, b, pill)
                    };
                    assert_eq!(pairs_bits(&rects), pairs_bits(&want));
                    if a >= b || layout.is_empty() {
                        assert!(rects.is_empty() && intervals.is_empty());
                    }
                    assert_eq!((rects.as_ptr(), rects.capacity()), rp);
                    assert_eq!((intervals.as_ptr(), intervals.capacity()), ip);
                }
            }
        }
    }

    // Warming empty Vecs on a partial range clears and retains storage across empty/smaller calls.
    let (mut cold_r, mut cold_i) = (Vec::new(), Vec::new());
    range_boxes_into(&multi, 4, 24, false, &mut cold_r, &mut cold_i);
    let crp = (cold_r.as_ptr(), cold_r.capacity());
    let cip = (cold_i.as_ptr(), cold_i.capacity());
    assert!(!cold_r.is_empty() && crp.1 > 0 && cip.1 > 0);
    for (a, b) in [(9, 9), (20, 4), (4, 12)] {
        range_boxes_into(&multi, a, b, false, &mut cold_r, &mut cold_i);
        assert_eq!(
            pairs_bits(&cold_r),
            pairs_bits(&range_boxes(&multi, a, b, false))
        );
        assert_eq!((cold_r.as_ptr(), cold_r.capacity()), crp);
        assert_eq!((cold_i.as_ptr(), cold_i.capacity()), cip);
    }
    range_boxes_into(&empty, 0, 4, false, &mut cold_r, &mut cold_i);
    assert!(cold_r.is_empty() && cold_i.is_empty());
    assert_eq!((cold_r.as_ptr(), cold_r.capacity()), crp);
    assert_eq!((cold_i.as_ptr(), cold_i.capacity()), cip);
}

#[test]
fn range_box_cache_into_matches_allocating_and_reuses_buffer() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.5, 400.0).lh(23.0);
    let layout = ts.layout_rich(PROSE, &[], style, 1.5, Some(330.0));
    let (mut c_into, mut c_alloc) = (RangeBoxCache::default(), RangeBoxCache::default());
    let mut rects = Vec::with_capacity(layout.len() + 8);
    let rp = (rects.as_ptr(), rects.capacity());
    for (a, b) in [
        (0, PROSE.len()),
        (5, 45),
        (12, 12),
        (40, 10),
        (5, 45),
        (18, 90),
    ] {
        c_into.range_boxes_into(&layout, 0, a, b, &mut rects);
        let want = c_alloc.range_boxes(&layout, 0, a, b);
        assert_eq!(pairs_bits(&rects), pairs_bits(&want));
        assert_eq!((rects.as_ptr(), rects.capacity()), rp);
    }
}

#[test]
fn columns_inline_range_boxes_matches_reference_and_skips_unmapped_lines() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.5, 400.0).lh(23.0);
    let cfg = TextColumns::new(2, 20.0);
    let opts = RichLayoutOptions::new();
    let mut cl = ts.layout_columns(PROSE, &[], style, 1.5, Some(510.0), None, cfg, opts);
    assert_eq!(cl.column_count(), 2, "expected 2 columns");
    let c0_end = cl.columns[0].byte_range.end;
    let (c1s, c1e) = (cl.columns[1].byte_range.start, cl.columns[1].byte_range.end);
    let n = PROSE.len();
    let to_bits = |v: Vec<BoundingBox>| v.into_iter().map(bb_bits).collect::<Vec<_>>();
    for (a, b) in [
        (0, 0),
        (10, 10),
        (24, 6),
        (0, c0_end.min(18)),
        (c1s, c1e),
        (c1s.saturating_sub(12), (c1s + 12).min(n)),
        (0, n),
    ] {
        let got = to_bits(TextFlow::Columns(&cl).inline_range_boxes(a, b));
        let want = to_bits(reference_column_inline_boxes(&cl, a, b));
        assert_eq!(got, want, "columns inline_range_boxes {a}..{b}");
    }
    // Lines where `column_for_line` returns `None` are skipped rather than offset by (0, 0).
    let dropped = std::rc::Rc::get_mut(&mut cl)
        .expect("unique layout")
        .columns
        .pop()
        .expect("second column");
    let (ds, de) = (dropped.byte_range.start, dropped.byte_range.end);
    let got_full = to_bits(TextFlow::Columns(&cl).inline_range_boxes(0, n));
    assert_eq!(got_full, to_bits(reference_column_inline_boxes(&cl, 0, n)));
    assert!(TextFlow::Columns(&cl).inline_range_boxes(ds, de).is_empty());
}

fn reference_finish_line_intervals(
    mut intervals: Vec<(f64, f64, f64, f64)>,
    line_ix: usize,
) -> Vec<(BoundingBox, usize)> {
    rune_core::sort::small_sort_unstable_by(&mut intervals, |p, q| p.0.total_cmp(&q.0).is_lt());
    intervals.dedup_by(|&mut (x0, x1, y0, y1), last| {
        let touches = x0 <= last.1 + 0.5;
        if touches {
            last.1 = last.1.max(x1);
            last.2 = last.2.min(y0);
            last.3 = last.3.max(y1);
        }
        touches
    });
    intervals
        .into_iter()
        .filter(|&(x0, x1, _, _)| x1 > x0)
        .map(|(x0, x1, y0, y1)| (BoundingBox::new(x0 as f32, y0 as f32, x1 as f32, y1 as f32), line_ix))
        .collect()
}

#[test]
fn finish_line_intervals_handles_sorted_unsorted_spill_and_special_floats() {
    let sorted_long: Vec<(f64, f64, f64, f64)> = (0..(INLINE_INTERVALS + 24))
        .map(|i| {
            let x0 = (i as f64) * 3.0;
            let gap = if i % 3 == 0 { 2.5 } else { 2.4 };
            (x0, x0 + gap, (i % 4) as f64, 12.0 + (i % 3) as f64)
        })
        .collect();
    let mut rev_long = sorted_long.clone();
    rev_long.reverse();
    let mut eq_x0_nan_stable = vec![(0.0, f64::NAN, -10.0, 20.0)];
    eq_x0_nan_stable.resize(20, (0.0, 1.0, 0.0, 10.0));
    let mut eq_x0_nan_spill = vec![(0.0, f64::NAN, -10.0, 20.0)];
    eq_x0_nan_spill.resize(21, (0.0, 1.0, 0.0, 10.0));
    let mut neg_zero_nan_spill = vec![(-0.0, f64::NAN, -10.0, 20.0)];
    neg_zero_nan_spill.resize(21, (-0.0, 1.0, 0.0, 10.0));
    let mut neg_pos_zero_spill = vec![(-0.0, 1.0, -5.0, 5.0), (0.0, 2.0, 0.0, 10.0)];
    neg_pos_zero_spill.extend((1..=19).map(|i| (i as f64, (i as f64) + 0.4, 0.0, 10.0)));
    let cases = [
        ("empty", vec![]),
        ("single", vec![(2.0, 5.0, 1.0, 9.0)]),
        ("zero_width", vec![(3.0, 3.0, 0.0, 10.0), (10.0, 10.0, 0.0, 10.0)]),
        ("touch_vs_gap", vec![(0.0, 4.0, 0.0, 10.0), (4.5, 8.0, -1.0, 11.0), (8.51, 12.0, 2.0, 8.0)]),
        ("duplicates", vec![(5.0, 7.0, 2.0, 9.0), (5.0, 9.0, 1.0, 8.0), (5.0, 6.0, 3.0, 12.0)]),
        ("negative", vec![(-12.0, -8.0, -4.0, 2.0), (-7.6, -3.0, -2.0, 5.0), (-2.0, 1.0, 0.0, 3.0)]),
        ("signed_zero_sorted", vec![(-0.0, 1.0, 0.0, 10.0), (0.0, 2.0, 0.0, 10.0)]),
        ("signed_zero_unsorted", vec![(0.0, 2.0, 0.0, 10.0), (-0.0, 1.0, 0.0, 10.0)]),
        (
            "nan_mix",
            vec![
                (10.0, 12.0, 0.0, 5.0),
                (f64::NAN, 20.0, 0.0, 5.0),
                (1.0, 3.0, 0.0, 5.0),
                (-f64::NAN, 0.5, 0.0, 5.0),
            ],
        ),
        (
            "nan_sorted",
            vec![
                (-f64::NAN, 0.5, 0.0, 5.0),
                (1.0, 3.0, 0.0, 5.0),
                (10.0, 12.0, 0.0, 5.0),
                (f64::NAN, 20.0, 0.0, 5.0),
            ],
        ),
        ("eq_x0_nan_stable", eq_x0_nan_stable),
        ("eq_x0_nan_spill", eq_x0_nan_spill),
        ("neg_zero_nan_spill", neg_zero_nan_spill),
        ("neg_pos_zero_spill", neg_pos_zero_spill),
        ("sorted_spill", sorted_long),
        ("reversed_spill", rev_long),
    ];
    for (name, input) in cases {
        let mut work = input.clone();
        let mut got = Vec::new();
        finish_line_intervals(&mut work, 3, &mut got);
        let want = reference_finish_line_intervals(input, 3);
        assert_eq!(pairs_bits(&got), pairs_bits(&want), "case={name}");
    }

    // Inline (<= INLINE_INTERVALS) and spilled (> INLINE_INTERVALS) allocating and cached paths.
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.5, 400.0).lh(23.0);
    let long = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let bidi = "Hello مرحبا world שלום 1234567890 abcdefghij";
    let mut cache = RangeBoxCache::default();
    let (mut rects, mut scratch) = (Vec::new(), Vec::new());
    for (pid, sample) in [long, bidi].into_iter().enumerate() {
        let layout = ts.layout_rich(sample, &[], style, 1.0, None);
        let n = sample.len();
        for (a, b) in [(0, 0), (8, 3), (0, 6), (2, 10), (3, n.saturating_sub(2)), (0, n)] {
            for pill in [false, true] {
                range_boxes_into(&layout, a, b, pill, &mut rects, &mut scratch);
                assert_eq!(pairs_bits(&range_boxes(&layout, a, b, pill)), pairs_bits(&rects));
                range_boxes_unclamped_into(&layout, a, b, pill, &mut rects, &mut scratch);
                assert_eq!(pairs_bits(&range_boxes_unclamped(&layout, a, b, pill)), pairs_bits(&rects));
            }
            assert_eq!(pairs_bits(&cache.range_boxes(&layout, pid, a, b)), pairs_bits(&range_boxes(&layout, a, b, false)));
        }
    }
}
