//! Parity and scratch-buffer reuse tests for `range_boxes_into`, `range_boxes_unclamped_into`,
//! `RangeBoxCache::range_boxes_into`, and `TextFlow::Columns::inline_range_boxes`.

use super::selection::range_boxes_unclamped_into;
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
