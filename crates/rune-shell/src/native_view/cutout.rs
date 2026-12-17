//! Pure-Rust window-point cutout geometry, rounded-rectangle hit testing, and Core Animation
//! mask planning for non-modal overlays drawn above hosted [`NativeView`](super::NativeView)s.
//!
//! Kept platform-independent so every edge-clip, rounded-corner hit test, and boolean rectangle
//! subtraction path runs under deterministic unit tests on all targets.

#![cfg_attr(not(any(target_os = "macos", target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]

use crate::Occluder;

/// Edge-trim tolerance in window points when deciding whether a cutout corner was clipped by
/// `ClipView`'s boundary (matching `runtime::elements::occluders::CLIP_EDGE_EPS`).
const CLIP_EDGE_EPS: f64 = 0.01;
/// Conservative cap on rectangle splits during overlapping boolean subtraction so pathological
/// overlapping overlay stacks remain bounded.
#[doc(hidden)] pub const MAX_SUBTRACT_RECTS: usize = 1024;

/// One occluding surface in `ClipView`-local window points (`[0, 0, clip_w, clip_h]`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ClipCutout {
    /// Clipped `[x, y, width, height]` relative to `ClipView`'s top-left corner, always inside
    /// `[0, 0, clip_w, clip_h]` with `width > 0.0 && height > 0.0`.
    #[doc(hidden)] pub rect: [f64; 4],
    /// Per-corner radii `[top_left, top_right, bottom_right, bottom_left]` in window points,
    /// zeroed along edges trimmed by `ClipView`'s bounds and normalized so adjacent radii never
    /// exceed their shared edge length.
    #[doc(hidden)] pub radii: [f64; 4],
}

/// Core Animation `CAShapeLayer` mask strategy chosen by [`plan_mask`].
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum MaskPlan {
    /// No occluders intersect the clip rect: clear `CALayer.mask` (`nil`).
    #[default]
    None,
    /// Occluders completely cover the clip rect: empty mask path (hides the view visually).
    FullyOccluded,
    /// Cutouts are pairwise disjoint: single even-odd `CGPath` containing `[0, 0, w, h]` plus
    /// each rounded-rect cutout in `cutouts`.
    EvenOddCutouts,
    /// Two or more cutouts overlap each other: pairwise-disjoint visible rectangles
    /// `[0, 0, w, h] \ (H_0 ∪ H_1 ∪ ...)` rendered with non-zero fill rule so overlapping holes
    /// never invert back to visible under even-odd parity.
    DisjointVisibleRects(Vec<[f64; 4]>),
}

/// Normalizes per-corner radii `[tl, tr, br, bl]` to non-negative finite values whose adjacent
/// sums never exceed `(w, h)` (matching CSS / CoreGraphics rounded-rectangle rules).
#[inline]
fn normalize_radii(raw: [f64; 4], w: f64, h: f64) -> [f64; 4] {
    if w <= 0.0 || h <= 0.0 {
        return [0.0; 4];
    }
    let mut r = raw.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let mut f = 1.0_f64;
    for (sum, span) in [
        (r[0] + r[1], w),
        (r[3] + r[2], w),
        (r[0] + r[3], h),
        (r[1] + r[2], h),
    ] {
        if sum > span && sum > 0.0 {
            f = f.min(span / sum);
        }
    }
    if f < 1.0 {
        r = r.map(|v| v * f);
    }
    r
}

/// Converts physical-pixel [`Occluder`]s from [`super::NativeViewDraw::occluders`] into
/// `ClipView`-local window-point [`ClipCutout`]s clipped against `[0, 0, clip_w, clip_h]`.
#[doc(hidden)] pub fn clip_cutouts_from_draw(
    clip_frame: [f64; 4],
    occluders: &[Occluder],
    scale: f32,
) -> Vec<ClipCutout> {
    let cw = clip_frame[2].max(0.0);
    let ch = clip_frame[3].max(0.0);
    if cw <= 0.0 || ch <= 0.0 || occluders.is_empty() {
        return Vec::new();
    }
    let s = f64::from(scale.max(1e-3));
    let cx = clip_frame[0];
    let cy = clip_frame[1];
    let mut out = Vec::with_capacity(occluders.len());
    for occ in occluders {
        if !occ.rect.iter().all(|v| v.is_finite()) || occ.rect[2] <= 0.0 || occ.rect[3] <= 0.0 {
            continue;
        }
        let raw_x0 = f64::from(occ.rect[0]) / s - cx;
        let raw_y0 = f64::from(occ.rect[1]) / s - cy;
        let raw_x1 = f64::from(occ.rect[0] + occ.rect[2]) / s - cx;
        let raw_y1 = f64::from(occ.rect[1] + occ.rect[3]) / s - cy;
        if !raw_x0.is_finite() || !raw_y0.is_finite() || !raw_x1.is_finite() || !raw_y1.is_finite()
        {
            continue;
        }
        let x0 = raw_x0.max(0.0);
        let y0 = raw_y0.max(0.0);
        let x1 = raw_x1.min(cw);
        let y1 = raw_y1.min(ch);
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let clip_l = x0 > raw_x0 + CLIP_EDGE_EPS;
        let clip_t = y0 > raw_y0 + CLIP_EDGE_EPS;
        let clip_r = x1 < raw_x1 - CLIP_EDGE_EPS;
        let clip_b = y1 < raw_y1 - CLIP_EDGE_EPS;
        let scaled_r = occ.radii.map(|v| {
            if v.is_finite() { f64::from(v.abs()) / s } else { 0.0 }
        });
        let trimmed = [
            if clip_l || clip_t { 0.0 } else { scaled_r[0] },
            if clip_r || clip_t { 0.0 } else { scaled_r[1] },
            if clip_r || clip_b { 0.0 } else { scaled_r[2] },
            if clip_l || clip_b { 0.0 } else { scaled_r[3] },
        ];
        let radii = normalize_radii(trimmed, w, h);
        out.push(ClipCutout { rect: [x0, y0, w, h], radii });
    }
    out
}

/// Whether `ClipView`-local point `(x, y)` lies inside rounded cutout `c`.
#[inline]
#[doc(hidden)] pub fn point_in_cutout(x: f64, y: f64, c: &ClipCutout) -> bool {
    let [rx, ry, rw, rh] = c.rect;
    if x < rx || x > rx + rw || y < ry || y > ry + rh {
        return false;
    }
    let [tl, tr, br, bl] = c.radii;
    if tl > 0.0 && x < rx + tl && y < ry + tl {
        let dx = (rx + tl) - x;
        let dy = (ry + tl) - y;
        return dx * dx + dy * dy <= tl * tl;
    }
    if tr > 0.0 && x > rx + rw - tr && y < ry + tr {
        let dx = x - (rx + rw - tr);
        let dy = (ry + tr) - y;
        return dx * dx + dy * dy <= tr * tr;
    }
    if br > 0.0 && x > rx + rw - br && y > ry + rh - br {
        let dx = x - (rx + rw - br);
        let dy = y - (ry + rh - br);
        return dx * dx + dy * dy <= br * br;
    }
    if bl > 0.0 && x < rx + bl && y > ry + rh - bl {
        let dx = (rx + bl) - x;
        let dy = y - (ry + rh - bl);
        return dx * dx + dy * dy <= bl * bl;
    }
    true
}

/// Whether `ClipView`-local point `(x, y)` lies inside any cutout in `cutouts`.
#[inline]
#[doc(hidden)] pub fn point_in_cutouts(x: f64, y: f64, cutouts: &[ClipCutout]) -> bool {
    cutouts.iter().any(|c| point_in_cutout(x, y, c))
}

/// Whether `ClipView`-local point `(x, y)` is visually masked out by `plan` (using `cutouts`
/// when `plan` is [`MaskPlan::EvenOddCutouts`]).
///
/// Guarantees exact parity between visual masking (`CAShapeLayer`) and pointer hit testing
/// (`hitTest:`): when overlapping rounded cutouts fall back to square-subtracted
/// [`MaskPlan::DisjointVisibleRects`] (or [`MaskPlan::FullyOccluded`]), masked-out corners are
/// also blocked from hit-testing so invisible regions are never clickable.
#[inline]
#[doc(hidden)] pub fn point_occluded_by_mask(
    x: f64,
    y: f64,
    cutouts: &[ClipCutout],
    plan: &MaskPlan,
) -> bool {
    match plan {
        MaskPlan::None => false,
        MaskPlan::FullyOccluded => true,
        MaskPlan::EvenOddCutouts => point_in_cutouts(x, y, cutouts),
        MaskPlan::DisjointVisibleRects(visible) => {
            !visible.iter().any(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
        }
    }
}

/// Resolved occlusion mask state shared between Core Animation `CAShapeLayer` rendering and
/// `hitTest:` pointer passthrough so visual masking and hit-testing always match identically.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct ClipMask {
    #[doc(hidden)] pub cutouts: Vec<ClipCutout>,
    #[doc(hidden)] pub plan: MaskPlan,
}

impl ClipMask {
    /// Computes the exact [`MaskPlan`] for `cutouts` against `[0, 0, clip_w, clip_h]` and pairs
    /// them so callers render and hit-test against identical geometry.
    #[doc(hidden)] pub fn new(clip_w: f64, clip_h: f64, cutouts: Vec<ClipCutout>) -> Self {
        let plan = plan_mask(clip_w, clip_h, &cutouts);
        Self { cutouts, plan }
    }

    /// Whether `ClipView`-local point `(x, y)` is visually masked out (and must pass hit-tests
    /// through to Rune beneath the hosted view).
    #[inline]
    #[doc(hidden)] pub fn occludes_point(&self, x: f64, y: f64) -> bool {
        point_occluded_by_mask(x, y, &self.cutouts, &self.plan)
    }
}

/// Whether any two cutouts' bounding rectangles strictly overlap each other.
#[doc(hidden)] pub fn any_cutouts_overlap(cutouts: &[ClipCutout]) -> bool {
    for i in 0..cutouts.len() {
        let a = cutouts[i].rect;
        let (ax0, ay0, ax1, ay1) = (a[0], a[1], a[0] + a[2], a[1] + a[3]);
        for b_cut in &cutouts[i + 1..] {
            let b = b_cut.rect;
            if ax0 < b[0] + b[2] && ax1 > b[0] && ay0 < b[1] + b[3] && ay1 > b[1] {
                return true;
            }
        }
    }
    false
}

/// Bounding union `[x0, y0, x1, y1]` of all positive-area holes in `holes`.
fn rect_union(holes: &[ClipCutout]) -> Option<[f64; 4]> {
    let mut union: Option<[f64; 4]> = None;
    for hole in holes {
        if hole.rect[2] <= 0.0 || hole.rect[3] <= 0.0 {
            continue;
        }
        let b = [
            hole.rect[0],
            hole.rect[1],
            hole.rect[0] + hole.rect[2],
            hole.rect[1] + hole.rect[3],
        ];
        union = Some(match union {
            Some(u) => [u[0].min(b[0]), u[1].min(b[1]), u[2].max(b[2]), u[3].max(b[3])],
            None => b,
        });
    }
    union
}

/// Subtracts one axis-aligned box `h = [x0, y0, x1, y1]` from `rects`, writing pairwise-disjoint
/// visible fragments into `out`. Returns `false` immediately before pushing any fragment that
/// would push `out.len()` past `limit`.
fn subtract_one_bounded(
    rects: &[[f64; 4]],
    h: [f64; 4],
    limit: usize,
    out: &mut Vec<[f64; 4]>,
) -> bool {
    out.clear();
    let mut push = |r: [f64; 4]| -> bool {
        if out.len() >= limit {
            return false;
        }
        out.push(r);
        true
    };
    for &r in rects {
        if h[2] <= r[0] || h[0] >= r[2] || h[3] <= r[1] || h[1] >= r[3] {
            if !push(r) {
                return false;
            }
            continue;
        }
        if h[1] > r[1] && !push([r[0], r[1], r[2], h[1]]) {
            return false;
        }
        if h[3] < r[3] && !push([r[0], h[3], r[2], r[3]]) {
            return false;
        }
        let mid_y0 = r[1].max(h[1]);
        let mid_y1 = r[3].min(h[3]);
        if mid_y1 > mid_y0 {
            if h[0] > r[0] && !push([r[0], mid_y0, h[0], mid_y1]) {
                return false;
            }
            if h[2] < r[2] && !push([h[2], mid_y0, r[2], mid_y1]) {
                return false;
            }
        }
    }
    true
}

/// Exact boolean subtraction `base \ (holes[0] ∪ holes[1] ∪ ...)`, returning at most
/// [`MAX_SUBTRACT_RECTS`] pairwise-disjoint visible `[x, y, w, h]` rectangles whose union is a
/// conservative subset of the uncovered region of `base` (never uncovering any hole).
#[doc(hidden)] pub fn subtract_rects(base: [f64; 4], holes: &[ClipCutout]) -> Vec<[f64; 4]> {
    if base[2] <= 0.0 || base[3] <= 0.0 {
        return Vec::new();
    }
    let root = [base[0], base[1], base[0] + base[2], base[1] + base[3]];
    let mut rects = vec![root];
    let mut next = Vec::new();
    for (idx, hole) in holes.iter().enumerate() {
        if hole.rect[2] <= 0.0 || hole.rect[3] <= 0.0 {
            continue;
        }
        let h = [
            hole.rect[0],
            hole.rect[1],
            hole.rect[0] + hole.rect[2],
            hole.rect[1] + hole.rect[3],
        ];
        if subtract_one_bounded(&rects, h, MAX_SUBTRACT_RECTS, &mut next) {
            std::mem::swap(&mut rects, &mut next);
            if rects.is_empty() {
                break;
            }
            continue;
        }
        // Defensive strict cap: try folding all remaining holes into one union bounding box first;
        // if even that would exceed `MAX_SUBTRACT_RECTS`, fall back to subtracting the full union
        // of all holes from `base` (at most 4 disjoint rectangles, strictly `<= MAX_SUBTRACT_RECTS`).
        if let Some(rem_union) = rect_union(&holes[idx..])
            && subtract_one_bounded(&rects, rem_union, MAX_SUBTRACT_RECTS, &mut next)
        {
            std::mem::swap(&mut rects, &mut next);
        } else if let Some(all_union) = rect_union(holes) {
            subtract_one_bounded(&[root], all_union, MAX_SUBTRACT_RECTS, &mut next);
            std::mem::swap(&mut rects, &mut next);
        }
        break;
    }
    rects
        .into_iter()
        .filter_map(|e| {
            let (w, h) = (e[2] - e[0], e[3] - e[1]);
            (w > 0.0 && h > 0.0).then_some([e[0], e[1], w, h])
        })
        .collect()
}

/// Chooses the exact Core Animation [`MaskPlan`] for a `ClipView` of size `(clip_w, clip_h)`
/// occluded by `cutouts`.
#[doc(hidden)] pub fn plan_mask(clip_w: f64, clip_h: f64, cutouts: &[ClipCutout]) -> MaskPlan {
    if cutouts.is_empty() || clip_w <= 0.0 || clip_h <= 0.0 {
        return MaskPlan::None;
    }
    let fully_covered = cutouts.iter().any(|c| {
        c.rect[0] <= CLIP_EDGE_EPS
            && c.rect[1] <= CLIP_EDGE_EPS
            && c.rect[0] + c.rect[2] >= clip_w - CLIP_EDGE_EPS
            && c.rect[1] + c.rect[3] >= clip_h - CLIP_EDGE_EPS
            && c.radii == [0.0; 4]
    });
    if fully_covered {
        return MaskPlan::FullyOccluded;
    }
    if !any_cutouts_overlap(cutouts) {
        return MaskPlan::EvenOddCutouts;
    }
    let visible = subtract_rects([0.0, 0.0, clip_w, clip_h], cutouts);
    if visible.is_empty() {
        MaskPlan::FullyOccluded
    } else {
        MaskPlan::DisjointVisibleRects(visible)
    }
}
