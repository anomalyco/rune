//! Unified accessors and lazy-materialization wrappers around `rune_motion::Scene` (`EG2-PR10b-2`).
//!
//! Plain static `Mount::Initial` nodes carrying `NodeFlags::IMPLICIT_STATIC` live solely in
//! `TreeState` and `LayoutEngine` with **zero** `Scene` allocation (`0 B` in `Scene::nodes`,
//! `RestingStore`, `SceneIndex`, and `slot_to_scene`). Read helpers inspect `Scene` in `O(1)` via
//! `ExternalSlot` when materialized, or synthesize bit-exact resting values (accumulating `f64`
//! world origins top-down from the nearest materialized ancestor) when implicit static. Mutators
//! lazily materialize the implicit ancestor chain top-down before forwarding the write to `Scene`.

#![forbid(unsafe_code)]

mod materialize;
mod pose;

use rune_layout::LayoutEngine;
use rune_motion::{
    Anim, Animatable, LayoutAnim, NodeId, Phase as PresencePhase, Presented, Prop,
    Rect as MRect, SCENE_NONE, Scene, Transition, Vec2, prop, snap::snap_rect,
};

use super::RuntimeCore;
use crate::runtime::types::{Node, NodeGeom, NodeGeomFlags, OldTreeView, TreeState};

#[doc(hidden)]
pub use materialize::{
    ensure_scene_mounted_id_with_layout, ensure_scene_mounted_in_apply,
    ensure_scene_mounted_with_layout, ensure_scene_mounted_with_rect,
    mount_implicit_present_in_retire,
};
#[doc(hidden)]
pub use pose::{
    ImplicitPresentedPose, ShiftPose, offscreen_rect_with_parent_origin,
    presented_resting_with_parent_origin, presented_stationary_top_down,
    presented_with_parent_origin, presented_with_parent_origin_rest, resting_child_world_pose,
    rigid_child_pose_with_parent_origin, rigid_child_pose_with_parent_rest,
    shift_pose_with_parent_origin,
};
use pose::{
    implicit_base, implicit_exact_rest, implicit_is_presented, implicit_presented, implicit_rest,
    is_scene_presented_at, resolve_implicit_pose,
};

/// Split-borrow read context for `scene_access` free functions that may observe implicit-static
/// nodes outside `Scene`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct SceneReadCtx<'a> {
    #[doc(hidden)] pub tree: &'a TreeState,
    #[doc(hidden)] pub geom: NodeGeom<'a>,
    #[doc(hidden)] pub scene: &'a Scene,
}

impl<'a> SceneReadCtx<'a> {
    #[inline(always)] #[doc(hidden)]
    pub fn new(tree: &'a TreeState, layout: &'a LayoutEngine, scene: &'a Scene) -> Self { Self { tree, geom: tree.geom(layout), scene } }

    #[inline(always)] #[doc(hidden)]
    pub const fn from_geom(tree: &'a TreeState, geom: NodeGeom<'a>, scene: &'a Scene) -> Self { Self { tree, geom, scene } }
}

/// Resolves an implicit-static node's parent-space local rect ignoring `HAS_LOCAL_OVERRIDE`
/// (implicit-static nodes never had a committed override; external `set_local_override` calls
/// before `apply` must not silently shift the node's presented pose without invalidating keep).
#[inline(always)]
pub(crate) fn implicit_local_rect(geom: NodeGeom<'_>, tree: &TreeState, slot: usize) -> MRect {
    let n = tree.node(slot);
    if !geom.prev && n.geom_flags.0 == 0 && !n.deferred_offscreen() {
        let b = geom.layout.try_box_layout(n.taffy);
        return MRect::new(b.x, b.y, b.w, b.h);
    }
    implicit_local_rect_cold(geom, tree, slot, n)
}

#[cold]
#[inline(never)]
fn implicit_local_rect_cold(geom: NodeGeom<'_>, tree: &TreeState, slot: usize, n: &Node) -> MRect {
    if !n.geom_flags.has_local_override() {
        return geom.local_tree(tree, slot);
    }
    if n.deferred_offscreen() || (n.geom_flags.0 & NodeGeomFlags::ZERO_BOX) != 0 {
        return MRect::ZERO;
    }
    let b = geom.raw_box(n);
    let x = if (n.geom_flags.0 & NodeGeomFlags::RTL_MIRRORED_PARENT) != 0
        && let Some(p) = n.parent().and_then(|pi| tree.get_node(pi))
    {
        geom.w(p) - b.x - b.w
    } else {
        b.x
    };
    MRect::new(x, b.y, b.w, b.h)
}

/// Pre-commit variant of [`implicit_local_rect`] over [`OldTreeView`] (also ignoring
/// `HAS_LOCAL_OVERRIDE` when a caller mutated `local_overrides` out-of-band before `apply`).
#[inline(always)]
pub(crate) fn implicit_local_rect_old(geom: NodeGeom<'_>, old: &OldTreeView<'_>, n: &Node) -> MRect {
    if !n.geom_flags.has_local_override() {
        return geom.local_of_old(old, n);
    }
    if n.deferred_offscreen() || (n.geom_flags.0 & NodeGeomFlags::ZERO_BOX) != 0 {
        return MRect::ZERO;
    }
    let b = geom.raw_box(n);
    let x = if (n.geom_flags.0 & NodeGeomFlags::RTL_MIRRORED_PARENT) != 0
        && let Some(p) = n.parent().and_then(|pi| old.old_node(pi))
    {
        geom.w_old(old, p) - b.x - b.w
    } else {
        b.x
    };
    MRect::new(x, b.y, b.w, b.h)
}

#[inline(always)]
pub(crate) fn is_implicit_slot(tree: &TreeState, slot: usize, id: NodeId) -> bool {
    tree.is_implicit_static(slot) && tree.node(slot).id == id
}

#[inline(always)]
pub(super) fn implicit_slot_of_id(tree: &TreeState, id: NodeId) -> Option<usize> {
    if tree.implicit_static_count() == 0 {
        return None;
    }
    let s = tree.slot_of_id(id)?;
    tree.is_implicit_static(s).then_some(s)
}

#[cfg(debug_assertions)]
#[inline(always)]
fn is_builtin_prop(p: rune_motion::PropId) -> bool {
    p == prop::OPACITY.id || p == prop::SCALE.id || p == prop::PRESENCE.id
        || p == prop::PRESENCE_OPACITY.id || p == prop::FRAME.id || p == prop::RADIUS.id
        || p == prop::FILL.id || p == prop::OFFSET.id || p == prop::ROTATION.id
        || p == prop::BLUR.id || p == prop::MASK.id
}

#[inline(always)]
fn implicit_world_rect(ctx: SceneReadCtx<'_>, slot: usize) -> MRect {
    match resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, slot) {
        Some(p) => snap_rect(MRect::new(p.origin_x64 as f32, p.origin_y64 as f32, p.frame.w, p.frame.h), ctx.scene.store().pixel_scale()),
        None => MRect::ZERO,
    }
}

#[inline(always)]
fn implicit_get<T: Animatable>(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, prop: Prop<T>) -> Option<T> {
    if ctx.scene.store().track_len() > 0 && let Some(v) = ctx.scene.store().get(id, prop) { return Some(v); }
    implicit_base(ctx.tree.node(slot), || implicit_local_rect(ctx.geom, ctx.tree, slot), prop)
}

// Split-borrow read helpers.

#[inline(always)] #[doc(hidden)] pub fn presented(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<Presented> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return implicit_presented(ctx.tree, ctx.geom, ctx.scene, s); }
    ctx.scene.presented(id)
}
#[inline(always)] #[doc(hidden)] pub fn presented_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<Presented> {
    if is_implicit_slot(ctx.tree, slot, id) { return implicit_presented(ctx.tree, ctx.geom, ctx.scene, slot); }
    if ctx.scene.slot_raw(slot as u32) != SCENE_NONE { ctx.scene.presented_by_slot(slot as u32) } else { ctx.scene.presented(id) }
}
#[inline(always)] #[doc(hidden)] pub fn contains(tree: &TreeState, scene: &Scene, id: NodeId) -> bool { implicit_slot_of_id(tree, id).is_some() || scene.contains(id) }
#[inline(always)] #[doc(hidden)] pub fn contains_at(tree: &TreeState, scene: &Scene, slot: usize, id: NodeId) -> bool { is_implicit_slot(tree, slot, id) || scene.slot_raw(slot as u32) != SCENE_NONE || scene.contains(id) }
#[inline(always)] #[doc(hidden)] pub fn phase(tree: &TreeState, scene: &Scene, id: NodeId) -> Option<PresencePhase> { if implicit_slot_of_id(tree, id).is_some() { Some(PresencePhase::Present) } else { scene.phase(id) } }
#[inline(always)] #[doc(hidden)] pub fn phase_at(tree: &TreeState, scene: &Scene, slot: usize, id: NodeId) -> Option<PresencePhase> {
    if is_implicit_slot(tree, slot, id) { return Some(PresencePhase::Present); }
    if scene.slot_raw(slot as u32) != SCENE_NONE { scene.phase_by_slot(slot as u32) } else { scene.phase(id) }
}
#[inline(always)] #[doc(hidden)] pub fn is_exiting_phase(scene: &Scene, id: NodeId) -> bool { matches!(scene.phase(id), Some(PresencePhase::Exiting { .. })) }
#[inline(always)] #[doc(hidden)] pub fn is_exiting_phase_at(scene: &Scene, slot: usize, id: NodeId) -> bool {
    let p = if scene.slot_raw(slot as u32) != SCENE_NONE { scene.phase_by_slot(slot as u32) } else { scene.phase(id) };
    matches!(p, Some(PresencePhase::Exiting { .. }))
}
#[inline(always)] #[doc(hidden)] pub fn slot_of(scene: &Scene, id: NodeId) -> Option<u32> { scene.slot_of(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_rect(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<MRect> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { let p = resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, s)?; return Some(MRect::new(p.origin_x64 as f32, p.origin_y64 as f32, p.frame.w, p.frame.h)); }
    ctx.scene.exact_rect(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_rect_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<MRect> {
    if is_implicit_slot(ctx.tree, slot, id) { let p = resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, slot)?; return Some(MRect::new(p.origin_x64 as f32, p.origin_y64 as f32, p.frame.w, p.frame.h)); }
    if ctx.scene.slot_raw(slot as u32) != SCENE_NONE { ctx.scene.exact_rect_by_slot(slot as u32) } else { ctx.scene.exact_rect(id) }
}
#[inline(always)] #[doc(hidden)] pub fn rest(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<MRect> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return implicit_rest(ctx.tree, ctx.geom, ctx.scene, s); }
    ctx.scene.rest(id)
}
#[inline(always)] #[doc(hidden)] pub fn rest_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<MRect> {
    if is_implicit_slot(ctx.tree, slot, id) { return implicit_rest(ctx.tree, ctx.geom, ctx.scene, slot); }
    if ctx.scene.slot_raw(slot as u32) != SCENE_NONE { ctx.scene.rest_by_slot(slot as u32) } else { ctx.scene.rest(id) }
}
#[inline(always)] #[doc(hidden)] pub fn exact_rest(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<MRect> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return implicit_exact_rest(ctx.tree, ctx.geom, ctx.scene, s).map(|(r, _)| r); }
    ctx.scene.exact_rest(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_rest_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<MRect> {
    if is_implicit_slot(ctx.tree, slot, id) { return implicit_exact_rest(ctx.tree, ctx.geom, ctx.scene, slot).map(|(r, _)| r); }
    ctx.scene.exact_rest(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_rest_with_y_f64(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<(MRect, f64)> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return implicit_exact_rest(ctx.tree, ctx.geom, ctx.scene, s); }
    ctx.scene.exact_rest_with_y_f64(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_rest_with_y_f64_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<(MRect, f64)> {
    if is_implicit_slot(ctx.tree, slot, id) { return implicit_exact_rest(ctx.tree, ctx.geom, ctx.scene, slot); }
    ctx.scene.exact_rest_with_y_f64(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_x_f64(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<f64> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, s).map(|p| p.origin_x64); }
    ctx.scene.exact_x_f64(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_x_f64_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<f64> {
    if is_implicit_slot(ctx.tree, slot, id) { return resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, slot).map(|p| p.origin_x64); }
    if ctx.scene.slot_raw(slot as u32) != SCENE_NONE { ctx.scene.exact_x_f64_by_slot(slot as u32) } else { ctx.scene.exact_x_f64(id) }
}
#[inline(always)] #[doc(hidden)] pub fn exact_y_f64(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<f64> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, s).map(|p| p.origin_y64); }
    ctx.scene.exact_y_f64(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_y_f64_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<f64> {
    if is_implicit_slot(ctx.tree, slot, id) { return resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, slot).map(|p| p.origin_y64); }
    if ctx.scene.slot_raw(slot as u32) != SCENE_NONE { ctx.scene.exact_y_f64_by_slot(slot as u32) } else { ctx.scene.exact_y_f64(id) }
}
#[inline(always)] #[doc(hidden)] pub fn exact_scroll_pose(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<(MRect, f64, f32)> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { let p = resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, s)?; return Some((MRect::new(p.origin_x64 as f32, p.origin_y64 as f32, p.frame.w, p.frame.h), p.origin_y64, 0.5)); }
    ctx.scene.exact_scroll_pose(id)
}
#[inline(always)] #[doc(hidden)] pub fn exact_scroll_pose_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<(MRect, f64, f32)> {
    if is_implicit_slot(ctx.tree, slot, id) { let p = resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, slot)?; return Some((MRect::new(p.origin_x64 as f32, p.origin_y64 as f32, p.frame.w, p.frame.h), p.origin_y64, 0.5)); }
    ctx.scene.exact_scroll_pose(id)
}
#[inline(always)] #[doc(hidden)] pub fn world(ctx: SceneReadCtx<'_>, id: NodeId) -> Option<MRect> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return Some(implicit_world_rect(ctx, s)); }
    ctx.scene.world(id)
}
#[inline(always)] #[doc(hidden)] pub fn world_at(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId) -> Option<MRect> {
    if is_implicit_slot(ctx.tree, slot, id) { return Some(implicit_world_rect(ctx, slot)); }
    ctx.scene.world(id)
}
#[inline(always)] #[doc(hidden)] pub fn is_resting(tree: &TreeState, scene: &Scene, id: NodeId) -> bool { implicit_slot_of_id(tree, id).is_some() || scene.is_resting(id) }
#[inline(always)] #[doc(hidden)] pub fn is_resting_at(ctx: SceneReadCtx<'_>, id: NodeId, frame: MRect) -> bool {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return ctx.geom.local_tree(ctx.tree, s) == frame && (ctx.scene.store().active_len() == 0 || !ctx.scene.store().is_node_animating(id)); }
    ctx.scene.is_resting_at(id, frame)
}
#[inline(always)] #[doc(hidden)] pub fn is_pose_settled(tree: &TreeState, scene: &Scene, id: NodeId) -> bool { implicit_slot_of_id(tree, id).is_some() || scene.is_pose_settled(id) }
#[inline(always)] #[doc(hidden)] pub fn is_presented(tree: &TreeState, scene: &Scene, id: NodeId) -> bool {
    if let Some(s) = implicit_slot_of_id(tree, id) { implicit_is_presented(tree, scene, s) } else { scene.is_presented(id) }
}
#[inline(always)] #[doc(hidden)] pub fn is_presented_at(tree: &TreeState, scene: &Scene, slot: usize, id: NodeId) -> bool {
    if is_implicit_slot(tree, slot, id) { implicit_is_presented(tree, scene, slot) } else { is_scene_presented_at(tree, scene, slot) }
}
#[inline(always)] #[doc(hidden)] pub fn is_all_resting(scene: &Scene) -> bool { scene.is_all_resting() }
#[inline(always)] #[doc(hidden)] pub fn len(tree: &TreeState, scene: &Scene) -> usize { scene.len() + tree.implicit_static_count() }
#[inline(always)] #[doc(hidden)] pub fn get<T: Animatable>(ctx: SceneReadCtx<'_>, id: NodeId, prop: Prop<T>) -> Option<T> {
    if let Some(s) = implicit_slot_of_id(ctx.tree, id) { return implicit_get(ctx, s, id, prop); }
    ctx.scene.get(id, prop)
}
#[inline(always)] #[doc(hidden)] pub fn get_at<T: Animatable>(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, prop: Prop<T>) -> Option<T> {
    if is_implicit_slot(ctx.tree, slot, id) { return implicit_get(ctx, slot, id, prop); }
    if ctx.scene.slot_raw(slot as u32) != SCENE_NONE { ctx.scene.get_by_slot(slot as u32, prop) } else { ctx.scene.get(id, prop) }
}
#[inline(always)] #[doc(hidden)] pub fn get_custom<T: Animatable>(scene: &Scene, id: NodeId, prop: Prop<T>) -> Option<T> {
    #[cfg(debug_assertions)] debug_assert!(!is_builtin_prop(prop.id), "get_custom called with builtin prop {:?}", prop.id);
    (scene.store().track_len() > 0).then(|| scene.store().get(id, prop)).flatten()
}
#[inline(always)] #[doc(hidden)] pub fn get_offset_or_zero(scene: &Scene, id: NodeId) -> Vec2 {
    if scene.store().track_len() == 0 { Vec2::ZERO } else { scene.store().get(id, prop::OFFSET).unwrap_or(Vec2::ZERO) }
}
#[inline(always)] #[doc(hidden)] pub fn frame_or_old_at(tree: &TreeState, old: &OldTreeView<'_>, old_geom: NodeGeom<'_>, scene: &Scene, slot: usize, id: NodeId) -> Option<MRect> {
    if is_implicit_slot(tree, slot, id) { return old.old_node(slot).filter(|o| o.id == id && o.is_implicit_static()).map(|o| implicit_local_rect_old(old_geom, old, o)); }
    if scene.slot_raw(slot as u32) != SCENE_NONE { scene.get_by_slot(slot as u32, prop::FRAME) } else { scene.get(id, prop::FRAME) }
}
#[inline(always)] #[doc(hidden)] pub fn get_old_node<T: Animatable>(old: &OldTreeView<'_>, old_geom: NodeGeom<'_>, scene: &Scene, old_n: &Node, prop: Prop<T>) -> Option<T> {
    if old_n.is_implicit_static() && !scene.contains(old_n.id) { return implicit_base(old_n, || implicit_local_rect_old(old_geom, old, old_n), prop); }
    scene.get(old_n.id, prop)
}

// Split-borrow mutator helpers.

#[inline(always)] #[doc(hidden)] pub fn set_mounted<T: Animatable>(scene: &mut Scene, id: NodeId, prop: Prop<T>, value: T) { scene.set(id, prop, value); }
#[inline(always)] #[doc(hidden)] pub fn animate_mounted<T: Animatable>(scene: &mut Scene, id: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) { scene.animate(id, prop, target, anim); }
#[inline(always)] #[doc(hidden)] pub fn snap_mounted<T: Animatable>(scene: &mut Scene, id: NodeId, prop: Prop<T>, value: T) { scene.snap(id, prop, value); }
#[inline(always)] #[doc(hidden)] pub fn unmount_mounted(scene: &mut Scene, id: NodeId) { scene.unmount(id); }
#[inline(always)] #[doc(hidden)] pub fn set<T: Animatable>(tree: &mut TreeState, layout: &LayoutEngine, scene: &mut Scene, id: NodeId, prop: Prop<T>, value: T) { ensure_scene_mounted_id_with_layout(tree, layout, scene, id); scene.set(id, prop, value); }
#[inline(always)] #[doc(hidden)] pub fn unmount(tree: &mut TreeState, scene: &mut Scene, id: NodeId) {
    if let Some(s) = implicit_slot_of_id(tree, id) { tree.set_implicit_static(s, false); tree.clear_implicit_unpresented(s); return; }
    scene.unmount(id);
}

// `RuntimeCore` inherent wrappers.

impl RuntimeCore {
    #[inline(always)] #[doc(hidden)] pub fn scene_ctx(&self) -> SceneReadCtx<'_> { SceneReadCtx::new(&self.tree, &self.commit.layout, &self.scene) }
    #[inline(always)] #[doc(hidden)] pub fn ensure_scene_mounted(&mut self, slot: usize) { let Self { tree, scene, commit, .. } = self; ensure_scene_mounted_with_layout(tree, &commit.layout, scene, slot); }
    #[inline(always)] #[doc(hidden)] pub fn ensure_scene_mounted_id(&mut self, id: NodeId) { let Self { tree, scene, commit, .. } = self; ensure_scene_mounted_id_with_layout(tree, &commit.layout, scene, id); }

    /// Materializes every live implicit-static node into `self.scene` top-down (called before
    /// attaching a `MotionTrace` so `Scene::set_trace` can promote the full tree).
    #[cold] #[inline(never)] #[doc(hidden)]
    pub fn ensure_all_implicit_mounted(&mut self) {
        if self.tree.implicit_static_count() == 0 { return; }
        let Self { tree, scene, commit, .. } = self;
        let slots: Vec<usize> = tree.iter_present_slot_nodes().filter_map(|(s, n)| n.is_implicit_static().then_some(s)).collect();
        for s in slots { ensure_scene_mounted_with_layout(tree, &commit.layout, scene, s); }
    }

    #[inline] #[doc(hidden)]
    pub fn scene_ready_from_rest_at(&mut self, slot: usize, id: NodeId, p: Prop<f32>, rest: f32, to: f32) -> bool {
        if self.scene.store().has(id, p) { return true; }
        if to == rest { return false; }
        self.ensure_scene_mounted(slot);
        self.scene.set(id, p, rest);
        true
    }

    #[inline(always)] #[doc(hidden)] pub fn scene_presented(&self, id: NodeId) -> Option<Presented> { presented(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_presented_at(&self, slot: usize, id: NodeId) -> Option<Presented> { presented_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_contains(&self, id: NodeId) -> bool { contains(&self.tree, &self.scene, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_contains_at(&self, slot: usize, id: NodeId) -> bool { contains_at(&self.tree, &self.scene, slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_phase(&self, id: NodeId) -> Option<PresencePhase> { phase(&self.tree, &self.scene, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_phase_at(&self, slot: usize, id: NodeId) -> Option<PresencePhase> { phase_at(&self.tree, &self.scene, slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_slot_of(&self, id: NodeId) -> Option<u32> { self.scene.slot_of(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rect(&self, id: NodeId) -> Option<MRect> { exact_rect(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rect_at(&self, slot: usize, id: NodeId) -> Option<MRect> { exact_rect_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_rest(&self, id: NodeId) -> Option<MRect> { rest(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_rest_at(&self, slot: usize, id: NodeId) -> Option<MRect> { rest_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest(&self, id: NodeId) -> Option<MRect> { exact_rest(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest_at(&self, slot: usize, id: NodeId) -> Option<MRect> { exact_rest_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest_with_y_f64(&self, id: NodeId) -> Option<(MRect, f64)> { exact_rest_with_y_f64(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest_with_y_f64_at(&self, slot: usize, id: NodeId) -> Option<(MRect, f64)> { exact_rest_with_y_f64_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_x_f64(&self, id: NodeId) -> Option<f64> { exact_x_f64(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_x_f64_at(&self, slot: usize, id: NodeId) -> Option<f64> { exact_x_f64_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_y_f64(&self, id: NodeId) -> Option<f64> { exact_y_f64(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_y_f64_at(&self, slot: usize, id: NodeId) -> Option<f64> { exact_y_f64_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_scroll_pose(&self, id: NodeId) -> Option<(MRect, f64, f32)> { exact_scroll_pose(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_scroll_pose_at(&self, slot: usize, id: NodeId) -> Option<(MRect, f64, f32)> { exact_scroll_pose_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_world(&self, id: NodeId) -> Option<MRect> { world(self.scene_ctx(), id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_world_at(&self, slot: usize, id: NodeId) -> Option<MRect> { world_at(self.scene_ctx(), slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_resting(&self, id: NodeId) -> bool { is_resting(&self.tree, &self.scene, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_resting_at(&self, id: NodeId, frame: MRect) -> bool { is_resting_at(self.scene_ctx(), id, frame) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_pose_settled(&self, id: NodeId) -> bool { is_pose_settled(&self.tree, &self.scene, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_presented(&self, id: NodeId) -> bool { is_presented(&self.tree, &self.scene, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_presented_at(&self, slot: usize, id: NodeId) -> bool { is_presented_at(&self.tree, &self.scene, slot, id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_all_resting(&self) -> bool { self.scene.is_all_resting() }
    #[inline(always)] #[doc(hidden)] pub fn scene_len(&self) -> usize { len(&self.tree, &self.scene) }
    #[inline(always)] #[doc(hidden)] pub fn scene_get<T: Animatable>(&self, id: NodeId, prop: Prop<T>) -> Option<T> { get(self.scene_ctx(), id, prop) }
    #[inline(always)] #[doc(hidden)] pub fn scene_get_at<T: Animatable>(&self, slot: usize, id: NodeId, prop: Prop<T>) -> Option<T> { get_at(self.scene_ctx(), slot, id, prop) }

    #[inline(always)] #[doc(hidden)]
    pub fn scene_presented_with_parent_origin(&self, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32) -> Option<(Presented, [f64; 2], u32)> {
        if let Some(s) = implicit_slot_of_id(&self.tree, id) { presented_with_parent_origin(self.scene_ctx(), s, id, parent_id, parent_origin_f64, parent_anc_intent) }
        else { self.scene.presented_with_parent_origin(id, parent_id, parent_origin_f64, parent_anc_intent) }
    }
    #[inline(always)] #[doc(hidden)]
    pub fn scene_resting_child_world_pose(&self, id: NodeId, parent_id: Option<NodeId>, parent_world_origin: (f64, f64)) -> Option<(MRect, f64, f32)> {
        if let Some(s) = implicit_slot_of_id(&self.tree, id) { resting_child_world_pose(self.scene_ctx(), s, id, parent_id, parent_world_origin) }
        else { self.scene.resting_child_world_pose(id, parent_id, parent_world_origin) }
    }
    #[inline(always)] #[doc(hidden)]
    pub fn scene_presented_resting_with_parent_origin(&self, id: NodeId, parent_origin_f64: [f64; 2]) -> Option<(Presented, [f64; 2])> {
        if let Some(s) = implicit_slot_of_id(&self.tree, id) { presented_resting_with_parent_origin(self.scene_ctx(), s, id, parent_origin_f64) }
        else { self.scene.presented_resting_with_parent_origin(id, parent_origin_f64) }
    }

    #[inline(always)] #[doc(hidden)] pub fn scene_set<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted_id(id); self.scene.set(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_at<T: Animatable>(&mut self, slot: usize, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted(slot); self.scene.set(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_animate<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) { self.ensure_scene_mounted_id(id); self.scene.animate(id, prop, target, anim); }
    #[inline(always)] #[doc(hidden)] pub fn scene_animate_at<T: Animatable>(&mut self, slot: usize, id: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) { self.ensure_scene_mounted(slot); self.scene.animate(id, prop, target, anim); }
    #[inline(always)] #[doc(hidden)] pub fn scene_snap<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted_id(id); self.scene.snap(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_snap_at<T: Animatable>(&mut self, slot: usize, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted(slot); self.scene.snap(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_frame(&mut self, id: NodeId, frame: MRect, anim: impl Into<LayoutAnim>) { self.ensure_scene_mounted_id(id); self.scene.set_frame(id, frame, anim); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_frame_at(&mut self, slot: usize, id: NodeId, frame: MRect, anim: impl Into<LayoutAnim>) {
        self.ensure_scene_mounted(slot);
        if self.scene.slot_raw(slot as u32) != SCENE_NONE { self.scene.set_frame_by_slot(slot as u32, frame, anim); } else { self.scene.set_frame(id, frame, anim); }
    }
    #[inline(always)] #[doc(hidden)] pub fn scene_land_frame(&mut self, id: NodeId, frame: MRect) { self.ensure_scene_mounted_id(id); self.scene.land_frame(id, frame); }
    #[inline(always)] #[doc(hidden)] pub fn scene_land_frame_at(&mut self, slot: usize, id: NodeId, frame: MRect) {
        if is_implicit_slot(&self.tree, slot, id) && self.geom().local_tree(&self.tree, slot) == frame {
            crate::runtime::hooks::paint::record_moved_one(&mut self.paint, id);
            return;
        }
        self.ensure_scene_mounted(slot);
        if self.scene.slot_raw(slot as u32) != SCENE_NONE { self.scene.land_frame_by_slot(slot as u32, frame); } else { self.scene.land_frame(id, frame); }
    }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_transition(&mut self, id: NodeId, transition: Transition) { self.ensure_scene_mounted_id(id); self.scene.set_transition(id, transition); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_transition_at(&mut self, slot: usize, id: NodeId, transition: Transition) {
        self.ensure_scene_mounted(slot);
        if self.scene.slot_raw(slot as u32) != SCENE_NONE { self.scene.set_transition_by_slot(slot as u32, transition); } else { self.scene.set_transition(id, transition); }
    }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove(&mut self, id: NodeId) { self.ensure_scene_mounted_id(id); self.scene.remove(id); }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove_at(&mut self, slot: usize, id: NodeId) { self.ensure_scene_mounted(slot); self.scene.remove(id); }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove_delayed(&mut self, id: NodeId, delay: f32) { self.ensure_scene_mounted_id(id); self.scene.remove_delayed(id, delay); }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove_delayed_at(&mut self, slot: usize, id: NodeId, delay: f32) { self.ensure_scene_mounted(slot); self.scene.remove_delayed(id, delay); }
    #[inline(always)] #[doc(hidden)] pub fn scene_unmount(&mut self, id: NodeId) { unmount(&mut self.tree, &mut self.scene, id); }
    #[inline(always)] #[doc(hidden)] pub fn scene_unmount_at(&mut self, slot: usize, id: NodeId) {
        if is_implicit_slot(&self.tree, slot, id) { self.tree.set_implicit_static(slot, false); self.tree.clear_implicit_unpresented(slot); return; }
        self.scene.unmount(id);
    }
}