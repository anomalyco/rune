//! [`PolygonBuffer`]: reusable per-frame edge storage for closed polygon and multi-contour path
//! primitives in device pixels.

#![forbid(unsafe_code)]

use crate::Prim;

/// Maximum number of polygon edges supported in a single [`PolygonBuffer`].
///
/// Matches the exact contiguous integer range of `f32` (`2^24`) so edge offsets and counts stored
/// inside [`Prim::radii`] remain lossless without subnormal or `NaN` bit patterns.
pub const MAX_POLYGON_EDGES: usize = 1 << 24;

/// Reusable per-frame storage for closed polygon and multi-contour path edges (device pixels).
///
/// Each edge is packed as `[ax, ay, bx, by]` (16 bytes). Build [`Prim`] values with
/// [`Self::push_polygon`], [`Self::push_contours`], or [`Self::push_rotated_rect`], then pass the
/// buffer to [`crate::LightRenderer::render_with_polygons`].
///
/// Multiple closed contours pushed in one [`Self::push_contours`] call combine with the even-odd
/// fill rule, so an outer contour plus one or more inner contours forms a polygon with holes or a
/// flattened closed vector path. Winding order (clockwise or counter-clockwise) does not matter.
///
/// Per-pixel SDF evaluation scales linearly with a primitive's edge count inside its axis-aligned
/// bounding box (and within the 256 px field clamp radius during the half-resolution field pass).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PolygonBuffer {
    edges: Vec<[f32; 4]>,
}

impl PolygonBuffer {
    /// Creates an empty buffer without allocating.
    pub const fn new() -> Self {
        Self { edges: Vec::new() }
    }

    /// Creates an empty buffer with capacity for `edges` segments.
    pub fn with_capacity(edges: usize) -> Self {
        Self { edges: Vec::with_capacity(edges) }
    }

    /// Removes all edges while keeping the allocated capacity for reuse on the next frame.
    pub fn clear(&mut self) {
        self.edges.clear();
    }

    /// Returns `true` when the buffer holds no edges.
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    /// Returns the total number of stored edges.
    pub fn len(&self) -> usize {
        self.edges.len()
    }

    /// Returns the packed `[ax, ay, bx, by]` edge slice in device pixels.
    pub fn edges(&self) -> &[[f32; 4]] {
        &self.edges
    }

    /// Appends a single closed polygon (convex or concave, CW or CCW) in device pixels and returns
    /// a flat [`Prim`] referencing it.
    ///
    /// A repeated closing vertex equal to the first vertex and consecutive duplicate vertices are
    /// ignored. Degenerate inputs (fewer than 3 distinct edges, non-finite coordinates, or
    /// exceeding [`MAX_POLYGON_EDGES`]) produce an empty polygon primitive that casts and receives
    /// nothing.
    pub fn push_polygon(&mut self, points: &[[f32; 2]]) -> Prim {
        self.push_contours(&[points])
    }

    /// Appends one or more closed contours in device pixels as a single even-odd [`Prim`].
    ///
    /// Use this for polygons with holes or flattened multi-subpath closed vector paths. Contours
    /// with non-finite coordinates or fewer than 3 non-zero edges are skipped; if no valid contour
    /// remains, the bounding box overflows `f32`, or adding the primitive would exceed
    /// [`MAX_POLYGON_EDGES`], the buffer is left unchanged and an empty polygon [`Prim`] is
    /// returned.
    pub fn push_contours(&mut self, contours: &[&[[f32; 2]]]) -> Prim {
        let start = self.edges.len();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for &contour in contours {
            if contour.len() < 3 || contour.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
                continue;
            }
            let contour_start = self.edges.len();
            let first = contour[0];
            let mut prev = first;
            for &pt in &contour[1..] {
                if pt == prev {
                    continue;
                }
                if self.edges.len() >= MAX_POLYGON_EDGES {
                    self.edges.truncate(start);
                    return empty_polygon();
                }
                self.edges.push([prev[0], prev[1], pt[0], pt[1]]);
                prev = pt;
            }
            if prev != first {
                if self.edges.len() >= MAX_POLYGON_EDGES {
                    self.edges.truncate(start);
                    return empty_polygon();
                }
                self.edges.push([prev[0], prev[1], first[0], first[1]]);
            }
            if self.edges.len() - contour_start < 3 {
                self.edges.truncate(contour_start);
                continue;
            }
            for e in &self.edges[contour_start..] {
                min_x = min_x.min(e[0]);
                min_y = min_y.min(e[1]);
                max_x = max_x.max(e[0]);
                max_y = max_y.max(e[1]);
            }
        }

        let count = self.edges.len() - start;
        let w = max_x - min_x;
        let h = max_y - min_y;
        if count < 3 || !w.is_finite() || !h.is_finite() {
            self.edges.truncate(start);
            return empty_polygon();
        }
        Prim::from_polygon_range([min_x, min_y, w, h], start as u32, count as u32)
    }

    /// Appends a rectangle of size `w`×`h` centred at `(cx, cy)` rotated by `angle_rad` radians
    /// (clockwise in y-down device pixels) and returns a flat [`Prim`] referencing it.
    pub fn push_rotated_rect(&mut self, cx: f32, cy: f32, w: f32, h: f32, angle_rad: f32) -> Prim {
        if !(cx.is_finite() && cy.is_finite() && w.is_finite() && h.is_finite() && angle_rad.is_finite())
            || w <= 0.0
            || h <= 0.0
        {
            return empty_polygon();
        }
        let (s, c) = angle_rad.sin_cos();
        let hw = w * 0.5;
        let hh = h * 0.5;
        let rot = |x: f32, y: f32| [cx + x * c - y * s, cy + x * s + y * c];
        let corners = [rot(-hw, -hh), rot(hw, -hh), rot(hw, hh), rot(-hw, hh)];
        self.push_polygon(&corners)
    }
}

#[inline]
fn empty_polygon() -> Prim {
    Prim::from_polygon_range([0.0; 4], 0, 0)
}

/// Exact even-odd signed distance from `p` to `edges[start..start + count]`, matching
/// `poly_range` and `poly_edge_step` in `shaders/common.wgsl`.
pub(crate) fn sd_polygon_edges(edges: &[[f32; 4]], start_f: f32, count_f: f32, p: [f32; 2]) -> f32 {
    let total_len = edges.len().min(MAX_POLYGON_EDGES);
    let total_f = total_len as f32;
    if !(start_f >= 0.0) || !(count_f >= 3.0) || !(total_f >= 3.0) || start_f > total_f || count_f > total_f {
        return 1e4;
    }
    let start = (start_f + 0.5) as usize;
    let count = (count_f + 0.5) as usize;
    if count < 3 || start > total_len || count > total_len - start {
        return 1e4;
    }
    let mut d2 = 1e20f32;
    let mut s = 1.0f32;
    for seg in &edges[start..start + count] {
        let ex = seg[2] - seg[0];
        let ey = seg[3] - seg[1];
        let wx = p[0] - seg[0];
        let wy = p[1] - seg[1];
        let ee = (ex * ex + ey * ey).max(1e-12);
        let t = ((wx * ex + wy * ey) / ee).clamp(0.0, 1.0);
        let vx = wx - ex * t;
        let vy = wy - ey * t;
        let vd = vx * vx + vy * vy;
        if vd < d2 {
            d2 = vd;
        }
        let c0 = p[1] >= seg[1];
        let c1 = p[1] < seg[3];
        let c2 = ex * wy > ey * wx;
        if (c0 && c1 && c2) || (!c0 && !c1 && !c2) {
            s = -s;
        }
    }
    s * d2.sqrt()
}

#[cfg(test)]
#[path = "poly_tests.rs"]
mod tests;
