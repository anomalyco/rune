//! Per-node pose helpers extracted from `build`: sticky and flight inheritance, static-scale
//! settling, sticky frame bounds, matched-flight cover, and loop wake scheduling.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[inline(always)]
#[doc(hidden)] pub fn step_static_scale(
    static_scales: &mut HashMap<NodeId, ScaleSettle>,
    scale_frame: &mut Option<AnotherFrame>,
    node_id: NodeId,
    tracked_scale: f32,
    t: f64,
    settled: bool,
    has_live_scale: bool,
) -> bool {
    let seen = static_scales.entry(node_id).or_insert(ScaleSettle::Still(tracked_scale));
    let moving = matches!(seen.step(tracked_scale, t, settled, 1e-5, true), crate::machine::Effects::One(_));
    if !has_live_scale && moving {
        *scale_frame = Some(AnotherFrame);
    }
    moving
}

/// Per-frame cursor recording the last descendant slot `slot` (`> 0`) where
/// `try_skip_offscreen_subtree_active` bailed out inside a dense pre-order subtree, together with
/// the inherited clip/origin/viewport/spatial context so nested subtrees containing `slot` under
/// the exact same context skip re-scanning in `O(1)`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct OffscreenFail {
    #[doc(hidden)] pub slot: usize,
    clip_id: u16,
    spatial_sid: u16,
    spatial_open: bool,
    cold: u32,
    vis_clip: [u32; 4],
    vp: [u32; 4],
    origin: [u32; 4],
}

impl OffscreenFail {
    #[doc(hidden)] pub const NONE: Self = Self {
        slot: 0, clip_id: 0, spatial_sid: 0, spatial_open: false, cold: 0,
        vis_clip: [0; 4], vp: [0; 4], origin: [0; 4],
    };

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn matches(
        &self, clip_id: u16, cold: u32, vis_clip: [f32; 4], vp: [f32; 4],
        origin: [f32; 4], spatial_sid: u16, spatial_open: bool,
    ) -> bool {
        self.clip_id == clip_id && self.cold == cold
            && self.spatial_sid == spatial_sid && self.spatial_open == spatial_open
            && self.vis_clip == vis_clip.map(f32::to_bits)
            && self.vp == vp.map(f32::to_bits)
            && self.origin == origin.map(f32::to_bits)
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn record(
        &mut self, slot: usize, clip_id: u16, cold: u32, vis_clip: [f32; 4], vp: [f32; 4],
        origin: [f32; 4], spatial_sid: u16, spatial_open: bool,
    ) {
        if slot > self.slot || !self.matches(clip_id, cold, vis_clip, vp, origin, spatial_sid, spatial_open) {
            *self = Self {
                slot, clip_id, spatial_sid, spatial_open, cold,
                vis_clip: vis_clip.map(f32::to_bits),
                vp: vp.map(f32::to_bits),
                origin: origin.map(f32::to_bits),
            };
        }
    }
}

/// Fixed-capacity, zero-allocation ancestor pose stack for `O(1)` top-down
/// [`Scene::presented_with_parent_origin`] walks across active prefixes and resting subtrees.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct PresentedOriginStack {
    entries: [(usize, NodeId, [f64; 2], u32); 64],
    rest: [[f64; 2]; 64],
    len: usize,
}

impl Default for PresentedOriginStack {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl PresentedOriginStack {
    /// Creates an empty ancestor pose stack.
    #[inline]
    pub const fn new() -> Self {
        Self { entries: [(0, NodeId(0), [0.0; 2], 0); 64], rest: [[0.0; 2]; 64], len: 0 }
    }

    const INTENT_MASK: u32 = 0xff;
    const RIGID_STATE_KNOWN: u32 = 1 << 8;
    const RIGID_ANC_MOVING: u32 = 1 << 9;
    const REST_KNOWN: u32 = 1 << 10;

    /// Current number of cached ancestor entries on the stack.
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the stack currently holds no cached ancestor entries.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Drops all cached ancestor entries before starting a fresh walk or pass.
    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Restores the stack length to `len` without disturbing entries below `len`.
    #[inline]
    pub fn truncate(&mut self, len: usize) {
        if self.len > len {
            self.len = len;
        }
    }

    /// Whether `i` is the top cached ancestor entry on the stack.
    #[inline]
    pub const fn top_is(&self, i: usize) -> bool {
        self.len > 0 && self.entries[self.len - 1].0 == i
    }

    /// Returns `(origin, anc_intent)` for `i` when `i` sits at the top of the stack.
    #[inline(always)]
    pub const fn top_origin_if(&self, i: usize) -> Option<([f64; 2], u32)> {
        if self.len > 0 && self.entries[self.len - 1].0 == i {
            let e = self.entries[self.len - 1];
            Some((e.2, e.3 & Self::INTENT_MASK))
        } else {
            None
        }
    }

    /// Replaces the stack with a single pre-resolved root entry.
    #[inline]
    pub fn seed(&mut self, i: usize, node_id: NodeId, origin: [f64; 2], child_intent: u32) {
        self.entries[0] = (i, node_id, origin, child_intent & Self::INTENT_MASK);
        self.len = 1;
    }

    #[inline(always)]
    fn unwind_parent(&mut self, node_parent: Option<usize>, floor: usize) -> (Option<NodeId>, [f64; 2], u32) {
        match node_parent {
            None => {
                if self.len > floor {
                    self.len = floor;
                }
                (None, [0.0; 2], 0)
            }
            Some(pr) => {
                while self.len > floor && self.entries[self.len - 1].0 != pr {
                    self.len -= 1;
                }
                if self.len > 0 && self.entries[self.len - 1].0 == pr {
                    let (_, pr_id, pr_origin, pr_intent) = self.entries[self.len - 1];
                    (Some(pr_id), pr_origin, pr_intent)
                } else {
                    (None, [0.0; 2], 0)
                }
            }
        }
    }

    /// Resolves `node_id` (at tree index `i` with UI parent `node_parent`) using the closest
    /// matching ancestor on the stack, pushing `(i, node_id, origin, child_intent)` when
    /// `push_for_children` is true and capacity remains.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn get(
        &mut self,
        ctx: scene_access::SceneReadCtx<'_>,
        i: usize,
        node_id: NodeId,
        node_parent: Option<usize>,
        push_for_children: bool,
    ) -> Option<rune_motion::Presented> {
        let (parent_id, parent_origin, raw_intent) = self.unwind_parent(node_parent, 0);
        let (p, origin, child_intent) =
            scene_access::presented_with_parent_origin(ctx, i, node_id, parent_id, parent_origin, raw_intent & Self::INTENT_MASK)?;
        debug_assert!(child_intent <= Self::INTENT_MASK);
        if push_for_children && self.len < self.entries.len() {
            self.entries[self.len] = (i, node_id, origin, child_intent);
            self.len += 1;
        }
        Some(p)
    }

    #[inline(always)]
    fn parent_rest_at_top(&self, parent_origin: [f64; 2], raw_intent: u32) -> Option<([f64; 2], bool)> {
        if (raw_intent & Self::REST_KNOWN) != 0 {
            let moving = (raw_intent & Self::RIGID_ANC_MOVING) != 0;
            Some((if moving { self.rest[self.len - 1] } else { parent_origin }, moving))
        } else {
            None
        }
    }

    #[inline(always)]
    fn backfill_parent_rest(&mut self, parent_id: Option<NodeId>, backfill: Option<([f64; 2], bool)>) {
        if let Some((pr_rest, pr_moving)) = backfill && parent_id.is_some() {
            let top = self.len - 1;
            self.entries[top].3 = (self.entries[top].3 & !Self::RIGID_ANC_MOVING)
                | Self::RIGID_STATE_KNOWN
                | Self::REST_KNOWN
                | if pr_moving { Self::RIGID_ANC_MOVING } else { 0 };
            if pr_moving {
                self.rest[top] = pr_rest;
            }
        }
    }

    /// Frame-build variant of [`Self::get`] that also caches `f64` rest origins for implicit-static
    /// descendants (backfilling materialized parents lazily from `AncestorPose`) and returns the
    /// resolved [`scene_access::ImplicitPresentedPose`] for `O(1)` rest and `exact_scroll_pose`.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub(super) fn get_for_build(
        &mut self,
        ctx: scene_access::SceneReadCtx<'_>,
        i: usize,
        node_id: NodeId,
        node_parent: Option<usize>,
        push_for_children: bool,
    ) -> Option<(rune_motion::Presented, Option<scene_access::ImplicitPresentedPose>)> {
        let (parent_id, parent_origin, raw_intent) = self.unwind_parent(node_parent, 0);
        let parent_rest = self.parent_rest_at_top(parent_origin, raw_intent);
        let (p, origin, child_intent, implicit, backfill) = scene_access::presented_with_parent_origin_rest(
            ctx, i, node_id, parent_id, parent_origin, raw_intent & Self::INTENT_MASK, parent_rest,
        )?;
        self.backfill_parent_rest(parent_id, backfill);
        debug_assert!(child_intent <= Self::INTENT_MASK);
        if push_for_children && self.len < self.entries.len() {
            let packed = match implicit {
                Some(ip) => {
                    if ip.anc_moving { self.rest[self.len] = ip.rest; }
                    child_intent | Self::RIGID_STATE_KNOWN | Self::REST_KNOWN | if ip.anc_moving { Self::RIGID_ANC_MOVING } else { 0 }
                }
                None if ctx.scene.is_all_resting() => child_intent | Self::RIGID_STATE_KNOWN | Self::REST_KNOWN,
                None => child_intent,
            };
            self.entries[self.len] = (i, node_id, origin, packed);
            self.len += 1;
        }
        Some((p, implicit))
    }

    /// Compact pose lookup for rigid layout-shift planning without constructing `Presented`
    /// on implicit-static nodes.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[cfg_attr(target_arch = "wasm32", inline)]
    pub fn get_shift_pose(
        &mut self,
        ctx: scene_access::SceneReadCtx<'_>,
        i: usize,
        node_id: NodeId,
        node_parent: Option<usize>,
        push_for_children: bool,
        check_scale_y: bool,
    ) -> Option<scene_access::ShiftPose> {
        let (parent_id, parent_origin, raw_intent) = self.unwind_parent(node_parent, 0);
        let (sp, origin, child_intent) = scene_access::shift_pose_with_parent_origin(
            ctx, i, node_id, parent_id, parent_origin, raw_intent & Self::INTENT_MASK, check_scale_y,
        )?;
        debug_assert!(child_intent <= Self::INTENT_MASK);
        if push_for_children && self.len < self.entries.len() {
            self.entries[self.len] = (i, node_id, origin, child_intent);
            self.len += 1;
        }
        Some(sp)
    }

    /// Compact offscreen-skip pose lookup (raw snapped edges `[l, t, r, b]`), keeping entries
    /// below `floor` untouched so callers can [`Self::truncate`] back to warm outer ancestors.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub fn get_offscreen(
        &mut self,
        ctx: scene_access::SceneReadCtx<'_>,
        i: usize,
        node_id: NodeId,
        node_parent: Option<usize>,
        push_for_children: bool,
        floor: usize,
    ) -> Option<[f32; 4]> {
        let (parent_id, parent_origin, raw_intent) = self.unwind_parent(node_parent, floor);
        let (edges, origin, child_intent) =
            scene_access::offscreen_rect_with_parent_origin(ctx, i, node_id, parent_id, parent_origin, raw_intent & Self::INTENT_MASK)?;
        debug_assert!(child_intent <= Self::INTENT_MASK);
        if push_for_children && self.len < self.entries.len() {
            self.entries[self.len] = (i, node_id, origin, child_intent);
            self.len += 1;
        }
        Some(edges)
    }

    /// Unwinds down to `floor` looking for cached parent slot `pr`, returning its `(origin, intent)`
    /// without reloading parent `Node` metadata (callers must guarantee `pr` is live in-frame).
    #[inline(always)]
    pub fn unwind_origin_if(&mut self, pr: usize, floor: usize) -> Option<([f64; 2], u32)> {
        while self.len > floor && self.entries[self.len - 1].0 != pr {
            self.len -= 1;
        }
        (self.len > 0 && self.entries[self.len - 1].0 == pr).then(|| {
            let (_, _, origin, intent) = self.entries[self.len - 1];
            (origin, intent & Self::INTENT_MASK)
        })
    }

    /// Pushes a resolved ancestor entry when capacity remains.
    #[inline(always)]
    pub fn push_raw(&mut self, i: usize, node_id: NodeId, origin: [f64; 2], child_intent: u32) {
        if self.len < self.entries.len() {
            self.entries[self.len] = (i, node_id, origin, child_intent & Self::INTENT_MASK);
            self.len += 1;
        }
    }

    /// Leaf-only `ShiftPose` lookup bounded by `floor` (used for offscreen `opacity == 0.0` plain
    /// icons whose pose is materialized or uses non-plain `NodeGeomFlags`).
    #[inline]
    pub fn get_offscreen_shift_pose(
        &mut self,
        ctx: scene_access::SceneReadCtx<'_>,
        i: usize,
        node_id: NodeId,
        node_parent: Option<usize>,
        floor: usize,
    ) -> Option<scene_access::ShiftPose> {
        let (parent_id, parent_origin, raw_intent) = self.unwind_parent(node_parent, floor);
        scene_access::shift_pose_with_parent_origin(
            ctx, i, node_id, parent_id, parent_origin, raw_intent & Self::INTENT_MASK, false,
        )
        .map(|(sp, _, _)| sp)
    }

    /// Resolves and pushes `node_id` via [`Self::get_offscreen`] without popping below `floor`.
    #[inline]
    pub fn warm_offscreen(&mut self, ctx: scene_access::SceneReadCtx<'_>, i: usize, node_id: NodeId, node_parent: Option<usize>, floor: usize) {
        let _e = self.get_offscreen(ctx, i, node_id, node_parent, true, floor);
    }

    /// Compact `RigidTranslate` pose lookup tracking nearest active ancestor motion so stationary
    /// resting subtrees skip `Scene::rest` root-walks.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub fn get_rigid(
        &mut self,
        ctx: scene_access::SceneReadCtx<'_>,
        i: usize,
        node_id: NodeId,
        node_parent: Option<usize>,
        push_for_children: bool,
    ) -> Option<rune_motion::RigidChildPose> {
        let (parent_id, parent_origin, raw_intent) = self.unwind_parent(node_parent, 0);
        let parent_anc_moving =
            (raw_intent & Self::RIGID_STATE_KNOWN) == 0 || (raw_intent & Self::RIGID_ANC_MOVING) != 0;
        let parent_rest = self.parent_rest_at_top(parent_origin, raw_intent);
        let (pose, origin, child_intent, anc_moving, rest_opt, backfill) = scene_access::rigid_child_pose_with_parent_rest(
            ctx, i, node_id, parent_id, parent_origin, raw_intent & Self::INTENT_MASK, parent_anc_moving, parent_rest,
        )?;
        self.backfill_parent_rest(parent_id, backfill);
        debug_assert!(child_intent <= Self::INTENT_MASK);
        if push_for_children && self.len < self.entries.len() {
            let mut packed = (child_intent & Self::INTENT_MASK)
                | Self::RIGID_STATE_KNOWN
                | if anc_moving { Self::RIGID_ANC_MOVING } else { 0 };
            if let Some(r) = rest_opt {
                packed |= Self::REST_KNOWN;
                if anc_moving { self.rest[self.len] = r; }
            }
            self.entries[self.len] = (i, node_id, origin, packed);
            self.len += 1;
        }
        Some(pose)
    }

    /// Resolves and pushes `node_id` for subsequent child lookups without returning [`rune_motion::Presented`].
    #[inline]
    pub fn warm(&mut self, ctx: scene_access::SceneReadCtx<'_>, i: usize, node_id: NodeId, node_parent: Option<usize>) {
        let _p = self.get(ctx, i, node_id, node_parent, true);
    }
}

/// Bit-exact `O(1)` equivalent of `cold::resolve_animating_rest_cold` for an implicit-static node
/// whose `anc_moving` is `true`, reusing the `f64` origin and rest origin cached on
/// [`PresentedOriginStack`] without walking `resolve_implicit_pose_chain`.
#[cold]
#[inline(never)]
pub(super) fn implicit_animating_rest_cold(
    ip: scene_access::ImplicitPresentedPose,
    snap: rune_motion::snap::SnapScale,
    in_scroll: bool,
    s: f32,
) -> Option<MRect> {
    let (ox, oy) = (ip.origin[0] as f32, ip.origin[1] as f32);
    let (rx, ry) = (ip.rest[0] as f32, ip.rest[1] as f32);
    if !(rx != ox || ry != oy) {
        return None;
    }
    let rest_r = MRect::new(rx, ry, ip.size[0], ip.size[1]);
    let target = snap.snap_rect(rest_r);
    if target != snap.snap_rect(MRect::new(ox, oy, ip.size[0], ip.size[1])) {
        return Some(target);
    }
    if !in_scroll || !s.is_finite() || s <= 0.0 {
        return None;
    }
    let dy_px = (ip.origin[1] - ip.rest[1]) * f64::from(s);
    (dy_px.is_finite() && crate::runtime::paint::inh::quantize_px_f64(dy_px) != 0.0)
        .then(|| rune_motion::snap::snap_rect(rest_r, s))
}

#[doc(hidden)] pub use super::cold::{rebase_screen_box, update_sticky_frame};
#[doc(hidden)] pub use crate::runtime::motion::tracks::{
    FlightDest, apply_size_frac, flight_rest_delta, interaction_scale, size_frac,
};


/// Target `[w_frac, h_frac]` at rest for `pixel_snap` gliding while a smoothed `live_w_frac` /
/// `live_h_frac` spring is in flight.
#[inline(always)]
#[doc(hidden)] pub fn rest_size_frac(scene: &Scene, n: &Node, cur: [Option<f32>; 2]) -> [Option<f32>; 2] {
    let store = scene.store();
    [
        cur[0].map(|v| store.target(n.id, P_W_FRAC).unwrap_or(v).max(0.0)),
        cur[1].map(|v| store.target(n.id, P_H_FRAC).unwrap_or(v).max(0.0)),
    ]
}


/// Resting edges for an actively animating `live_w_frac` / `live_h_frac` spring, or `None` when
/// neither fraction is springing or the resting edges already match `cur_edges`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn frac_rest_edges(
    scene: &Scene,
    n: &Node,
    base_edges: [f32; 4],
    cur_edges: [f32; 4],
    cur: [Option<f32>; 2],
) -> Option<[f32; 4]> {
    if cur[0].is_none() && cur[1].is_none() {
        return None;
    }
    let store = scene.store();
    if !(cur[0].is_some() && store.is_animating(n.id, P_W_FRAC))
        && !(cur[1].is_some() && store.is_animating(n.id, P_H_FRAC))
    {
        return None;
    }
    let rest_edges = apply_size_frac(base_edges, n.vis.cold.rare_get().and_then(|r| r.origin), rest_size_frac(scene, n, cur));
    (rest_edges != cur_edges).then_some(rest_edges)
}



/// Screen-space edges of a lifted matched flight, blending straight from its take-off rect at
/// `travel = 0` to its resting rect under `dest` at `travel = 1`. When `rests` is `Some`,
/// records the flight's resting landing edges in screen points.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn flight_frame(
    scene: &Scene,
    n: &Node,
    p: &rune_motion::Presented,
    own_sc: f32,
    row_h: f32,
    dest: FlightDest,
    rests: Option<&mut Vec<(NodeId, [f32; 4])>>,
) -> [f32; 4] {
    let mut cur = p.rect.edges();
    if row_h >= 0.0 {
        cur[3] = cur[1] + row_h;
    }
    cur[1] += dest.root_dy;
    cur[3] += dest.root_dy;
    let delta = flight_rest_delta(scene, n, p.rect, own_sc, row_h, dest.held, dest.dxy, dest.anc_off, dest.root_dy);
    if let Some(rests) = rests
        && let Some(end) = scene.path_end(n.id)
    {
        let own_off = scene_access::get_offset_or_zero(scene, n.id);
        let mut e = end.translated(own_off).edges();
        if row_h >= 0.0 {
            e[3] = e[1] + row_h;
        }
        rests.push((n.id, [e[0] + delta[0], e[1] + dest.root_dy + delta[1], e[2] + delta[2], e[3] + dest.root_dy + delta[3]]));
    }
    if delta == [0.0; 4] {
        return cur;
    }
    [
        cur[0] + delta[0] * dest.travel[0],
        cur[1] + delta[1] * dest.travel[1],
        cur[2] + delta[2] * dest.travel[0],
        cur[3] + delta[3] * dest.travel[1],
    ]
}

/// Device-pixel pivot for `El::rotate`: during a matched flight, pivot about the flying
/// rect's own origin so the turned layer tracks `rect_pt` continuously from source to target.
#[inline(always)]
#[doc(hidden)] pub fn turn_pivot(flight_dest: Option<FlightDest>, origin: Option<[f32; 2]>, rect_pt: [f32; 4], centre_to: [f32; 2], s: f32) -> [f32; 2] {
    if flight_dest.is_some() {
        let [ox, oy] = origin.unwrap_or([0.5, 0.5]);
        [(rect_pt[0] + ox * (rect_pt[2] - rect_pt[0])) * s, (rect_pt[1] + oy * (rect_pt[3] - rect_pt[1])) * s]
    } else {
        [centre_to[0] * s, centre_to[1] * s]
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn flight_cover(
    launches: &flights::Launches,
    node_id: NodeId,
    n: &Node,
    local_size: (f32, f32),
    rect_pt: [f32; 4],
    sc: f32,
) -> Option<(f32, [f32; 2])> {
    if launches.launched(node_id) {
        return None;
    }
    let (pw, ph) = (rect_pt[2] - rect_pt[0], rect_pt[3] - rect_pt[1]);
    use crate::el::motion::FlightFit;
    let fit = n.vis.cold.rare_extra_get().map_or(FlightFit::Cover, |e| e.flight_fit);
    let k = match fit {
        FlightFit::Cover => (pw / local_size.0).max(ph / local_size.1),
        FlightFit::CropLeading | FlightFit::CropCentered => sc,
    }.max(1e-3);
    let x = if fit == FlightFit::CropLeading { 0.0 } else { (pw - local_size.0 * k) * 0.5 };
    Some((k, [x, (ph - local_size.1 * k) * 0.5]))
}

impl PaintBuildPoseCoreExt for RuntimeCore {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn apply_sticky_inh(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        p: &rune_motion::Presented,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold_buf: &mut Option<InhCold>,
        layers: &[(usize, usize, usize)],
    ) -> f32 {
        let sticky_y = self.sticky_y_of(i);
        let sticky_x = self.sticky_x_of(i);
        if sticky_y.is_none() && sticky_x.is_none() {
            return 1.0;
        }
        if self.paint.spatial.has_open() {
            return self.apply_spatial_sticky(i, node_parent, p, sticky_y, sticky_x, pinh, *pinh_clips, pcold_buf.as_ref(), layers);
        }
        self.apply_sticky_inh_active(i, node_parent, p, sticky_y, sticky_x, pinh, pinh_clips, pcold_buf, layers)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildPoseCoreExt {
    fn apply_sticky_inh(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)]) -> f32;
}



/// Returns `(current, target, animating)` for node `n`'s composed element-state scales
/// (`press_scale` × `hover_scale` × `group_scale`), skipping all store lookups when none are set.
#[inline]
#[doc(hidden)] pub fn interaction_scales(scene: &Scene, n: &Node, target: [f32; 4]) -> (f32, f32, bool) {
    let has_press = has_uniform_press_scale(scene, n, target);
    let (has_hover, has_group) = n.vis.cold.rare_extra_get().map_or((false, false), |e| {
        (e.hover_scale.is_some(), e.group_scale.is_some())
    });
    if !has_press && !has_hover && !has_group {
        return (1.0, 1.0, false);
    }
    let store = scene.store();
    let sample = |on: bool, prop: rune_motion::Prop<f32>| -> (f32, f32, bool) {
        if !on {
            return (1.0, 1.0, false);
        }
        let cur = scene_access::get_custom(scene, n.id, prop).unwrap_or(1.0);
        let anim = store.is_animating(n.id, prop);
        let end = if anim { store.target(n.id, prop).unwrap_or(cur) } else { cur };
        (cur, end, anim)
    };
    let (pk, pe, pa) = sample(has_press, P_PRESS_SCALE);
    let (hk, he, ha) = sample(has_hover, P_HOVER_SCALE);
    let (gk, ge, ga) = sample(has_group, P_GROUP_SCALE);
    (pk * hk * gk, pe * he * ge, pa || ha || ga)
}

/// Whether this node's composed resting scale lands at `1.0` (excluding looping/settling scales
/// and exiting presence scales), so transient `ScaleMotion::Moving` animations settling to `1.0`
/// can hold resting grid alignment without jumping on `|sc - 1| <= 1e-5` or `Moving -> Still`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn own_scale_lands_at_one(
    store: &rune_motion::AnimationStore,
    id: NodeId,
    phase: rune_motion::Phase,
    own_loop_scaling: bool,
    scale_settling: bool,
    state_scale_end: f32,
    static_target: f32,
    loop_scale: Option<f32>,
    presence_scales: bool,
    prop_scale_anim: bool,
    presented_scale: f32,
) -> bool {
    if own_loop_scaling || scale_settling || (presence_scales && matches!(phase, rune_motion::Phase::Exiting { .. })) {
        return false;
    }
    let prop_end = if prop_scale_anim {
        store.target(id, prop::SCALE).unwrap_or(presented_scale)
    } else if presence_scales {
        store.target(id, prop::SCALE).unwrap_or(1.0)
    } else {
        presented_scale
    };
    let rest_k = static_target * state_scale_end * prop_end * loop_scale.unwrap_or(1.0);
    (rest_k - 1.0).abs() <= 1e-5
}

/// How a node's effective scale relates to inherited ancestor user scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ScreenFit { Scaled, Text, Box }

/// Resolves per-node screen-unit scaling for [`El::screen_box`] and inherited `screen_text`.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_screen_scale(
    n: &Node,
    screen_units: crate::el::ScreenScale,
    is_flight: bool,
    pinh_scale: f32,
    own_sc: f32,
    scale_motion: ScaleMotion,
    own_scale_motion: ScaleMotion,
) -> (ScreenFit, f32, f32, ScaleMotion) {
    resolve_screen_scale_at(n, screen_units, is_flight, pinh_scale, own_sc, scale_motion, own_scale_motion, 1.0)
}

/// Variant of [`resolve_screen_scale`] for scaled paint passes whose inherited scale includes
/// `target_ratio = target_scale / env.scale`. Cancels only user zoom (`pinh_scale / target_ratio`).
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_screen_scale_at(
    n: &Node,
    screen_units: crate::el::ScreenScale,
    is_flight: bool,
    pinh_scale: f32,
    own_sc: f32,
    scale_motion: ScaleMotion,
    own_scale_motion: ScaleMotion,
    target_ratio: f32,
) -> (ScreenFit, f32, f32, ScaleMotion) {
    let sc = pinh_scale * own_sc;
    let eps = 1e-6 * target_ratio;
    if is_flight || target_ratio <= 0.0 || sc <= eps || pinh_scale <= eps {
        (ScreenFit::Scaled, own_sc, sc, scale_motion)
    } else if n.vis.screen_box() {
        (ScreenFit::Box, own_sc * target_ratio / pinh_scale, own_sc * target_ratio, own_scale_motion)
    } else if screen_units.screen_text && n.text().is_some() {
        (ScreenFit::Text, target_ratio / pinh_scale, target_ratio, ScaleMotion::Still)
    } else {
        (ScreenFit::Scaled, own_sc, sc, scale_motion)
    }
}

/// Whether a looping node's resting box is visible under its clip and viewport (`loop_vis`).
/// A slide may sweep wholly outside its clip, so visibility is judged at its resting place; a
/// counter-sliding child's resting rect already cancels its parent's slide, so we remove only
/// the net (self + parent) offset and test against the parent window's outer clip.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn loop_visible_in(
    tree: &crate::runtime::types::TreeState, scene: &Scene, i: usize, counter_parent: Option<usize>,
    r: [f32; 4], clip: [f32; 4], pinh_clip: [f32; 4], vp: [f32; 4],
    filter_margin: f32, s: f32, node_turn: Option<Turn>, direct_shape_turn: bool,
) -> bool {
    loop_visible_inner(tree.node(i), counter_parent.map(|p| tree.node(p).id), scene, r, clip, pinh_clip, vp, filter_margin, s, node_turn, direct_shape_turn)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn loop_visible_inner(
    n: &Node, counter_parent_id: Option<NodeId>, scene: &Scene,
    r: [f32; 4], clip: [f32; 4], pinh_clip: [f32; 4], vp: [f32; 4],
    filter_margin: f32, s: f32, node_turn: Option<Turn>, direct_shape_turn: bool,
) -> bool {
    let (home, swept) = match n.looping.as_ref().map(|l| l.kind) {
        Some(rune_motion::LoopKind::Slide { .. } | rune_motion::LoopKind::SlideEased { .. } | rune_motion::LoopKind::SlidePaced { .. }) => {
            let mut o = scene_access::get_offset_or_zero(scene, n.id);
            if let Some(pid) = counter_parent_id {
                let po = scene_access::get_offset_or_zero(scene, pid);
                o.x += po.x;
                o.y += po.y;
            }
            ([r[0] - o.x * s, r[1] - o.y * s, r[2] - o.x * s, r[3] - o.y * s], None)
        }
        Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. }) => {
            let (b, d) = Turn::swept_rotation(r, n.vis.cold.rare_get().and_then(|r| r.origin));
            (b, Some(d))
        }
        _ => (r, None),
    };
    match node_turn {
        None => clip[2] > clip[0] && clip[3] > clip[1]
            && home[2] > clip[0].max(vp[0] - filter_margin) && home[0] < clip[2].min(vp[2] + filter_margin)
            && home[3] > clip[1].max(vp[1] - filter_margin) && home[1] < clip[3].min(vp[3] + filter_margin),
        Some(t) if !t.is_singular() => {
            let lc = if direct_shape_turn { NO_CLIP } else { intersect(pinh_clip, clip) };
            let sh = swept.map_or_else(|| t.bbox(home), |(c, rad)| t.disk_bbox(c, rad));
            let oc = t.outer_clip;
            lc[2] > lc[0] && lc[3] > lc[1] && oc[2] > oc[0] && oc[3] > oc[1]
                && home[2] > lc[0] - filter_margin && home[0] < lc[2] + filter_margin
                && home[3] > lc[1] - filter_margin && home[1] < lc[3] + filter_margin
                && sh[2] > oc[0].max(vp[0] - filter_margin) && sh[0] < oc[2].min(vp[2] + filter_margin)
                && sh[3] > oc[1].max(vp[1] - filter_margin) && sh[1] < oc[3].min(vp[3] + filter_margin)
        }
        Some(_) => false,
    }
}
