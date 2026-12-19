use super::*;
use crate::runtime::memo_reuse::{CleanApplySpan, ReusedSpan};

#[test]
fn note_same_id_topo_splits_clean_spans_around_live_nodes() {
    let mut keep = PaintKeep::default();
    keep.cur_nodes_gen = Some(1);
    keep.same_topo.text_fill_gen_at_paint = 7;

    let reused = [
        ReusedSpan { new_start: 0, old_start: 0, len: 10, same_path: true, moved: true },
        ReusedSpan { new_start: 10, old_start: 10, len: 5, same_path: true, moved: true },
        ReusedSpan { new_start: 16, old_start: 16, len: 4, same_path: true, moved: true },
        ReusedSpan { new_start: 21, old_start: 21, len: 1, same_path: true, moved: true },
    ];
    let skip = [
        CleanApplySpan { new_start: 0, old_start: 0, len: 10 },
        CleanApplySpan { new_start: 10, old_start: 10, len: 5 },
        CleanApplySpan { new_start: 16, old_start: 16, len: 4 },
        CleanApplySpan { new_start: 21, old_start: 21, len: 1 },
    ];
    keep.note_same_id_topo(1, 2, 24, true, &skip, &reused, &[], &[0, 3, 4, 9, 21], 7);
    assert_eq!(keep.same_topo.clean_spans, vec![(1, 3), (5, 9), (10, 15), (16, 20)]);

    // Adjacent spans coalesce when no live node sits on the boundary.
    keep.note_same_id_topo(1, 2, 24, true, &skip[..2], &reused, &[], &[5], 7);
    assert_eq!(keep.same_topo.clean_spans, vec![(0, 5), (6, 15)]);

    // A virtual list inside a span still excludes only that span.
    keep.note_same_id_topo(1, 2, 24, true, &skip, &reused, &[2], &[18], 7);
    assert_eq!(keep.same_topo.clean_spans, vec![(10, 15), (16, 18), (19, 20), (21, 22)]);
}

fn span(start: usize, len: usize) -> ReusedSpan {
    ReusedSpan { new_start: start, old_start: start, len, same_path: true, moved: true }
}

fn clean(new_start: usize, old_start: usize, len: usize) -> CleanApplySpan {
    CleanApplySpan { new_start, old_start, len }
}

fn fresh_keep() -> PaintKeep {
    let mut keep = PaintKeep::default();
    keep.cur_nodes_gen = Some(1);
    keep.same_topo.text_fill_gen_at_paint = 7;
    keep
}

#[test]
fn note_same_id_topo_accepts_contiguous_in_place_reuse_spans_and_declines_invalid() {
    let mut keep = fresh_keep();

    // Split-sibling retained-splice layout: 6 in-place reuse spans around one dirty node (11).
    let six = [span(0, 1), span(1, 1), span(2, 8), span(10, 1), span(12, 8), span(20, 2)];
    let both = [clean(0, 0, 11), clean(12, 12, 10)];
    keep.note_same_id_topo(1, 2, 22, true, &both, &six, &[], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(0, 11), (12, 22)]);

    // Multiple intervals sharing a single reuse span and crossing into a shared second span.
    let shared = [span(0, 5), span(5, 15)];
    keep.note_same_id_topo(1, 2, 20, true, &[clean(2, 2, 6), clean(10, 10, 5)], &shared, &[], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(2, 8), (10, 15)]);
    keep.note_same_id_topo(1, 2, 20, true, &[clean(2, 2, 3), clean(10, 10, 5)], &[span(0, 20)], &[], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(2, 5), (10, 15)]);

    // Zero-length reuse spans between valid adjacent spans are ignored.
    let with_zero = [
        span(0, 5),
        ReusedSpan { new_start: 5, old_start: 99, len: 0, same_path: false, moved: false },
        span(5, 5),
    ];
    keep.note_same_id_topo(1, 2, 12, true, &[clean(0, 0, 10)], &with_zero, &[], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(0, 10)]);

    // Invalidating only the second reuse span declines the first interval while preserving a
    // later independent interval.
    let two_skip = [clean(0, 0, 10), clean(12, 12, 4)];
    let bad_cases: [(&str, &[ReusedSpan]); 7] = [
        ("changed-path", &[span(0, 5), ReusedSpan { same_path: false, ..span(5, 5) }, span(12, 4)]),
        ("not-moved", &[span(0, 5), ReusedSpan { moved: false, ..span(5, 5) }, span(12, 4)]),
        ("shifted-plus", &[span(0, 5), ReusedSpan { old_start: 6, ..span(5, 5) }, span(12, 4)]),
        ("shifted-minus", &[span(0, 5), ReusedSpan { old_start: 4, ..span(5, 5) }, span(12, 4)]),
        ("hole", &[span(0, 5), span(6, 4), span(12, 4)]),
        ("missing-tail", &[span(0, 5), span(12, 4)]),
        ("missing-head", &[span(1, 4), span(5, 5), span(12, 4)]),
    ];
    for (label, reused) in bad_cases {
        keep.note_same_id_topo(1, 2, 16, true, &two_skip, reused, &[], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(12, 16)], "{label}");
    }

    // Immediately adjacent independent interval after a rejected interval still survives.
    let adj_after_bad = [span(0, 5), ReusedSpan { moved: false, ..span(5, 5) }, span(10, 6)];
    keep.note_same_id_topo(1, 2, 16, true, &[clean(0, 0, 10), clean(10, 10, 6)], &adj_after_bad, &[], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(10, 16)]);

    // Overlapping, unsorted, or overflowing reuse spans fail closed for the whole frame,
    // including when the first span already covers the requested clean interval.
    let zero_at_10 = ReusedSpan { new_start: 10, old_start: 99, len: 0, same_path: false, moved: false };
    let disordered_cases: [(&str, &[CleanApplySpan], &[ReusedSpan]); 8] = [
        ("overlap-mid", &two_skip, &[span(0, 5), span(4, 6), span(12, 4)]),
        ("trailing-overlap", &[clean(0, 0, 10)], &[span(0, 10), span(5, 10)]),
        ("trailing-overlap-prefix", &[clean(0, 0, 5)], &[span(0, 10), span(5, 10)]),
        ("trailing-overlap-after-zero", &[clean(0, 0, 10)], &[span(0, 10), zero_at_10, span(5, 10)]),
        ("trailing-unsorted-nonadjacent", &[clean(0, 0, 10)], &[span(0, 10), span(12, 4), span(5, 5)]),
        ("unsorted-full", &[clean(0, 0, 10)], &[span(5, 5), span(0, 5)]),
        ("unsorted-trailing", &[clean(5, 5, 5)], &[span(5, 5), span(0, 5)]),
        ("trailing-overflow", &[clean(0, 0, 10)], &[span(0, 10), span(usize::MAX, 1)]),
    ];
    for (label, skip, reused) in disordered_cases {
        keep.note_same_id_topo(1, 2, 20, true, skip, reused, &[], &[], 7);
        assert!(keep.same_topo_clean_spans().is_empty(), "{label}");
    }

    // Shifted clean intervals are declined even when reuse spans share the same nonzero delta,
    // and mismatched-delta adjacent clean intervals do not merge.
    let shifted = [
        ReusedSpan { new_start: 0, old_start: 1, len: 5, same_path: true, moved: true },
        ReusedSpan { new_start: 5, old_start: 6, len: 5, same_path: true, moved: true },
    ];
    keep.note_same_id_topo(1, 2, 16, true, &[clean(0, 1, 10)], &shifted, &[], &[], 7);
    assert!(keep.same_topo_clean_spans().is_empty());
    let mixed_delta = [span(0, 5), ReusedSpan { old_start: 6, ..span(5, 5) }];
    keep.note_same_id_topo(1, 2, 16, true, &[clean(0, 0, 5), clean(5, 6, 5)], &mixed_delta, &[], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(0, 5)]);

    // Virtual list on the boundary or inside the second span rejects only that interval; live
    // node on the span boundary splits cleanly without merging across it.
    let ok = [span(0, 5), span(5, 5), span(12, 4)];
    keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[5], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(12, 16)]);
    keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[7], &[], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(12, 16)]);
    keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[], &[5], 7);
    assert_eq!(keep.same_topo_clean_spans(), &[(0, 5), (6, 10), (12, 16)]);

    // Epoch, text_fill_gen, length, and overflow guards remain intact.
    keep.note_same_id_topo(1, 2, 16, false, &two_skip, &ok, &[], &[], 7);
    assert!(keep.same_topo_clean_spans().is_empty());
    keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[], &[], 8);
    assert!(keep.same_topo_clean_spans().is_empty());
    keep.note_same_id_topo(1, 2, 9, true, &[clean(0, 0, 10)], &ok, &[], &[], 7);
    assert!(keep.same_topo_clean_spans().is_empty());
    let overflow_reused = [span(usize::MAX, 1)];
    keep.note_same_id_topo(1, 2, 16, true, &[clean(usize::MAX, usize::MAX, 1), clean(0, 0, 5)], &overflow_reused, &[], &[], 7);
    assert!(keep.same_topo_clean_spans().is_empty());
}

#[test]
fn covered_by_in_place_reused_rejects_empty_inverted_and_trailing_overlap() {
    let valid = [span(0, 10), span(10, 10)];
    for (start, end) in [(0, 0), (5, 5), (20, 20), (10, 5), (1, 0), (usize::MAX, 0), (usize::MAX, usize::MAX)] {
        let mut ri = 1usize;
        assert!(!records::covered_by_in_place_reused(&valid, &mut ri, start, end), "({start}, {end})");
        assert_eq!(ri, 1, "({start}, {end}) must not advance cursor");
    }

    let trailing_bad: [(&str, &[ReusedSpan], usize, usize); 6] = [
        ("overlap-exact", &[span(0, 10), span(5, 10)], 0, 10),
        ("overlap-prefix", &[span(0, 10), span(5, 10)], 0, 5),
        ("overlap-duplicate", &[span(0, 10), span(0, 10)], 0, 10),
        ("unsorted-trailing", &[span(5, 5), span(0, 5)], 5, 10),
        ("multi-span-trailing-overlap", &[span(0, 5), span(5, 5), span(8, 4)], 0, 10),
        ("overflow-trailing", &[span(0, 10), span(usize::MAX, 1)], 0, 10),
    ];
    for (label, reused, start, end) in trailing_bad {
        let mut ri = 0usize;
        assert!(!records::covered_by_in_place_reused(reused, &mut ri, start, end), "{label}");
    }

    let mut ri = 0usize;
    assert!(records::covered_by_in_place_reused(&valid, &mut ri, 0, 10));
    assert_eq!(ri, 0);
    assert!(records::covered_by_in_place_reused(&valid, &mut ri, 10, 20));
    assert_eq!(ri, 1);

    // Full-slice ordering helper accepts sorted disjoint spans (ignoring zero-length ones) and
    // rejects overlapping, unsorted, or overflowing spans.
    assert!(records::reused_spans_ordered_disjoint(&[]));
    assert!(records::reused_spans_ordered_disjoint(&[span(0, 5), span(5, 0), span(5, 5), span(12, 3)]));
    assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(5, 10)]));
    assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(10, 0), span(5, 10)]));
    assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(12, 4), span(5, 5)]));
    assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(usize::MAX, 1)]));
}
