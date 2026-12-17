//! Paint-time pixel snapping (`El::pixel_snap`). Layout stays fractional; only where a box's
//! fill, border and clips land on the device grid changes, so a 1.1 pt gap at 2× still draws
//! hard edges.
//!
//! Edges snap, not origin plus size: each of a box's four edges rounds to the nearest device
//! pixel, so two boxes that share an edge round it the same way and meet with no seam or
//! overlap. A box at least half a pixel across keeps at least one pixel; a thinner one keeps
//! its exact edges on that axis rather than vanish.
//!
//! Motion: a moving box's edges are corrected toward the rounding of where it comes to rest
//! (every track at its target), not of where it is, so it glides at full sub-pixel precision
//! with no stepping. When the rest changes, each edge eases from the correction it drew with
//! at that moment to the new rest's, in proportion to how far it has left to travel, so a
//! motion starts where the box was and its last frame is the snapped resting rect: no jump at
//! either end. Boxes that move together share their progress, so a child keeps its place
//! against its parent's edges as both glide. Translations that are not animation tracks
//! (scroll offsets, sticky shifts, rows growing above) move a whole subtree together: they snap
//! as one rounded translation, so the rows of a scrolling list stay crisp and keep their
//! spacing every frame. A scaled subtree doesn't snap while the scale moves its edges by a
//! pixel or more; over the last pixel of a scale settling at 1 the snap fades in, so it lands
//! without a jump either. Turned subtrees don't snap.
//!
//! Scaled layers: a node with its own scale (a zoomed canvas, a pressed button) heads a layer,
//! and its subtree snaps against the grid where the scale puts it once the layer holds still.
//! While the layer moves (a zoom, a pinch, a spring), its content draws at its exact sub-pixel
//! edges, except that each box lets go of its resting correction over the first pixel that box
//! moves, so content at the pivot stays put. Once the layer holds still the correction to the
//! grid eases in over [`SETTLE`], so a zoom ends with no pop. Nothing depends on where a box
//! sits against the pivot: whether the layer moves is how far it moves points of the window,
//! and how near its scale is to 1 is one value for the whole layer, how far the scale moves the
//! layer's edges or points of the window. Two layers that draw a point in the same place snap it alike, wherever each
//! is anchored, except while a scale is within a pixel of 1, where each lands on the unscaled
//! grid.
//!
//! Centring: a box whose resting edges sit centred in its parent's on an axis keeps equal
//! whole-pixel gaps to its parent's resting rounding there, and gives up to a pixel of its size
//! for it, as a 16 pt knob in a 20 pt track at 1.25× can't sit 2.5 px from each edge on whole
//! pixels. The gap rounds by size, not position, so the same control draws alike wherever it
//! sits. It is decided at rest, so a glide eases into and out of it.


use rune_motion::{NodeId, Presented, Rect};

use crate::runtime::HashMap;

#[doc(hidden)] pub mod edges;
#[doc(hidden)] pub mod layer;
#[doc(hidden)] pub mod rigid;
use layer::{IDENTITY, Layer, LayerPhase, LayerPose, LayerSnap, NO_LAYER, affine, far, reach, scale_map};
use edges::{snap_with_shift_cap, start};
#[cfg(any(test, feature = "test-helpers"))]
use edges::snap_with;
#[doc(hidden)] pub use edges::{frames, hairline, line_width, offset_delta_px, offset_snap_rect, resting, snap, snap_with_shift};
#[doc(hidden)] pub use rigid::{RIGID_EPS, rigid_shift_px};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use rigid::RIGID_SETTLE;

/// How far each edge of a moving node is from where it comes to rest (device px), and that
/// resting rect (points), which keys its glide.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Motion {
    #[doc(hidden)] pub by: [f32; 4],
    #[doc(hidden)] pub rest: [f32; 4],
    /// The scale `by` is drawn at: 1 for the unscaled rect, a layer's scale for the drawn one.
    #[doc(hidden)] pub k: f32,
}

/// `p`'s motion toward `rest`, the rect the scene gives while the node is moving. An anchored
/// element is placed from its anchor, not its frame, so its frame's motion doesn't move it; a
/// growth row draws its bottom edge at its top plus its current height.
#[doc(hidden)] pub fn motion(p: &Presented, rest: Option<Rect>, s: f32, anchored: bool, growth_row: bool) -> Option<Motion> {
    let rest = rest.filter(|_| !anchored)?;
    let (a, b) = (p.rect.edges(), rest.edges());
    let mut by: [f32; 4] = core::array::from_fn(|k| (a[k] - b[k]) * s);
    if growth_row {
        by[3] = by[1];
    }
    Some(Motion { by, rest: b, k: 1.0 })
}

/// Like [`motion`], built from pre-snapped current and resting device-pixel edges (`r_now`,
/// `r_rest`) so `r_now - by == r_rest` bit-for-bit without ±1/64 px quantization drift when
/// paint-only offset snapping (`off_d_rest`) shifts the exact rect before 1/64 px quantization.
#[doc(hidden)] pub fn motion_from_px(
    r_now: [f32; 4],
    r_rest: [f32; 4],
    rest_key: Rect,
    growth_row: bool,
) -> Motion {
    let mut by: [f32; 4] = core::array::from_fn(|k| r_now[k] - r_rest[k]);
    if growth_row {
        by[3] = by[1];
    }
    Motion { by, rest: rest_key.edges(), k: 1.0 }
}

/// Adds an animating `El::press_offset` residual `by_pt` (`current - target`, in points) onto `m`
/// (or builds a `Motion` from `raw_edges` in points), so pressed elements and their subtrees
/// glide sub-pixel smoothly and land snapped at rest.
#[doc(hidden)] pub fn with_offset_motion(m: Option<Motion>, raw_edges: [f32; 4], by_pt: [f32; 2], s: f32) -> Option<Motion> {
    if by_pt == [0.0; 2] {
        return m;
    }
    let [dx, dy] = by_pt;
    Some(match m {
        Some(mut m) => {
            m.by[0] += dx * s;
            m.by[2] += dx * s;
            m.by[1] += dy * s;
            m.by[3] += dy * s;
            m.rest[0] -= dx;
            m.rest[2] -= dx;
            m.rest[1] -= dy;
            m.rest[3] -= dy;
            m
        }
        None => Motion {
            by: [dx * s, dy * s, dx * s, dy * s],
            rest: [raw_edges[0] - dx, raw_edges[1] - dy, raw_edges[2] - dx, raw_edges[3] - dy],
            k: 1.0,
        },
    })
}

/// Adds an animating `El::live_w_frac` / `El::live_h_frac` edge delta (`cur_edges - rest_edges`,
/// in points) onto `m`, so smoothed fractional bars glide sub-pixel smoothly and land snapped.
#[doc(hidden)] pub fn with_frac_motion(m: Option<Motion>, cur_edges: [f32; 4], rest_edges: [f32; 4], s: f32) -> Option<Motion> {
    let by = core::array::from_fn(|k| (cur_edges[k] - rest_edges[k]) * s);
    if by == [0.0; 4] {
        return m;
    }
    Some(match m {
        Some(mut m) => {
            for k in 0..4 {
                m.by[k] += by[k];
                m.rest[k] += rest_edges[k] - cur_edges[k];
            }
            m
        }
        None => Motion { by, rest: rest_edges, k: 1.0 },
    })
}

/// How far a gliding box's top (device px) sits below its nearest whole pixel: its glyphs lay
/// out from that pixel (moved by the fraction its resting box sits off the grid, as at rest) and
/// move down by this ([`crate::text::TextSystem::set_glide`]), so they keep their place against
/// the box instead of stepping a pixel at a time, and its last frame lays out as rest does.
#[doc(hidden)] pub fn text_glide(top: f32) -> f32 {
    let g = top - top.round();
    if g.abs() < 1.0 / 64.0 { 0.0 } else { g }
}

/// One moving node's glide: its edges' corrections go from `from` to `to` (the resting rect's
/// rounding) as their motion goes from `span` to 0.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Glide {
    #[doc(hidden)] pub rest: [f32; 4],
    #[doc(hidden)] pub k: f32,
    /// Resting edges in device px, less the rigid translation.
    rest_px: [f32; 4],
    #[doc(hidden)] pub from: [f32; 4],
    #[doc(hidden)] pub to: [f32; 4],
    span: [f32; 4],
    seen: u32,
    /// The `paint_contained_self` resting origin (device px) this glide was computed against,
    /// or `[0.0; 2]` outside a `paint_contained_self` subtree.
    self_origin: [f32; 2],
    /// Paint-only whole-pixel offset snap delta (device px) this glide was computed against.
    off_d: [f32; 2],
    /// The parent's glide left and resting edges last frame, which edges with no span follow.
    follow: [f32; 4],
    #[doc(hidden)] pub parent: [f32; 4],
}

impl Glide {
    /// Edge `k`'s correction with `m` px left to travel. Past the start (a retarget that carries
    /// it further away) it holds the starting correction.
    #[doc(hidden)] pub fn at(&self, k: usize, to: f32, m: f32, follow: f32) -> f32 {
        quantize_px(to + (self.from[k] - to) * self.left(k, m, follow))
    }

    /// How much of edge `k`'s glide is left, 1 to 0. An edge that doesn't move goes with its
    /// parent's (`follow`), so its centring eases as the parent's edges glide around it.
    #[doc(hidden)] pub fn left(&self, k: usize, m: f32, follow: f32) -> f32 {
        if self.span[k].abs() > 1.0 / 64.0 { (m / self.span[k]).clamp(-1.0, 1.0) } else { follow }
    }
}

/// A box's edges (device px, less its rigid translation): `exact`, and `at` where it draws them.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Rest {
    #[doc(hidden)] pub exact: [f32; 4],
    #[doc(hidden)] pub at: [f32; 4],
}

/// A box's edges where it comes to rest, which its children centre against, where it is now,
/// which a child that starts to glide measures the correction it drew with against, and how
/// much of each edge's glide is left.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Parent {
    #[doc(hidden)] pub rest: Rest,
    #[doc(hidden)] pub now: Rest,
    #[doc(hidden)] pub left: [f32; 4],
}

impl Parent {
    /// Resting exact and snapped edges for child centre-snapping.
    #[inline]
    #[doc(hidden)] pub fn rest(&self) -> Rest {
        self.rest
    }

    /// How far its exact resting top-left sits from where it rests snapped (device px), `rigid`
    /// as it was snapped with: where a text inside lays out from, at rest and through a glide alike.
    #[doc(hidden)] pub fn exact_off(&self, rigid: [f32; 2]) -> [f32; 2] {
        core::array::from_fn(|a| self.rest.exact[a] + rigid[a] - self.rest.at[a] - round(rigid[a]))
    }

    /// Whether any edge of this parent is still gliding.
    #[inline]
    #[doc(hidden)] pub fn left_moving(&self) -> bool {
        self.left != [0.0; 4]
    }

    /// Shifts a non-gliding parent's exact and snapped horizontal edges by `(ddx_px, shift_x)`.
    #[inline]
    #[doc(hidden)] pub fn translate_rest_x(mut self, ddx_px: f32, shift_x: f32) -> Self {
        (self.rest.exact[0], self.rest.exact[2], self.now.exact[0], self.now.exact[2]) = (self.rest.exact[0] + ddx_px, self.rest.exact[2] + ddx_px, self.now.exact[0] + ddx_px, self.now.exact[2] + ddx_px);
        (self.rest.at[0], self.rest.at[2], self.now.at[0], self.now.at[2]) = (self.rest.at[0] + shift_x, self.rest.at[2] + shift_x, self.now.at[0] + shift_x, self.now.at[2] + shift_x);
        self
    }
    /// Updates a steady-target gliding parent's current horizontal edges and remaining glide progress.
    #[inline]
    #[doc(hidden)] pub fn advance_glide_x(mut self, free_x: [f32; 2], at_x: [f32; 2], left: [f32; 4]) -> Self {
        (self.now.exact[0], self.now.exact[2], self.now.at[0], self.now.at[2], self.left) = (free_x[0], free_x[1], at_x[0], at_x[1], left);
        self
    }
    /// True when `other` kept the same resting/vertical state while translating `now` horizontally by `(ddx_px, shift_x)`.
    #[inline]
    #[doc(hidden)] pub fn matches_gliding_x(&self, other: &Self, ddx_px: f32, shift_x: f32) -> bool {
        let eq = |a: f32, b: f32| a.to_bits() == b.to_bits() && !a.is_nan();
        (0..4).all(|k| eq(self.rest.exact[k], other.rest.exact[k]) && eq(self.rest.at[k], other.rest.at[k]))
            && eq(self.now.exact[0] + ddx_px, other.now.exact[0]) && eq(self.now.exact[2] + ddx_px, other.now.exact[2])
            && eq(self.now.exact[1], other.now.exact[1]) && eq(self.now.exact[3], other.now.exact[3])
            && eq(self.now.at[0] + shift_x, other.now.at[0]) && eq(self.now.at[2] + shift_x, other.now.at[2])
            && eq(self.now.at[1], other.now.at[1]) && eq(self.now.at[3], other.now.at[3]) && eq(self.left[1], other.left[1]) && eq(self.left[3], other.left[3])
    }

    /// Its bits, for `paint_keep`'s comparison of inherited snapping geometry.
    #[doc(hidden)] pub fn hash_bits(&self, h: &mut impl std::hash::Hasher) {
        for v in self.rest.exact.iter().chain(&self.rest.at).chain(&self.now.exact).chain(&self.now.at).chain(&self.left) {
            h.write_u32(v.to_bits());
        }
    }
}

/// Read-only preview of a steady-target horizontal spring glide for `PaintKeep` layout-shift reuse.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct KeptXGlidePreview {
    #[doc(hidden)] pub out_x: [f32; 2],
    #[doc(hidden)] pub prev_out_x: [f32; 2],
    #[doc(hidden)] pub shift_x: f32,
    #[doc(hidden)] pub exact_off_x: f32,
    #[doc(hidden)] pub left: [f32; 4],
}

/// Rigid pixel-snap context (device px) passed to [`Glides::snapped`] and [`Glides::glide`].
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct RigidSnap {
    #[doc(hidden)] pub rigid: [f32; 2],
    /// Effective rigid translation (device px): `rigid + rigid_corr` while gliding, `round(rigid)` at rest.
    #[doc(hidden)] pub shift: [f32; 2],
    /// Active ancestor `RigidGlide` per axis (including integer-aligned moving frames).
    #[doc(hidden)] pub rigid_gliding: [bool; 2],
    #[doc(hidden)] pub self_origin: [f32; 2],
    #[doc(hidden)] pub self_delta: [f32; 2],
    #[doc(hidden)] pub off_d_rest: [f32; 2],
    #[doc(hidden)] pub off_d_now: [f32; 2],
    #[doc(hidden)] pub off_travel: [f32; 2],
    #[doc(hidden)] pub parent_off_shift: [f32; 2],
    #[doc(hidden)] pub parent_off_travel: [f32; 2],
    #[doc(hidden)] pub cap_thin: bool,
}

impl RigidSnap {
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn rigid_only(rigid: [f32; 2]) -> Self {
        Self { rigid, shift: [round(rigid[0]), round(rigid[1])], ..Self::default() }
    }

    #[inline]
    #[doc(hidden)] pub fn with_shift(rigid: [f32; 2], shift: [f32; 2]) -> Self {
        Self { rigid, shift, ..Self::default() }
    }
}

/// The glides of the nodes moving now and the scaled layers, owned by the runtime.
#[derive(Default)]
#[doc(hidden)] pub struct Glides {
    #[doc(hidden)] pub glides: HashMap<NodeId, Glide>,
    /// One bit per [`glide_bit`] of each node in `glides` since its last prune: a node at rest
    /// whose bit is clear has no glide to let go of, so it skips the lookup.
    #[doc(hidden)] pub gliding: u64,
    #[doc(hidden)] pub layers: HashMap<NodeId, Layer>,
    /// Per-scroll-viewport / growth-stack continuous rigid-translation glide tracks.
    rigid_tracks: HashMap<NodeId, rigid::RigidTrack>,
    /// This frame's layers, which `Inherit::layer` indexes from 1.
    #[doc(hidden)] pub now: Vec<LayerSnap>,
    /// Previous paint pass's layers, to confirm a settled layer snapped identically (`layer_steady`).
    prev_now: Vec<LayerSnap>,
    #[doc(hidden)] pub frame: u32,
    #[doc(hidden)] pub t: f64,
    /// The window (device px).
    #[doc(hidden)] pub size: [f32; 2],
    /// A layer's or rigid glide's correction still has a visible way to go.
    #[doc(hidden)] pub easing: bool,
    #[doc(hidden)] pub snapped_y_this_frame: bool,
    /// This paint is settling (`Tx::settle` / `settle_all`): scaled layers and rigid glides land without easing.
    #[doc(hidden)] pub settled: bool,
    /// System/app Reduce Motion is enabled: rigid glides land immediately at rest.
    reduced_motion: bool,
    /// CPU software renderer (`RendererKind::Cpu`): rigid translations snap to whole physical
    /// pixels (`round(raw)`) with zero sub-pixel glide so `PaintKeep` and `CpuPainter`'s tile
    /// scroll blitter stay active and vertical glyph phase `subpy` stays `0`.
    cpu_integer_rigid: bool,
}

/// Frames a glide outlives its node's last paint (a cached subtree, a removed node).
#[doc(hidden)] pub const KEEP: u32 = 120;

/// Seconds a still scaled layer's correction to the grid takes to ease in.
#[doc(hidden)] pub const SETTLE: f64 = 0.1;

impl Glides {
    /// Called once before each paint pass, at animation time `t`, in a window `size` across
    /// (device px).
    #[doc(hidden)] pub fn begin_frame(&mut self, t: f64, size: [f32; 2]) {
        self.frame = self.frame.wrapping_add(1);
        (self.t, self.size) = (t, size);
        std::mem::swap(&mut self.now, &mut self.prev_now);
        self.now.clear();
        (self.easing, self.settled, self.snapped_y_this_frame) = (false, false, false);
        let frame = self.frame;
        if !self.glides.is_empty() {
            self.glides.retain(|_, g| frame.wrapping_sub(g.seen) < KEEP);
            self.gliding = self.glides.keys().fold(0, |bits, &id| bits | glide_bit(id));
        }
        if !self.layers.is_empty() {
            self.layers.retain(|_, l| frame.wrapping_sub(l.seen) < KEEP);
        }
        if self.rigid_tracks.len() > 64 {
            self.rigid_tracks.retain(|_, r| frame.wrapping_sub(r.seen) < KEEP);
        }
    }

    /// Resets per-pass layer scratch before a same-frame fresh fallback paint retry without
    /// advancing `frame`, pruning glide tracks, or clearing `snapped_y_this_frame` (so a retry
    /// still observes scrollports that snapped on this frame).
    #[inline]
    #[doc(hidden)] pub fn reset_pass(&mut self) {
        self.now.clear();
        self.easing = false;
    }

    #[doc(hidden)] pub fn rest(&mut self, node_index: &crate::runtime::NodeIndex) {
        self.glides.retain(|id, _| node_index.contains_key(id));
        self.gliding = self.glides.keys().fold(0, |bits, &id| bits | glide_bit(id));
        self.layers.retain(|id, _| node_index.contains_key(id));
        self.rigid_tracks.retain(|id, _| node_index.contains_key(id));
        crate::runtime::rest::shrink_map(&mut self.glides, 16);
        crate::runtime::rest::shrink_map(&mut self.layers, 16);
        crate::runtime::rest::shrink_map(&mut self.rigid_tracks, 16);
        crate::runtime::rest::shrink_vec(&mut self.now, 16);
        crate::runtime::rest::shrink_vec(&mut self.prev_now, 16);
    }

    /// Whether scaled snap layer `layer` (`InhCold::snap_layer`, 1-based) has come to rest on the
    /// grid (`to == 1.0` and no fading rest correction): a non-gliding box inside it snaps by its
    /// own rect and layer state alone, so its paint can be kept.
    #[inline]
    #[doc(hidden)] pub fn layer_settled(&self, layer: u32) -> bool {
        layer.checked_sub(1).and_then(|i| self.now.get(i as usize)).is_some_and(LayerSnap::is_settled)
    }

    /// [`Self::layer_settled`], and `layer` snapped bit-identically in the previous paint pass.
    #[inline]
    #[doc(hidden)] pub fn layer_steady(&self, layer: u32) -> bool {
        let Some(idx) = layer.checked_sub(1).map(|i| i as usize) else { return false };
        match (self.now.get(idx), self.prev_now.get(idx)) {
            (Some(cur), Some(prev)) => cur.is_settled() && cur.eq_bits(prev),
            _ => false,
        }
    }

    /// Whether `id` currently owns an active per-node pixel-snap glide in `self.glides`.
    #[inline]
    #[doc(hidden)] pub fn node_gliding(&self, id: NodeId) -> bool {
        self.gliding & glide_bit(id) != 0 && self.glides.contains_key(&id)
    }

    /// Read-only steady-target horizontal glide proof for `PaintKeep` layout-shift reuse.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn preview_kept_x_glide(
        &self, id: NodeId, m_rest: [f32; 4], r_x: [f32; 2], prev_r_x: [f32; 2],
        by_x: [f32; 2], prev_by_x: [f32; 2], rigid_x: f32, eff_shift_x: f32, parent: Option<Parent>, cap_thin: bool,
    ) -> Option<KeptXGlidePreview> {
        if self.gliding & glide_bit(id) == 0 { return None; }
        let (g, (follow, parent_rest)) = (self.glides.get(&id)?, parent.map_or(([0.0; 4], [0.0; 4]), |p| (p.left, p.rest.exact)));
        let q = |v: f32| (v * 64.0).round() / 64.0;
        let (ra, rb) = (q(r_x[0] - by_x[0] - rigid_x), q(r_x[1] - by_x[1] - rigid_x));
        if g.rest != m_rest || g.k != 1.0 || g.self_origin != [0.0; 2] || g.off_d != [0.0; 2] || g.parent != parent_rest
            || (g.span[0] - g.span[2]).abs() > 1.0 / 64.0 || (g.from[0] - g.to[0]).to_bits() != (g.from[2] - g.to[2]).to_bits()
            || [1usize, 3].into_iter().any(|k| g.span[k].abs() <= 1.0 / 64.0 && g.from[k].to_bits() != g.to[k].to_bits() && g.follow[k].to_bits() != follow[k].to_bits())
            || ra.to_bits() != q(prev_r_x[0] - prev_by_x[0] - rigid_x).to_bits() || rb.to_bits() != q(prev_r_x[1] - prev_by_x[1] - rigid_x).to_bits()
        { return None; }
        let (out_x, prev_out_x, exact_off_x) = if rb - ra < 0.5 { (r_x, prev_r_x, 0.0) } else {
            let (lo, hi) = parent.and_then(|p| resting(p.rest, 0, (ra, rb))).unwrap_or_else(|| {
                let lo = round(ra);
                (lo, if cap_thin && rb - ra <= 1.5 { lo + 1.0 } else { round(rb).max(lo + 1.0) })
            });
            if (lo - ra).to_bits() != g.to[0].to_bits() || (hi - rb).to_bits() != g.to[2].to_bits() { return None; }
            let edge = |k: usize, rest: f32, at: f32, by: f32, fol: f32| {
                let (c, eased) = (at - rest, g.at(k, at - rest, by, fol));
                (if eased == c { at } else { rest + eased }) + eff_shift_x + by
            };
            ([edge(0, ra, lo, by_x[0], follow[0]), edge(2, rb, hi, by_x[1], follow[2])], [edge(0, ra, lo, prev_by_x[0], g.follow[0]), edge(2, rb, hi, prev_by_x[1], g.follow[2])], ra - lo)
        };
        let shift_x = out_x[0] - prev_out_x[0];
        if !shift_x.is_finite() || (prev_out_x[0] + shift_x).to_bits() != out_x[0].to_bits()
            || (prev_out_x[1] + shift_x).to_bits() != out_x[1].to_bits()
            || (out_x[1] - out_x[0]).to_bits() != (prev_out_x[1] - prev_out_x[0]).to_bits()
        { return None; }
        let left = [g.left(0, by_x[0], follow[0]), g.left(1, 0.0, follow[1]), g.left(2, by_x[1], follow[2]), g.left(3, 0.0, follow[3])];
        Some(KeptXGlidePreview { out_x, prev_out_x, shift_x, exact_off_x, left })
    }

    /// Refreshes a kept gliding node's `Glide` (`seen`, `follow`, `parent`) from `copy_layout_shifted`.
    #[inline]
    #[doc(hidden)] pub fn commit_kept_x_glide(&mut self, id: NodeId, parent: Option<Parent>) {
        if let Some(g) = self.glides.get_mut(&id) {
            let (follow, parent_rest) = parent.map_or(([0.0; 4], [0.0; 4]), |p| (p.left, p.rest.exact));
            (g.seen, g.follow, g.parent) = (self.frame, follow, parent_rest);
            self.gliding |= glide_bit(id);
        }
    }

    /// Hashes non-horizontal fields of `layer`'s [`LayerSnap`] into `h` for `inh_base`.
    #[inline]
    #[doc(hidden)] pub fn hash_layer_snap_base(&self, layer: u32, h: &mut impl std::hash::Hasher) {
        match layer.checked_sub(1).and_then(|i| self.now.get(i as usize)) {
            Some(l) => { h.write_u8(1); l.hash_base_bits(h); }
            None => h.write_u8(0),
        }
    }

    /// Horizontal `[rigid[0], shift[0]]` of `layer` (or `[0.0; 2]` when unlayered) for `inh_full`.
    #[inline]
    #[doc(hidden)] pub fn layer_snap_x(&self, layer: u32) -> [f32; 2] {
        layer.checked_sub(1).and_then(|i| self.now.get(i as usize)).map_or([0.0; 2], |l| [l.rigid[0], l.shift[0]])
    }

    /// Settled on both frames with identical non-X snap state and rigid X either steady or shifted by `ddx_px`.
    #[inline]
    #[doc(hidden)] pub fn layer_horizontal_shift_ok(&self, layer: u32, ddx_px: f32) -> bool {
        if !ddx_px.is_finite() || ddx_px != ddx_px.trunc() { return false; }
        let Some(idx) = layer.checked_sub(1).map(|i| i as usize) else { return false };
        match (self.now.get(idx), self.prev_now.get(idx)) {
            (Some(cur), Some(prev)) => cur.horizontal_shift_ok(prev, ddx_px),
            _ => false,
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn hash_layer_snap(&self, layer: u32, h: &mut impl std::hash::Hasher) {
        match layer.checked_sub(1).and_then(|i| self.now.get(i as usize)) {
            Some(l) => { h.write_u8(1); l.hash_bits(h); }
            None => h.write_u8(0),
        }
    }

    /// Marks this paint pass as settling (`Tx::settle` / `settle_all`) so scaled layers and rigid
    /// glides land immediately at rest without scheduling an extra easing frame.
    #[inline]
    #[doc(hidden)] pub fn set_settled(&mut self, settled: bool) {
        self.settled = settled;
    }

    /// Marks whether Reduce Motion is active so rigid glides land immediately at rest.
    #[inline]
    #[doc(hidden)] pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
    }

    /// Marks whether `RendererKind::Cpu` is active so rigid scroll and growth translations snap
    /// to whole physical pixels instead of gliding sub-pixel.
    #[inline]
    #[doc(hidden)] pub fn set_cpu_integer_rigid(&mut self, cpu: bool) {
        self.cpu_integer_rigid = cpu;
    }

    /// Whether a scaled layer's correction is still easing in or out: the last paint asks for
    /// another frame.
    #[doc(hidden)] pub fn easing(&self) -> bool {
        self.easing
    }

    /// Node `id` has its own scale and heads a layer: `r` is its drawn rect and `unscaled` the
    /// same rect before the scales on it and above it (device px edges), and `rigid` its rigid
    /// translation (device px). `cached` content snaps without easing, as its raster isn't
    /// redrawn while the correction eases. The returned index goes in `Inherit::layer`.
    /// Vertical rigid translation (device px) recorded when `layer` opened, if any.
    #[inline]
    #[doc(hidden)] pub fn layer_rigid_y(&self, layer: u32) -> Option<f32> {
        layer.checked_sub(1).and_then(|i| self.now.get(i as usize)).map(|l| l.rigid[1])
    }

    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn layer(&mut self, id: NodeId, pose: ([f32; 4], [f32; 4], f32), rigid: [f32; 2], shift_int_y: i64, cached: bool) -> u32 {
        self.layer_with_shift(id, pose, rigid, [round(rigid[0]), round(rigid[1])], shift_int_y, cached)
    }

    #[doc(hidden)] pub fn layer_with_shift(&mut self, id: NodeId, (r, unscaled, sc): ([f32; 4], [f32; 4], f32), rigid: [f32; 2], shift: [f32; 2], shift_int_y: i64, cached: bool) -> u32 {
        let shift_y = shift_int_y as f64;
        let cur = LayerPose { rect: [r[0] - rigid[0], (f64::from(r[1]) - f64::from(rigid[1]) - shift_y) as f32, r[2] - rigid[0], (f64::from(r[3]) - f64::from(rigid[1]) - shift_y) as f32], sc };
        let (t, frame, size) = (self.t, self.frame, self.size);
        let l = self.layers.entry(id).or_insert(Layer { pose: cur, seen: frame, phase: LayerPhase::Rest { since: f64::NEG_INFINITY }, outs: [(cur, 0.0); 2] });
        let eased = |since: f64| {
            let x = if cached { 1.0 } else { ((t - since) / SETTLE).clamp(0.0, 1.0) as f32 };
            x * x * (3.0 - 2.0 * x)
        };
        let to;
        if self.settled {
            l.pose = cur;
            l.phase = LayerPhase::Rest { since: f64::NEG_INFINITY };
            l.outs = [(cur, 0.0); 2];
            to = 1.0;
        } else if reach(affine(l.pose, cur), size) > 1.0 / 256.0 || (l.pose.sc <= 1e-6) != (sc <= 1e-6) {
            if let LayerPhase::Rest { since } = l.phase {
                // It drew `f` of this rest's correction, and `1 - f` of what the rests before it
                // still drew.
                let f = eased(since);
                let [a, b] = l.outs.map(|(rest, w)| (rest, w * (1.0 - f)));
                let mut outs = [(l.pose, f), a, b];
                rune_core::sort::sort_by_u64_key_stable(&mut outs, |x| {
                    u64::from(!rune_core::sort::f32_sort_key(x.1))
                });
                l.outs = [outs[0], outs[1]];
            }
            (l.pose, l.phase) = (cur, LayerPhase::Moving { last: t });
            to = 0.0;
        } else {
            let since = match l.phase {
                // Still since its last paint, which already drew it here.
                LayerPhase::Moving { last } => last,
                LayerPhase::Rest { since } => since,
            };
            l.phase = LayerPhase::Rest { since };
            to = eased(since);
            if to == 1.0 {
                l.outs = [(cur, 0.0); 2];
            }
        }
        l.seen = frame;
        let outs = l.outs.map(|(rest, w)| if w > 0.0 && sc > 1e-6 { (affine(cur, rest), w * (1.0 - to)) } else { (IDENTITY, 0.0) });
        let moved = far(r, unscaled).max(reach(scale_map(unscaled, r, sc), size));
        let near = if size[0] <= 0.0 && size[1] <= 0.0 && (sc - 1.0).abs() > 1e-5 { 0.0 } else { ((1.0 - moved) / (1.0 - 1.0 / 16.0)).clamp(0.0, 1.0) };
        self.now.push(LayerSnap { to, near, outs, rigid, shift, shift_y: shift_int_y as f32 });
        self.now.len() as u32
    }

    /// Node `id` is at rest and unscaled: its paint rect `r` (device px edges) snapped, with
    /// `rigid` from `Inherit::rigid` in device px and `parent` from `Inherit::parent`, and its
    /// resting edges for its children.
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn at_rest(&mut self, id: NodeId, r: [f32; 4], rigid: [f32; 2], parent: Option<Parent>, cap_thin: bool) -> ([f32; 4], Option<Parent>) {
        self.at_rest_shifted(id, r, rigid, [round(rigid[0]), round(rigid[1])], parent, cap_thin)
    }

    /// Like [`Self::at_rest`], applying an explicit effective rigid shift `shift` (device px):
    /// `round(rigid)` at rest, or continuous `rigid + rigid_corr` during active rigid glide.
    #[inline]
    #[doc(hidden)] pub fn at_rest_shifted(&mut self, id: NodeId, r: [f32; 4], rigid: [f32; 2], shift: [f32; 2], parent: Option<Parent>, cap_thin: bool) -> ([f32; 4], Option<Parent>) {
        // Centred in a parent that still glides, it goes with the parent's glide.
        let gliding = |p: &Parent| p.left != [0.0; 4] && (0..2).any(|a| resting(p.rest, a, (r[a] - rigid[a], r[a + 2] - rigid[a])).is_some());
        if let Some(p) = parent.filter(gliding) {
            let ctx = RigidSnap { cap_thin, ..RigidSnap::with_shift(rigid, shift) };
            let (out, parent) = self.glide(id, Motion { by: [0.0; 4], rest: r, k: 1.0 }, r, ctx, Some(p));
            return (out, Some(parent));
        }
        if self.gliding & glide_bit(id) != 0 {
            self.glides.remove(&id);
        }
        let (out, rest) = snap_with_shift_cap(r, [0.0; 4], rigid, shift, parent.map(|p| p.rest), cap_thin, |_, c| c);
        (out, Some(Parent { rest, now: rest, left: [0.0; 4] }))
    }

    /// Node `id`'s paint rect `r` (device px edges) snapped. `unscaled` is the same rect before
    /// the scales on it and above it, `motion` from [`motion`], and `rigid` and `parent` as in
    /// [`Self::at_rest`]. `layer` is `Inherit::layer` and `sc` the node's scale. Its resting
    /// edges come back only where it snaps on the plain grid.
    #[doc(hidden)] pub fn snapped(&mut self, id: NodeId, motion: Option<Motion>, (r, unscaled): ([f32; 4], [f32; 4]), snap_ctx: RigidSnap, (layer, sc): (u32, f32), parent: Option<Parent>) -> ([f32; 4], Option<Parent>) {
        let (rigid, eff_shift, cap_thin) = (snap_ctx.rigid, snap_ctx.shift, snap_ctx.cap_thin);
        // Snapping to the unscaled grid fades in over the last pixel scaling moves the edges, so
        // a scale settling at 1 lands on the grid without a jump. In a layer that is how far
        // its scale moves the layer's edges, the same for every box in it.
        let l = layer.checked_sub(1).map_or(NO_LAYER, |i| self.now[i as usize]);
        let weight = if layer == 0 { ((1.0 - far(r, unscaled)) / (1.0 - 1.0 / 16.0)).clamp(0.0, 1.0) } else { l.near };
        let mut out = r;
        let plain = layer == 0 && weight >= 1.0;
        // Once a scaled layer enters the last pixel of scale toward 1.0 (`weight > 0`), blend
        // every box toward its exact parent-centred resting grid and hold it there once
        // `weight >= 1.0` so neither `l.to` nor the `|sc - 1| <= 1e-5` handoff jumps children.
        let near_unscaled = weight > 0.0;
        let parent = parent.filter(|_| plain || near_unscaled);
        let mut rest = None;
        if weight > 0.0 {
            let (snapped, at) = match motion {
                None => self.at_rest_shifted(id, unscaled, rigid, eff_shift, parent, cap_thin),
                Some(m) if l.to == 0.0 || weight >= 1.0 => {
                    let (out, at) = self.glide(id, m, unscaled, snap_ctx, parent);
                    (out, Some(at))
                }
                Some(m) => (snap_with_shift_cap(unscaled, m.by, rigid, eff_shift, None, cap_thin, |_, c| c).0, None),
            };
            rest = at.filter(|_| plain || near_unscaled);
            for k in 0..4 {
                out[k] += (snapped[k] - r[k]) * weight;
            }
        }
        if layer == 0 || weight >= 1.0 {
            return (out, rest);
        }
        // Translations inside the layer are scaled with it.
        let (lr, ls) = (l.rigid, l.shift);
        let scaled_rigid: [f32; 2] = core::array::from_fn(|a| lr[a] + (rigid[a] - lr[a]) * sc);
        let layer_shift: [f32; 2] = core::array::from_fn(|a| {
            if snap_ctx.rigid_gliding[a] || (ls[a] - round(lr[a])).abs() > RIGID_EPS || (eff_shift[a] - round(rigid[a])).abs() > RIGID_EPS {
                ls[a] + (eff_shift[a] - ls[a]) * sc
            } else {
                round(scaled_rigid[a])
            }
        });
        let mut left = 0.0f32;
        for (map, w) in l.outs {
            if w <= 0.0 || weight >= 1.0 {
                continue;
            }
            let m: [f32; 4] = core::array::from_fn(|k| {
                let a = k % 2;
                let base = lr[a] + if a == 1 { l.shift_y } else { 0.0 };
                (r[k] - base) * map[a * 2] + map[a * 2 + 1] + base
            });
            // Each box lets go of it over the first pixel it moves from that rest.
            let w = w * (1.0 - weight) * (1.0 - far(r, m)).clamp(0.0, 1.0);
            let (at, _) = snap_with_shift_cap(m, [0.0; 4], scaled_rigid, layer_shift, None, cap_thin, |_, c| c);
            for k in 0..4 {
                let c = (at[k] - m[k]) * w;
                out[k] += c;
                left = left.max(c.abs());
            }
        }
        let at = match motion {
            Some(m) if l.to > 0.0 => self.glide(id, Motion { by: m.by.map(|v| v * sc), k: sc, ..m }, r, RigidSnap { cap_thin, rigid_gliding: snap_ctx.rigid_gliding, ..RigidSnap::with_shift(scaled_rigid, layer_shift) }, None).0,
            _ if l.to > 0.0 => self.at_rest_shifted(id, r, scaled_rigid, layer_shift, None, cap_thin).0,
            // Moving: where holding still would take it, to know if it has anywhere to go.
            _ => snap_with_shift_cap(r, [0.0; 4], scaled_rigid, layer_shift, None, cap_thin, |_, c| c).0,
        };
        if l.to == 1.0 && weight == 0.0 {
            return (at, None);
        }
        let to_w = l.to * (1.0 - weight);
        for k in 0..4 {
            out[k] += (at[k] - r[k]) * to_w;
            left = left.max((at[k] - r[k]).abs() * (1.0 - l.to) * (1.0 - weight));
        }
        self.easing |= left > 1.0 / 128.0 || (l.to < 1.0 && left > 0.0);
        (out, rest)
    }

    #[doc(hidden)] pub fn glide(&mut self, id: NodeId, m: Motion, r: [f32; 4], snap_ctx: RigidSnap, parent: Option<Parent>) -> ([f32; 4], Parent) {
        let RigidSnap { rigid, shift: eff_shift, rigid_gliding, self_origin, self_delta, off_d_rest, off_d_now, off_travel, parent_off_shift, parent_off_travel, cap_thin } = snap_ctx;
        let free: [f32; 4] = core::array::from_fn(|k| r[k] - rigid[k % 2]);
        let (follow, parent_rest) = parent.map_or(([0.0; 4], [0.0; 4]), |p| (p.left, p.rest.exact));
        let mut g = match self.glides.get(&id) {
            Some(g) if g.rest == m.rest && g.k == m.k && g.self_origin == self_origin && g.off_d == off_d_rest => {
                let mut g = *g;
                if g.parent != parent_rest {
                    // The parent retargets and starts its glide over: an edge that follows it
                    // starts over from what it drew.
                    for k in (0..4).filter(|&k| g.span[k].abs() <= 1.0 / 64.0) {
                        g.from[k] = g.at(k, g.to[k], 0.0, g.follow[k]);
                    }
                }
                g
            }
            prev => {
                // Only rebase across a `paint_contained_self` origin change (`self_origin` or
                // `self_delta` non-zero); ordinary scroll/growth glides keep `r_prev == rigid`.
                let r_prev = match prev {
                    Some(g) if g.self_origin != self_origin => [
                        rigid[0] + (g.self_origin[0] - self_origin[0]),
                        rigid[1] + (g.self_origin[1] - self_origin[1]),
                    ],
                    None if self_delta != [0.0; 2] => [rigid[0] + self_delta[0], rigid[1] + self_delta[1]],
                    _ => rigid,
                };
                let shift: [f32; 2] = if r_prev == rigid {
                    [0.0; 2]
                } else {
                    core::array::from_fn(|a| (round(r_prev[a]) - r_prev[a]) - (round(rigid[a]) - rigid[a]))
                };
                let from = match prev {
                    Some(g) => {
                        let off_shift = [quantize_px(g.off_d[0] - off_d_rest[0]), quantize_px(g.off_d[1] - off_d_rest[1])];
                        core::array::from_fn(|k| {
                            g.at(k, g.to[k], (r[k] + off_shift[k % 2] - r_prev[k % 2]) - g.rest_px[k], g.follow[k])
                                + shift[k % 2]
                                + off_shift[k % 2]
                        })
                    }
                    None => {
                        let off_shift = [quantize_px(off_d_now[0] - off_d_rest[0]), quantize_px(off_d_now[1] - off_d_rest[1])];
                        let off_tr = [quantize_px(off_travel[0]), quantize_px(off_travel[1])];
                        let p_off_shift = [quantize_px(parent_off_shift[0]), quantize_px(parent_off_shift[1])];
                        let p_off_tr = [quantize_px(parent_off_travel[0]), quantize_px(parent_off_travel[1])];
                        let r_start = if off_shift == [0.0; 2] && off_tr == [0.0; 2] { r } else {
                            let d = [off_shift[0] - off_tr[0], off_shift[1] - off_tr[1]];
                            [r[0] + d[0], r[1] + d[1], r[2] + d[0], r[3] + d[1]]
                        };
                        let p_now = parent.map(|p| {
                            if r_prev == rigid && p_off_shift == [0.0; 2] && p_off_tr == [0.0; 2] {
                                p.now
                            } else {
                                Rest {
                                    exact: core::array::from_fn(|k| p.now.exact[k] + (rigid[k % 2] - r_prev[k % 2]) + p_off_shift[k % 2] - p_off_tr[k % 2]),
                                    at: core::array::from_fn(|k| p.now.at[k] + (round(rigid[k % 2]) - round(r_prev[k % 2])) - p_off_tr[k % 2]),
                                }
                            }
                        });
                        let c = start(r_start, r_prev, p_now, cap_thin);
                        core::array::from_fn(|k| c[k] + shift[k % 2] + off_shift[k % 2])
                    }
                };
                let rest_px = core::array::from_fn(|k| free[k] - m.by[k]);
                Glide { rest: m.rest, k: m.k, rest_px, from, to: from, span: m.by, seen: 0, self_origin, off_d: off_d_rest, follow, parent: parent_rest }
            }
        };
        let rigid_sub = [rigid_gliding[0] || (eff_shift[0] - round(rigid[0])).abs() > RIGID_EPS, rigid_gliding[1] || (eff_shift[1] - round(rigid[1])).abs() > RIGID_EPS];
        let (out, rest) = snap_with_shift_cap(r, m.by, rigid, eff_shift, parent.map(|p| p.rest), cap_thin, |k, c| {
            g.to[k] = c;
            if rigid_sub[k % 2] { g.from[k] = c; c } else { g.at(k, c, m.by[k], follow[k]) }
        });
        (g.seen, g.follow, g.parent) = (self.frame, follow, parent_rest);
        self.glides.insert(id, g);
        self.gliding |= glide_bit(id);
        let now = Rest { exact: free, at: core::array::from_fn(|k| out[k] - eff_shift[k % 2]) };
        (out, Parent { rest, now, left: core::array::from_fn(|k| if rigid_sub[k % 2] { 0.0 } else { g.left(k, m.by[k], follow[k]) }) })
    }
}

/// Node `id`'s bit in `Glides::gliding`.
#[inline(always)]
#[doc(hidden)] pub fn glide_bit(id: NodeId) -> u64 {
    1 << (id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58)
}

/// Rounds half up on the device grid, the same way at every position.
#[doc(hidden)] pub fn round(v: f32) -> f32 {
    (v + 0.5).floor()
}

/// Quantizes a device-pixel offset onto the 1/64 px grid so adding it to a snapped integer
/// coordinate and translating by an integer scroll shift stays bit-exact across `f32` binades.
#[inline(always)]
#[doc(hidden)] pub fn quantize_px(v: f32) -> f32 {
    if v.abs() < 131_072.0 { (v * 64.0).round() / 64.0 + 0.0 } else { v }
}
