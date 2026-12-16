//! Where a drag across a selection group's texts lands: texts whose boxes overlap vertically
//! form bands, and the point picks a text in the band it is in.

/// Subpixel vertical overlap ignored when merging `selection_group` texts into a shared horizontal
/// band (covers the 1/64 px layout rounding grid plus float slack from separate `top` + `height`).
const BAND_OVERLAP_EPS: f32 = 1.0 / 64.0 + 1e-4;

/// How far `v` is outside `[lo, hi]`.
fn dist_axis(lo: f32, hi: f32, v: f32) -> f32 { (lo - v).max(v - hi).max(0.0) }

/// Groups top-sorted `(node, [x0, y0, x1, y1])` boxes into horizontal bands `(top, bottom, from, to)`.
/// Hairline overlaps (`<= BAND_OVERLAP_EPS`) stay in separate bands so stacked texts don't merge.
pub(in crate::runtime) fn group_bands(boxes: &[(usize, [f32; 4])]) -> Vec<(f32, f32, usize, usize)> {
    let mut bands: Vec<(f32, f32, usize, usize)> = Vec::new();
    for (k, &(_, r)) in boxes.iter().enumerate() {
        match bands.last_mut() {
            Some(b) if b.1 - r[1] > BAND_OVERLAP_EPS => { b.1 = b.1.max(r[3]); b.3 = k + 1; }
            _ => bands.push((r[1], r[3], k, k + 1)),
        }
    }
    bands
}

/// Picks the best candidate across bands covering `y`: prefers a box containing `(x, y)`, then
/// nearest in `x` (keeping table-row drags below a short cell in that cell), then nearest in `y`,
/// then `anchor` on exact overlap ties.
pub(in crate::runtime) fn pick_band_text(
    boxes: &[(usize, [f32; 4])],
    bands: &[(f32, f32, usize, usize)],
    anchor: Option<usize>,
    x: f32,
    y: f32,
) -> Option<usize> {
    let rank = |&(j, r): &(usize, [f32; 4])| {
        let inside = x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        (!inside, dist_axis(r[0], r[2], x), dist_axis(r[1], r[3], y), Some(j) != anchor)
    };
    bands.iter()
        .filter(|b| y >= b.0 && y < b.1)
        .flat_map(|b| boxes[b.2..b.3].iter().copied())
        .min_by(|p, q| {
            let (a, b) = (rank(p), rank(q));
            a.0.cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.total_cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        })
        .map(|(j, _)| j)
}
