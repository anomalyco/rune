//! Sub-pixel boundary sliver and small-fill AA detection plus translation-invariant mask-anchor
//! calculation for `shape::mask`.

use super::{MAX_MASK_PIXELS, MAX_MASK_SIDE};

/// Returns `true` when any triangulated boundary triangle is a sub-pixel sliver in device pixels
/// whose hard shared interior edge(s) would clip away the 1 px AA ramp on its marked boundary edge.
pub(in super::super) fn has_aa_sliver_triangle(
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    k: [f32; 2],
) -> bool {
    const MIN_EDGE_LEN_SQ: f64 = 4.0; // >= 2.0 device px
    const MAX_ALT_SQ: f64 = 0.25; // < 0.5 device px
    const MAX_RATIO_SQ: f64 = 0.0025; // h / L < 0.05
    let (kx, ky) = (f64::from(k[0]), f64::from(k[1]));
    if !(kx.is_finite() && ky.is_finite() && kx != 0.0 && ky != 0.0) {
        return false;
    }
    let sc = |p: [f32; 2]| [f64::from(p[0]) * kx, f64::from(p[1]) * ky];
    for &([ia, ib, ic], aa) in tris {
        if aa == 0 || aa == 0b111 {
            continue;
        }
        let (Some(&pa), Some(&pb), Some(&pc)) = (verts.get(ia), verts.get(ib), verts.get(ic)) else {
            continue;
        };
        let (a, b, c) = (sc(pa), sc(pb), sc(pc));
        let area2 = ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs();
        let area2_sq = area2 * area2;
        if !area2_sq.is_finite() {
            continue;
        }
        for (bit, u, v) in [(1u32, a, b), (2u32, b, c), (4u32, c, a)] {
            if aa & bit == 0 {
                continue;
            }
            let (dx, dy) = (v[0] - u[0], v[1] - u[1]);
            let len_sq = dx * dx + dy * dy;
            if len_sq >= MIN_EDGE_LEN_SQ
                && area2_sq < MAX_ALT_SQ * len_sq
                && area2_sq < MAX_RATIO_SQ * len_sq * len_sq
            {
                return true;
            }
        }
    }
    false
}

/// Returns `true` for small multi-triangle solid fills (bounding box `<= 16 × 16` device px,
/// `>= 3` triangles, e.g. small dots and curved points) whose boundary triangles are narrower
/// than `0.75` device px even when every boundary edge is shorter than `2` device px.
///
/// Single triangles and 2-triangle quads/diamonds/arrowheads stay on `KIND_TRIANGLE`.
pub(super) fn has_small_fill_subpixel_tri(
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    k: [f32; 2],
) -> bool {
    const MAX_SMALL_SPAN: f64 = 28.0;
    const MAX_ALT_SQ: f64 = 1.0; // < 1.0 device px (full 1 px AA ramp)
    if tris.len() < 3 || verts.is_empty() {
        return false;
    }
    let (kx, ky) = (f64::from(k[0]), f64::from(k[1]));
    if !(kx.is_finite() && ky.is_finite() && kx != 0.0 && ky != 0.0) {
        return false;
    }
    let (mut x0, mut y0, mut x1, mut y1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &p in verts {
        let (x, y) = (f64::from(p[0]) * kx, f64::from(p[1]) * ky);
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
        if x1 - x0 > MAX_SMALL_SPAN || y1 - y0 > MAX_SMALL_SPAN {
            return false;
        }
    }
    if !(x1 > x0 && y1 > y0) {
        return false;
    }
    let sc = |p: [f32; 2]| [f64::from(p[0]) * kx, f64::from(p[1]) * ky];
    for &([ia, ib, ic], aa) in tris {
        if aa == 0 || aa == 0b111 {
            continue;
        }
        let (Some(&pa), Some(&pb), Some(&pc)) = (verts.get(ia), verts.get(ib), verts.get(ic)) else {
            continue;
        };
        let (a, b, c) = (sc(pa), sc(pb), sc(pc));
        let area2 = ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs();
        let area2_sq = area2 * area2;
        if !area2_sq.is_finite() {
            continue;
        }
        for (bit, u, v) in [(1u32, a, b), (2u32, b, c), (4u32, c, a)] {
            if aa & bit == 0 {
                continue;
            }
            let (dx, dy) = (v[0] - u[0], v[1] - u[1]);
            let len_sq = dx * dx + dy * dy;
            if len_sq > 1e-6 && area2_sq < MAX_ALT_SQ * len_sq {
                return true;
            }
        }
    }
    false
}

/// Computes a translation-invariant `(ox, oy, mw, mh)` mask anchor for a non-inverse antialiased
/// shape that fits inside (or within 64 px of) the viewport clip `[ix0, iy0, ix1, iy1]`.
///
/// Anchoring at `(px0 - 1, py0 - 1)` with a guaranteed >= 1 px transparent border lets a shape
/// shifting by sub-pixel amounts reuse the exact same cached coverage mask and atlas slot via
/// bilinear sampling instead of re-rasterizing and re-uploading every frame.
pub(super) fn anchored_mask_box(
    [px0, py0, px1, py1]: [f64; 4],
    [ix0, iy0, ix1, iy1]: [i32; 4],
) -> Option<(f64, f64, u32, u32)> {
    const MARGIN: f64 = 64.0;
    if px0 < f64::from(ix0) - MARGIN
        || py0 < f64::from(iy0) - MARGIN
        || px1 > f64::from(ix1) + MARGIN
        || py1 > f64::from(iy1) + MARGIN
    {
        return None;
    }
    let (raw_w, raw_h) = (px1 - px0, py1 - py0);
    if !(raw_w.is_finite() && raw_h.is_finite() && raw_w >= 0.0 && raw_h >= 0.0) {
        return None;
    }
    // Round span to 1/16 px before ceiling so f32 translation jitter does not flip mask size,
    // and add 3 px (>= 1 px empty border on each side even after rounding).
    let sw = ((raw_w * 16.0).round() * (1.0 / 16.0)).ceil();
    let sh = ((raw_h * 16.0).round() * (1.0 / 16.0)).ceil();
    if sw > f64::from(MAX_MASK_SIDE) || sh > f64::from(MAX_MASK_SIDE) {
        return None;
    }
    let (aw, ah) = (sw as u64 + 3, sh as u64 + 3);
    if aw > u64::from(MAX_MASK_SIDE) || ah > u64::from(MAX_MASK_SIDE) || aw * ah > MAX_MASK_PIXELS {
        return None;
    }
    Some((px0 - 1.0, py0 - 1.0, aw as u32, ah as u32))
}

/// Mask-routing policy passed into `try_push_fill_mask_inner`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MaskMode {
    /// Large, many-contour, self-intersecting, or huge-coordinate fallback.
    Auto,
    /// Forced mask (for example expanded stroke AA or planar-triangulation bypass).
    Forced,
    /// Optional sub-pixel sliver or small-fill AA mask; already triangulated, so it falls back to
    /// triangles while the outline changes from frame to frame.
    Sliver,
}

/// Active shape-node scope while `emit_shape_instances` paints one leaf with an `ImageAtlas`.
#[derive(Clone, Copy)]
struct SliverScope {
    node_id: u64,
    ordinal: u32,
    scaling: bool,
    deferred: bool,
    active: bool,
}

impl SliverScope {
    const EMPTY: Self = Self { node_id: 0, ordinal: 0, scaling: false, deferred: false, active: false };
}

rune_core::tls::thread_local! {
    static SLIVER_SCOPE: std::cell::Cell<SliverScope> = const { std::cell::Cell::new(SliverScope::EMPTY) };
}

struct ScopeGuard(SliverScope);

impl Drop for ScopeGuard {
    #[inline]
    fn drop(&mut self) {
        SLIVER_SCOPE.with(|c| c.set(self.0));
    }
}

/// Runs `f` with a per-node sliver-mask churn scope, returning `(result, deferred_any)`.
#[inline]
pub(in crate::runtime::paint) fn with_sliver_scope<R>(
    node_id: u64,
    scaling: bool,
    f: impl FnOnce() -> R,
) -> (R, bool) {
    let prev = SLIVER_SCOPE.with(|c| {
        let p = c.get();
        c.set(SliverScope { node_id, ordinal: 0, scaling, deferred: false, active: true });
        p
    });
    let _guard = ScopeGuard(prev);
    let out = f();
    let deferred = SLIVER_SCOPE.with(|c| c.get().deferred);
    (out, deferred)
}

/// Allocates the next `(slot_id, scaling)` within the active node scope for `atlas_id`.
#[inline]
pub(super) fn next_slot(atlas_id: u64) -> Option<(u64, bool)> {
    if atlas_id == 0 {
        return None;
    }
    SLIVER_SCOPE.with(|c| {
        let mut s = c.get();
        if !s.active {
            return None;
        }
        let ord = s.ordinal;
        s.ordinal = ord.wrapping_add(1);
        c.set(s);
        let id = super::mix64(super::mix64(atlas_id, s.node_id), u64::from(ord));
        Some((id, s.scaling))
    })
}

/// Marks the active node scope as having deferred at least one sliver mask to triangles.
#[inline]
pub(super) fn mark_deferred() {
    SLIVER_SCOPE.with(|c| {
        let mut s = c.get();
        if s.active {
            s.deferred = true;
            c.set(s);
        }
    });
}

const MAX_SLIVER_SLOTS: usize = 128;
/// Paint frames without seeing a sliver slot before its churn history expires.
const SLIVER_SLOT_STALE_FRAMES: u64 = 8;

#[derive(Clone, Copy)]
struct SliverSlot {
    id: u64,
    h1: u64,
    h2: u64,
    last_frame: u64,
    deferred: bool,
}

/// Bounded per-thread tracker of the most recent outline hash seen for each `(atlas, node, fill)`
/// sliver-mask slot. Kept as a flat `Vec` to avoid instantiating an extra `HashMap` in wasm builds.
#[derive(Default)]
pub(super) struct SliverTracker {
    slots: Vec<SliverSlot>,
}

impl SliverTracker {
    pub(super) fn record(&mut self, id: u64, h1: u64, h2: u64, frame: u64, deferred: bool) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.id == id) {
            *slot = SliverSlot { id, h1, h2, last_frame: frame, deferred };
        } else {
            self.insert_new(SliverSlot { id, h1, h2, last_frame: frame, deferred });
        }
    }

    /// Returns `true` when a cache-missing sliver fill should rasterize an AAA coverage mask now,
    /// or `false` when its outline is actively changing (or scaling) and should draw as triangles.
    pub(super) fn allow_rasterize(
        &mut self,
        id: u64,
        h1: u64,
        h2: u64,
        frame: u64,
        scaling: bool,
    ) -> bool {
        if scaling {
            self.record(id, h1, h2, frame, true);
            return false;
        }
        if let Some(slot) = self.slots.iter_mut().find(|s| s.id == id) {
            let same_outline = slot.h1 == h1 && slot.h2 == h2;
            let allow = if slot.last_frame == frame {
                // Same-frame retry (e.g. spatial spill): keep the earlier decision.
                same_outline && !slot.deferred
            } else if same_outline {
                // Same outline painted on an earlier frame: settled, promote to AAA mask.
                true
            } else {
                // Outline changed since a recent frame: stay on triangles until it holds still.
                frame.saturating_sub(slot.last_frame) > SLIVER_SLOT_STALE_FRAMES
            };
            *slot = SliverSlot { id, h1, h2, last_frame: frame, deferred: !allow };
            return allow;
        }
        // First paint of a slot rasterizes immediately so static shapes and single-frame renders
        // keep crisp AAA edges without waiting for a second frame.
        self.insert_new(SliverSlot { id, h1, h2, last_frame: frame, deferred: false });
        true
    }

    fn insert_new(&mut self, entry: SliverSlot) {
        if self.slots.len() < MAX_SLIVER_SLOTS {
            self.slots.push(entry);
        } else if let Some(oldest) = self.slots.iter_mut().min_by_key(|s| s.last_frame) {
            *oldest = entry;
        }
    }

    pub(super) fn prune(&mut self, frame: u64, max_age: u64) {
        if self.slots.is_empty() {
            return;
        }
        let cutoff = frame.saturating_sub(max_age.min(SLIVER_SLOT_STALE_FRAMES));
        self.slots.retain(|s| s.last_frame >= cutoff);
    }

    pub(super) fn trim(&mut self) {
        if self.slots.is_empty() && self.slots.capacity() > 0 {
            self.slots = Vec::new();
        }
    }

    pub(super) fn clear(&mut self) {
        self.slots = Vec::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_defers_changing_outline_and_promotes_when_still() {
        let mut t = SliverTracker::default();
        // First paint rasterizes immediately.
        assert!(t.allow_rasterize(1, 10, 20, 1, false));
        // Changing outline on subsequent frames stays on triangles.
        assert!(!t.allow_rasterize(1, 11, 21, 2, false));
        // Same-frame retry preserves the deferred decision.
        assert!(!t.allow_rasterize(1, 11, 21, 2, false));
        // Skipping a frame (no sliver on frame 3) still detects churn within the stale window.
        assert!(!t.allow_rasterize(1, 12, 22, 4, false));
        // Repeating the same outline on a later frame promotes back to AAA mask.
        assert!(t.allow_rasterize(1, 12, 22, 5, false));
        // After cache hits, a new outline immediately defers.
        t.record(1, 12, 22, 10, false);
        assert!(!t.allow_rasterize(1, 13, 23, 11, false));
        // Past the stale window, a fresh outline rasterizes immediately again.
        assert!(t.allow_rasterize(1, 14, 24, 11 + SLIVER_SLOT_STALE_FRAMES + 1, false));
    }

    #[test]
    fn tracker_defers_while_scaling_and_bounds_capacity() {
        let mut t = SliverTracker::default();
        assert!(!t.allow_rasterize(7, 1, 2, 1, true));
        assert!(t.allow_rasterize(7, 1, 2, 2, false));

        for i in 0..(MAX_SLIVER_SLOTS as u64 + 32) {
            let _ = t.allow_rasterize(100 + i, i, i, 10 + i, false);
        }
        assert_eq!(t.slots.len(), MAX_SLIVER_SLOTS);
        let latest = 10 + MAX_SLIVER_SLOTS as u64 + 32;
        t.prune(latest + SLIVER_SLOT_STALE_FRAMES + 1, 16);
        assert!(t.slots.is_empty());
        t.trim();
        assert_eq!(t.slots.capacity(), 0);
    }
}