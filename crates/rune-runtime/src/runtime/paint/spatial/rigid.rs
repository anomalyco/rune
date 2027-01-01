//! Lazy `SpatialKind::RigidTranslate` promotion table and per-frame baseline storage (`0 B` at rest).
//!
//! Tracks constant-size subtrees that translate rigidly during live-size motion (such as a fixed-width
//! side pane cropped by an animating outer clip or centered `max_w` rows inside a resizing scrollport)
//! so `build()` emits content-local instances once and updates only the `SpatialNode` uniform.

#![forbid(unsafe_code)]

use std::mem::{size_of, swap};

use rune_motion::NodeId;

use super::PresentedVisualBits;
use super::super::state::pixel_snap::Parent as SnapParent;
use super::super::state::scratch::shrink_live_vec;

/// Maximum number of concurrently promoted lazy `SpatialKind::RigidTranslate` scopes.
#[doc(hidden)] pub const MAX_PROMOTED_RIGID: usize = 32;
/// Quiet frames a promoted `RigidTranslate` scope stays alive before dropping back to `sid = 0`.
#[doc(hidden)] pub const RIGID_PROMOTE_TTL: u16 = 120;
/// Cap on total snapshotted descendant baselines across all active `RigidTranslate` scopes.
#[doc(hidden)] pub const MAX_RIGID_TOTAL_CHILDREN: usize = 4096;

/// Lazy promotion entry keeping a recently translating subtree on `SpatialKind::RigidTranslate`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct PromotedRigid {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub ttl: u16,
    #[doc(hidden)] pub weight: u32,
}

/// Baseline geometry and live frame delta for one active `SpatialKind::RigidTranslate` scope.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SpatialRigidScope {
    #[doc(hidden)] pub sid: u16,
    #[doc(hidden)] pub parent_sid: u16,
    #[doc(hidden)] pub prev_scope_idx: u16,
    #[doc(hidden)] pub self_origin: bool,
    #[doc(hidden)] pub dense_preorder: bool,
    #[doc(hidden)] pub offset_owned: bool,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub node_idx: usize,
    #[doc(hidden)] pub subtree_len: usize,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub base_pos_pt: [f32; 2],
    #[doc(hidden)] pub base_rect: [f32; 4],
    #[doc(hidden)] pub base_anchor: [f32; 2],
    #[doc(hidden)] pub base_inh_d_pt: [f32; 2],
    #[doc(hidden)] pub base_rigid_pt: [f32; 2],
    #[doc(hidden)] pub base_layout_sz_pt: [f32; 2],
    #[doc(hidden)] pub base_parent_snap: Option<SnapParent>,
    #[doc(hidden)] pub base_lo_px: [f32; 2],
    #[doc(hidden)] pub base_extent_px: [f32; 2],
    #[doc(hidden)] pub base_exact_span_px: [f32; 2],
    #[doc(hidden)] pub base_bounds_px: [f32; 4],
    #[doc(hidden)] pub delta_pt: [f64; 2],
    #[doc(hidden)] pub delta_px: [f32; 2],
    #[doc(hidden)] pub children_start: u32,
    #[doc(hidden)] pub children_len: u32,
}

/// Baseline geometry and visuals for one descendant inside a `SpatialKind::RigidTranslate` scope.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct SpatialRigidChild {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub valid: bool,
    #[doc(hidden)] pub reconciled: bool,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub base_rect: [f32; 4],
    #[doc(hidden)] pub base_anchor: [f32; 2],
    #[doc(hidden)] pub base_layout_sz_pt: [f32; 2],
    #[doc(hidden)] pub visual: PresentedVisualBits,
    #[doc(hidden)] pub transform: [u32; 5],
    #[doc(hidden)] pub tracks_fp: (u32, u64),
}

impl SpatialRigidChild {
    #[doc(hidden)] pub const INVALID: Self = Self {
        node_id: NodeId(u64::MAX),
        valid: false,
        reconciled: false,
        visible: false,
        base_rect: [0.0; 4],
        base_anchor: [0.0; 2],
        base_layout_sz_pt: [0.0; 2],
        visual: PresentedVisualBits {
            size: [0; 2],
            opacity: 0,
            blur: 0,
            radius: [0; 4],
            fill: [0; 4],
            mask_inset: [0; 4],
            mask_feather: [0; 4],
            draw: 0,
            flags: 0,
            phase: 0,
            in_flow: false,
        },
        transform: [0; 5],
        tracks_fp: (0, 0),
    };
}

/// Lazy `SpatialKind::RigidTranslate` state owned by [`super::SpatialTree`] (`0 B` when unused).
#[derive(Default)]
#[doc(hidden)] pub struct SpatialRigidState {
    #[doc(hidden)] pub promoted: Vec<PromotedRigid>,
    #[doc(hidden)] pub scopes: Vec<SpatialRigidScope>,
    #[doc(hidden)] pub prev_scopes: Vec<SpatialRigidScope>,
    #[doc(hidden)] pub children: Vec<SpatialRigidChild>,
    #[doc(hidden)] pub prev_children: Vec<SpatialRigidChild>,
    /// For scopes over scattered slots: 1-based index into `children` / `prev_children` per slot.
    /// Remains empty when all active scopes occupy contiguous dense pre-order slots.
    #[doc(hidden)] pub child_at: Vec<u32>,
    #[doc(hidden)] pub prev_child_at: Vec<u32>,
    #[doc(hidden)] pub from_scene_scratch: Vec<u32>,
    /// Top-level animating `Kind::Layer` markers and plain fading `Kind::Rect` leaves recorded
    /// during the current `build()` pass for off-thread stall replay (`0 B` at rest).
    #[doc(hidden)] pub motion_quads: Vec<MotionQuadRecord>,
    layout_gen: u64,
    layout_gen_set: bool,
    prev_had_layer_effects: bool,
    #[doc(hidden)] pub motion: bool,
    #[doc(hidden)] pub offset_motion: bool,
}

impl SpatialRigidState {
    #[inline(always)]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.scopes.is_empty() && self.children.is_empty()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_any_side(&self) -> bool {
        !self.promoted.is_empty()
            || !self.scopes.is_empty()
            || !self.prev_scopes.is_empty()
            || !self.children.is_empty()
            || !self.prev_children.is_empty()
            || !self.child_at.is_empty()
            || !self.prev_child_at.is_empty()
    }

    /// Returns the baseline recorded in last frame's scope `pr` for the descendant in `slot`.
    /// Callers must still verify `node_id` against the current node.
    #[inline]
    #[doc(hidden)] pub fn prev_child(&self, pr: &SpatialRigidScope, slot: usize) -> Option<&SpatialRigidChild> {
        let (start, len) = (pr.children_start as usize, pr.children_len as usize);
        if len + 1 != pr.subtree_len {
            return None;
        }
        let rel = if pr.dense_preorder {
            slot.checked_sub(pr.node_idx + 1)?
        } else {
            (*self.prev_child_at.get(slot)? as usize).checked_sub(start + 1)?
        };
        if rel < len {
            self.prev_children.get(start + rel)
        } else {
            None
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_promoted(&self, id: NodeId) -> bool {
        self.promoted.iter().any(|p| p.id == id && p.ttl > 0)
    }

    #[inline]
    #[doc(hidden)] pub fn refresh_ttl(&mut self, id: NodeId, weight: u32) {
        if let Some(p) = self.promoted.iter_mut().find(|p| p.id == id) {
            p.ttl = RIGID_PROMOTE_TTL;
            p.weight = weight;
        }
    }

    /// Promotes `id` with subtree `weight`, replacing the lightest entry when full only if `weight`
    /// is more than twice as large (so large side panes beat tiny single rows without thrashing).
    #[inline]
    #[doc(hidden)] pub fn promote(&mut self, id: NodeId, weight: u32) -> bool {
        if let Some(p) = self.promoted.iter_mut().find(|p| p.id == id) {
            p.ttl = RIGID_PROMOTE_TTL;
            p.weight = weight;
            return true;
        }
        if self.promoted.len() < MAX_PROMOTED_RIGID {
            self.promoted.push(PromotedRigid { id, ttl: RIGID_PROMOTE_TTL, weight });
            return true;
        }
        let Some((min_idx, min_w)) =
            self.promoted.iter().enumerate().map(|(i, p)| (i, p.weight)).min_by_key(|&(_, w)| w)
        else {
            return false;
        };
        if weight <= min_w.saturating_mul(2) {
            return false;
        }
        self.promoted[min_idx] = PromotedRigid { id, ttl: RIGID_PROMOTE_TTL, weight };
        true
    }

    #[inline]
    #[doc(hidden)] pub fn evict(&mut self, id: NodeId) {
        if !self.promoted.is_empty() {
            self.promoted.retain(|p| p.id != id);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn delta_px_of(&self, sid: u16) -> [f32; 2] {
        self.scopes.iter().find_map(|rs| (rs.sid == sid).then_some(rs.delta_px)).unwrap_or([0.0; 2])
    }

    /// Whether active `RigidTranslate` scope `sid` carries its owner's own `prop::OFFSET`.
    #[inline]
    #[doc(hidden)] pub fn is_offset_scope(&self, sid: u16) -> bool {
        self.scopes.iter().any(|rs| rs.sid == sid && rs.offset_owned)
    }

    #[inline]
    #[doc(hidden)] pub fn sync_motion(&mut self, live_resize_x: bool, springs: bool, live_layout_gen: u64) {
        let gen_changed = self.layout_gen_set && self.layout_gen != live_layout_gen;
        self.layout_gen = live_layout_gen;
        self.layout_gen_set = true;
        self.motion = live_resize_x || springs || gen_changed;
        if !self.motion && !self.promoted.is_empty() {
            if self.prev_had_layer_effects {
                self.promoted.clear();
            } else {
                self.promoted.retain_mut(|p| {
                    if p.ttl <= 1 {
                        return false;
                    }
                    p.ttl -= 1;
                    true
                });
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn begin_frame_swap(&mut self, prev_had_spatial: bool, prev_had_layer_effects: bool) {
        self.prev_had_layer_effects = prev_had_layer_effects;
        if prev_had_spatial && !self.scopes.is_empty() {
            swap(&mut self.prev_scopes, &mut self.scopes);
            swap(&mut self.prev_children, &mut self.children);
            swap(&mut self.prev_child_at, &mut self.child_at);
        } else {
            self.prev_scopes.clear();
            self.prev_children.clear();
            self.prev_child_at.clear();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn begin_pass_clear(&mut self) {
        self.scopes.clear();
        self.children.clear();
        self.child_at.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.promoted.clear();
        self.scopes.clear();
        self.prev_scopes.clear();
        self.children.clear();
        self.prev_children.clear();
        self.child_at.clear();
        self.prev_child_at.clear();
        self.from_scene_scratch.clear();
        self.motion_quads.clear();
        self.prev_had_layer_effects = false;
        self.motion = false;
        self.offset_motion = false;
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        #[inline(always)]
        fn vb<T>(v: &Vec<T>) -> usize {
            v.capacity().saturating_mul(size_of::<T>())
        }
        vb(&self.promoted)
            + vb(&self.scopes)
            + vb(&self.prev_scopes)
            + vb(&self.children)
            + vb(&self.prev_children)
            + vb(&self.child_at)
            + vb(&self.prev_child_at)
            + vb(&self.from_scene_scratch)
            + vb(&self.motion_quads)
    }

    #[inline]
    #[doc(hidden)] pub fn rest(&mut self, idle_rest: bool) {
        if idle_rest {
            self.promoted = Vec::new();
            self.scopes = Vec::new();
            self.prev_scopes = Vec::new();
            self.children = Vec::new();
            self.prev_children = Vec::new();
            self.child_at = Vec::new();
            self.prev_child_at = Vec::new();
            self.from_scene_scratch = Vec::new();
            self.motion_quads = Vec::new();
            self.prev_had_layer_effects = false;
            self.motion = false;
            self.offset_motion = false;
        } else {
            shrink_live_vec(&mut self.promoted, 8, false);
            shrink_live_vec(&mut self.scopes, 8, false);
            shrink_live_vec(&mut self.prev_scopes, 8, false);
            shrink_live_vec(&mut self.children, 64, false);
            shrink_live_vec(&mut self.prev_children, 64, false);
            shrink_live_vec(&mut self.child_at, 64, false);
            shrink_live_vec(&mut self.prev_child_at, 64, false);
            shrink_live_vec(&mut self.from_scene_scratch, 64, false);
            shrink_live_vec(&mut self.motion_quads, 8, false);
        }
    }
}

/// One top-level animating `Kind::Layer` marker or plain fading `Kind::Rect` leaf recorded
/// during `build()` so off-thread stall replay can update its composite quad in place.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct MotionQuadRecord {
    pub node_id: NodeId,
    pub inst_idx: u32,
    pub is_layer: bool,
    pub is_presence_scale: bool,
    pub pivot_px: [f32; 2],
    /// Multiplier mapping the node's presented `p.opacity` to the painted quad opacity.
    pub opacity_scale: f32,
    /// Un-faded premultiplied fill colour for plain `Kind::Rect` leaves (zeroed for layers).
    pub unscaled_fill: [f32; 4],
    /// Node's committed unclipped bounds `[x0, y0, x1, y1]` in device pixels.
    pub bounds_px: [f32; 4],
    /// Node's committed total translation (`prop::OFFSET` + presence offset) in points.
    pub committed_offset_pt: [f32; 2],
}

/// Computes uncropped 1D `populated_local_rect` edges for a `RigidTranslate` scope, capped to
/// `max_span` (viewport span + padding) so cropped sliding panes/sheets paint once and clip on GPU.
#[inline]
pub(super) fn rigid_pop_axis(vis0: f32, vis1: f32, own0: f32, own1: f32, scale: f32, max_span: f32) -> (f32, f32) {
    let pad = 512.0 * scale;
    let (o0, o1) = if own0.is_finite() && own1.is_finite() && own1 > own0 {
        (own0, own1)
    } else {
        (vis0, vis1)
    };
    let lo = (vis0 - pad).min(o0.max(vis0 - max_span));
    let hi = (vis1 + pad).max(o1).min(lo + max_span).max(vis1);
    (lo, hi)
}

/// Computes uncropped horizontal `populated_local_rect` edges for a `RigidTranslate` scope.
#[inline]
pub(super) fn rigid_pop_x(vis: [f32; 4], own_bounds_px: [f32; 4], scale: f32, max_w: f32) -> (f32, f32) {
    rigid_pop_axis(vis[0], vis[2], own_bounds_px[0], own_bounds_px[2], scale, max_w)
}

/// Returns `true` when `slot` has a strict ancestor whose `RigidTranslate` scope is currently in
/// its spill cooldown, so layout-driven descendant scopes stay closed until the ancestor re-probes
/// instead of spilling and restarting `build()` once per nested container.
#[inline]
#[doc(hidden)]
pub fn has_spilled_rigid_ancestor(
    tree: &crate::runtime::types::TreeState,
    spilled: &[super::SpilledScope],
    slot: usize,
) -> bool {
    spilled.iter().any(|s| s.rigid_subtree && s.ttl > 0)
        && has_spilled_rigid_ancestor_cold(tree, spilled, slot)
}

#[cold]
#[inline(never)]
fn has_spilled_rigid_ancestor_cold(
    tree: &crate::runtime::types::TreeState,
    spilled: &[super::SpilledScope],
    slot: usize,
) -> bool {
    let cap = tree.slot_cap();
    let mut cur = slot;
    for _ in 0..cap {
        let Some(p) = tree.get_node(cur).and_then(|n| n.parent()).filter(|&p| p < cap && p != cur) else {
            return false;
        };
        let Some(pn) = tree.get_node(p) else {
            return false;
        };
        if spilled.iter().any(|s| s.rigid_subtree && s.ttl > 0 && s.id == pn.id) {
            return true;
        }
        cur = p;
    }
    false
}
