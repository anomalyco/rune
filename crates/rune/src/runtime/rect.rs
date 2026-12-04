//! Edge rects (`[x0, y0, x1, y1]`) and pixel rects: the unions and intersections the paint,
//! turn and damage paths share, so each stops carrying its own copy of the same four min/maxes.

/// `[x0, y0, x1, y1]` with the smallest box holding both.
#[inline(always)]
pub(crate) fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// `[x0, y0, x1, y1]` with the overlap of both (inverted when they don't meet).
#[inline(always)]
pub(crate) fn intersect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

/// `a` with `b`'s `[x, y, w, h]` box folded in.
#[inline(always)]
#[allow(dead_code)]
pub(crate) fn union_xywh(a: [f32; 4], [x, y, w, h]: [f32; 4]) -> [f32; 4] {
    union(a, [x, y, x + w, y + h])
}

/// `rect` inset by `[left, top, right, bottom]` points (positive values move the edges in).
#[inline(always)]
pub(crate) fn inset_edge(rect: [f32; 4], [left, top, right, bottom]: [f32; 4]) -> [f32; 4] {
    [rect[0] + left, rect[1] + top, rect[2] - right, rect[3] - bottom]
}

/// `[x0, y0, x1, y1]` pixels with the smallest box holding both.
#[inline(always)]
#[allow(dead_code)]
pub(crate) fn union_u32(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

#[cfg(test)]
#[path = "rect/tests.rs"]
mod tests;
