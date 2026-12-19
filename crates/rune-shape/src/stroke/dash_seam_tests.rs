use crate::{LineJoin, StrokeStyle, expand_stroke};

use super::*;

fn piece_pts<'a>(scratch: &'a DashScratch, idx: usize) -> &'a [[f64; 2]] {
    let p = scratch.pieces[idx];
    &scratch.pts[p.start as usize..(p.start + p.len) as usize]
}

fn assert_pts_approx(got: &[[f64; 2]], expected: &[[f64; 2]], label: &str) {
    assert_eq!(
        got.len(),
        expected.len(),
        "{label}: len mismatch ({got:?} vs {expected:?})"
    );
    for (i, (a, b)) in got.iter().zip(expected).enumerate() {
        assert!(
            (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9,
            "{label}[{i}]: {a:?} != {b:?}"
        );
    }
}

#[test]
fn closed_seam_merge_places_merged_piece_first_in_cyclic_order() {
    let sq = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let mut scratch = DashScratch::new();

    // 5 raw pieces around perimeter 40 -> seam merge folds first into last and moves it to slot 0.
    let outcome = dash_polyline_into(&sq, true, &[6.0, 4.0], 3.0, LineCap::Butt, &mut scratch);
    assert!(matches!(outcome, DashOutcome::Pieces));
    assert_eq!(scratch.pieces.len(), 4);
    assert!(scratch.pieces.iter().all(|p| !p.closed));
    assert_pts_approx(
        piece_pts(&scratch, 0),
        &[[0.0, 3.0], [0.0, 0.0], [3.0, 0.0]],
        "merged seam",
    );
    assert_pts_approx(
        piece_pts(&scratch, 1),
        &[[7.0, 0.0], [10.0, 0.0], [10.0, 3.0]],
        "p1",
    );
    assert_pts_approx(
        piece_pts(&scratch, 2),
        &[[10.0, 7.0], [10.0, 10.0], [7.0, 10.0]],
        "p2",
    );
    assert_pts_approx(
        piece_pts(&scratch, 3),
        &[[3.0, 10.0], [0.0, 10.0], [0.0, 7.0]],
        "p3",
    );

    // 2 raw pieces -> single merged open piece straddling vertex 0.
    let two = dash_polyline_into(&sq, true, &[10.0, 30.0], 5.0, LineCap::Butt, &mut scratch);
    assert!(matches!(two, DashOutcome::Pieces));
    assert_eq!(scratch.pieces.len(), 1);
    assert!(!scratch.pieces[0].closed);
    assert_pts_approx(
        piece_pts(&scratch, 0),
        &[[0.0, 5.0], [0.0, 0.0], [5.0, 0.0]],
        "two-piece merge",
    );

    // 1 raw piece spanning the entire loop -> closed loop with duplicated endpoint stripped.
    let one = dash_polyline_into(&sq, true, &[100.0, 10.0], 0.0, LineCap::Butt, &mut scratch);
    assert!(matches!(one, DashOutcome::Pieces));
    assert_eq!(scratch.pieces.len(), 1);
    assert!(scratch.pieces[0].closed);
    assert_pts_approx(piece_pts(&scratch, 0), &sq, "single closed piece");

    // Ends inside a gap -> no seam merge.
    let gap = dash_polyline_into(&sq, true, &[10.0, 10.0], 0.0, LineCap::Butt, &mut scratch);
    assert!(matches!(gap, DashOutcome::Pieces));
    assert_eq!(scratch.pieces.len(), 2);
    assert_pts_approx(piece_pts(&scratch, 0), &[[0.0, 0.0], [10.0, 0.0]], "gap p0");
    assert_pts_approx(
        piece_pts(&scratch, 1),
        &[[10.0, 10.0], [0.0, 10.0]],
        "gap p1",
    );

    // End-to-end stroke expansion remains deterministic across calls with a multi-piece seam merge.
    let sq_f32 = [[0.0f32, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([6.0, 4.0])
        .with_dash_offset(3.0);
    let (v1, t1) = expand_stroke(&sq_f32, true, 2.0, &style);
    let (v2, t2) = expand_stroke(&sq_f32, true, 2.0, &style);
    assert!(!v1.is_empty() && !t1.is_empty());
    assert_eq!((v1, t1), (v2, t2));
}
