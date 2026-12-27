//! Inverse fill-rule helpers for [`super::triangulate_compound_in_bounds`].

use crate::planar::FlatLoops;

use super::Triangles;

/// Returns two triangles covering `bounds = [x0, y0, x1, y1]`, or empty if invalid/degenerate.
pub(super) fn rect_triangles(bounds: [f32; 4]) -> Triangles {
    let [x0, y0, x1, y1] = bounds;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite())
        || x1 <= x0
        || y1 <= y0
    {
        return (Vec::new(), Vec::new());
    }
    let verts = vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    // Mark only the 4 outer rectangle edges (not the shared diagonal 0-2).
    let tris = vec![([0, 1, 2], 0b011), ([0, 2, 3], 0b110)];
    (verts, tris)
}

/// Inverts the already-classified non-inverse boundary loops in `loops` inside a positive-area
/// rectangle strictly enclosing `bounds` and every vertex in `loops`.
///
/// Every outer loop (positive area) is reversed into a hole (negative area), every hole loop is
/// reversed into an outer island (positive area), and the enclosing rectangle is appended as the
/// new outermost boundary. Returns `false` when `bounds` is non-finite or empty, or when the
/// enclosing rectangle overflows finite `f64`.
pub(super) fn invert_loops_in_bounds(loops: &mut FlatLoops, bounds: [f32; 4]) -> bool {
    let [bx0, by0, bx1, by1] = bounds.map(f64::from);
    if !(bx0.is_finite() && by0.is_finite() && bx1.is_finite() && by1.is_finite())
        || bx1 <= bx0
        || by1 <= by0
    {
        return false;
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (bx0, by0, bx1, by1);
    for &[x, y] in &loops.vertices {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    let span = (max_x - min_x).max(max_y - min_y);
    let pad = (span * 0.01).max(1.0);
    let (rx0, ry0, rx1, ry1) = (min_x - pad, min_y - pad, max_x + pad, max_y + pad);
    if !(rx0.is_finite() && ry0.is_finite() && rx1.is_finite() && ry1.is_finite()) {
        return false;
    }
    for r in &loops.outer_ranges {
        loops.indices[r.clone()].reverse();
    }
    for r in &loops.hole_ranges {
        loops.indices[r.clone()].reverse();
    }
    std::mem::swap(&mut loops.outer_ranges, &mut loops.hole_ranges);
    let base = loops.vertices.len();
    loops.vertices.extend_from_slice(&[[rx0, ry0], [rx1, ry0], [rx1, ry1], [rx0, ry1]]);
    let lo = loops.indices.len();
    loops.indices.extend(base..base + 4);
    loops.outer_ranges.push(lo..lo + 4);
    true
}
