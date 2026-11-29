use super::{Ranges, Segment, row_segments};
use super::super::{f16, f16x4};

fn seg(y1: u32, tag: u32) -> Segment {
    Segment {
        y1,
        solid: (tag, tag + 1),
        whole: (tag as f32, tag as f32 + 1.0),
        vis: Ranges { runs: [(0, 0); 8], len: 0 },
    }
}

/// Checks `next()` and `fold()` agree and match `expected`, and verifies `FusedIterator`.
fn assert_rows(segs: &[Segment], rows: std::ops::Range<u32>, expected: &[(u32, u32)]) {
    let mut iter = row_segments(segs, rows.clone());
    let mut via_next = Vec::new();
    while let Some((y, s)) = iter.next() {
        via_next.push((y, s.solid.0));
    }
    assert!(iter.next().is_none(), "SegmentRows must remain exhausted (FusedIterator)");
    assert_eq!(via_next, expected, "next() mismatch for rows={rows:?}");

    let mut via_fold = Vec::new();
    row_segments(segs, rows.clone()).for_each(|(y, s)| via_fold.push((y, s.solid.0)));
    assert_eq!(via_fold, expected, "fold()/for_each() mismatch for rows={rows:?}");
}

#[test]
fn row_segments_walks_contiguous_segments_and_handles_edge_cases() {
    let segs = [seg(3, 10), seg(6, 20), seg(10, 30)];
    assert_rows(
        &segs,
        1..9,
        &[(1, 10), (2, 10), (3, 20), (4, 20), (5, 20), (6, 30), (7, 30), (8, 30)],
    );

    // Empty and inverted row ranges yield nothing.
    assert_rows(&segs, 4..4, &[]);
    #[allow(clippy::reversed_empty_ranges)]
    assert_rows(&segs, 8..3, &[]);

    // Empty segment slice never panics even when row range is non-empty.
    assert_rows(&[], 0..5, &[]);

    // Truncated segment slice stops cleanly at the last segment's y1 without panicking.
    let short = [seg(2, 1), seg(4, 2)];
    assert_rows(&short, 0..10, &[(0, 1), (1, 1), (2, 2), (3, 2)]);

    // Leading stale segments (y1 <= start) and duplicate y1 boundaries are skipped.
    let with_stale_and_dup = [seg(2, 1), seg(5, 2), seg(5, 3), seg(9, 4)];
    assert_rows(&with_stale_and_dup, 4..7, &[(4, 2), (5, 4), (6, 4)]);

    // Upper bound at u32::MAX must not overflow.
    let near_max = [seg(u32::MAX, 7)];
    assert_rows(
        &near_max,
        (u32::MAX - 2)..u32::MAX,
        &[(u32::MAX - 2, 7), (u32::MAX - 1, 7)],
    );
}

#[test]
fn f16_rounds_toward_zero_and_matches_f16x4() {
    let samples = [
        0.0f32,
        -0.0,
        1.0,
        0.5,
        0.25,
        1.0 / 3.0,
        2.0 / 3.0,
        0.9999999,
        -0.9999999,
        6.103_515_6e-5, // smallest positive normal f16 (2^-14)
        3.051_757_8e-5, // subnormal f16 (2^-15)
        1.0e-6,         // deep subnormal
        1.0e-8,         // truncates to 0
        -3.5e-5,
    ];
    for &v in &samples {
        let got = f16(v);
        assert!(got.abs() <= v.abs(), "f16({v}) = {got} must round toward zero");
        // Verify bit-exact match with IEEE f16 truncation toward zero for normals/subnormals.
        let h = half::f16::from_f32(got);
        assert_eq!(h.to_f32(), got, "f16({v}) = {got} must be exactly representable as f16");
    }
    // Specifically verify a value halfway between two f16s truncates toward zero (not nearest-even).
    // Between 1.0 (0x3c00) and 1.0 + 2^-10 (0x3c01), 1.0 + 0.75 * 2^-10 must truncate to 1.0.
    let between = 1.0 + 0.75 / 1024.0;
    assert_eq!(f16(between), 1.0);
    assert_eq!(f16(-between), -1.0);

    // f16x4 must agree bit-for-bit with scalar f16 on every lane.
    for chunk in samples.chunks(4) {
        let lane = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0.0),
            *chunk.get(2).unwrap_or(&0.0),
            *chunk.get(3).unwrap_or(&0.0),
        ];
        assert_eq!(f16x4(lane), lane.map(f16), "f16x4 disagreed with scalar f16 on {lane:?}");
    }
}
