//! Forwarding wrappers around `rune_motion::Scene` reads and mutations (`EG2-PR10b-1a`).
//!
//! Every helper is `#[inline(always)]` and delegates verbatim to `Scene` today so callers in
//! `rune-runtime-paint` and `rune-runtime-a11y` (and later `rune-runtime`) can be flipped to the
//! implicit static tier in `EG2-PR10b-2` with zero behavior change in this prep step.

#![forbid(unsafe_code)]

use rune_motion::{
    Anim, Animatable, LayoutAnim, NodeId, Phase as PresencePhase, Presented, Prop, Rect as MRect,
    RigidChildPose, Scene, Transition,
};

use super::RuntimeCore;

// Free functions for split-borrow callers holding `&Scene` / `&mut Scene`.

#[inline(always)] #[doc(hidden)] pub fn presented(scene: &Scene, id: NodeId) -> Option<Presented> { scene.presented(id) }
#[inline(always)] #[doc(hidden)] pub fn presented_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<Presented> { scene.presented(id) }
#[inline(always)] #[doc(hidden)] pub fn contains(scene: &Scene, id: NodeId) -> bool { scene.contains(id) }
#[inline(always)] #[doc(hidden)] pub fn contains_at(scene: &Scene, _slot: usize, id: NodeId) -> bool { scene.contains(id) }
#[inline(always)] #[doc(hidden)] pub fn phase(scene: &Scene, id: NodeId) -> Option<PresencePhase> { scene.phase(id) }
#[inline(always)] #[doc(hidden)] pub fn phase_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<PresencePhase> { scene.phase(id) }
#[inline(always)] #[doc(hidden)] pub fn slot_of(scene: &Scene, id: NodeId) -> Option<u32> { scene.slot_of(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_rect(scene: &Scene, id: NodeId) -> Option<MRect> { scene.exact_rect(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_rect_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<MRect> { scene.exact_rect(id) }
#[inline(always)] #[doc(hidden)] pub fn rest(scene: &Scene, id: NodeId) -> Option<MRect> { scene.rest(id) }
#[inline(always)] #[doc(hidden)] pub fn rest_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<MRect> { scene.rest(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_rest(scene: &Scene, id: NodeId) -> Option<MRect> { scene.exact_rest(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_rest_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<MRect> { scene.exact_rest(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_rest_with_y_f64(scene: &Scene, id: NodeId) -> Option<(MRect, f64)> { scene.exact_rest_with_y_f64(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_rest_with_y_f64_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<(MRect, f64)> { scene.exact_rest_with_y_f64(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_x_f64(scene: &Scene, id: NodeId) -> Option<f64> { scene.exact_x_f64(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_x_f64_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<f64> { scene.exact_x_f64(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_y_f64(scene: &Scene, id: NodeId) -> Option<f64> { scene.exact_y_f64(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_y_f64_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<f64> { scene.exact_y_f64(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_scroll_pose(scene: &Scene, id: NodeId) -> Option<(MRect, f64, f32)> { scene.exact_scroll_pose(id) }
#[inline(always)] #[doc(hidden)] pub fn exact_scroll_pose_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<(MRect, f64, f32)> { scene.exact_scroll_pose(id) }
#[inline(always)] #[doc(hidden)] pub fn world(scene: &Scene, id: NodeId) -> Option<MRect> { scene.world(id) }
#[inline(always)] #[doc(hidden)] pub fn world_at(scene: &Scene, _slot: usize, id: NodeId) -> Option<MRect> { scene.world(id) }
#[inline(always)] #[doc(hidden)] pub fn is_resting(scene: &Scene, id: NodeId) -> bool { scene.is_resting(id) }
#[inline(always)] #[doc(hidden)] pub fn is_resting_at(scene: &Scene, id: NodeId, frame: MRect) -> bool { scene.is_resting_at(id, frame) }
#[inline(always)] #[doc(hidden)] pub fn is_pose_settled(scene: &Scene, id: NodeId) -> bool { scene.is_pose_settled(id) }
#[inline(always)] #[doc(hidden)] pub fn is_presented(scene: &Scene, id: NodeId) -> bool { scene.is_presented(id) }
#[inline(always)] #[doc(hidden)] pub fn is_presented_at(scene: &Scene, _slot: usize, id: NodeId) -> bool { scene.is_presented(id) }
#[inline(always)] #[doc(hidden)] pub fn is_all_resting(scene: &Scene) -> bool { scene.is_all_resting() }
#[inline(always)] #[doc(hidden)] pub fn len(scene: &Scene) -> usize { scene.len() }
#[inline(always)] #[doc(hidden)] pub fn get<T: Animatable>(scene: &Scene, id: NodeId, prop: Prop<T>) -> Option<T> { scene.get(id, prop) }
#[inline(always)] #[doc(hidden)] pub fn get_at<T: Animatable>(scene: &Scene, _slot: usize, id: NodeId, prop: Prop<T>) -> Option<T> { scene.get(id, prop) }

// Top-down pose helpers.

#[inline(always)]
#[doc(hidden)]
pub fn presented_with_parent_origin(
    scene: &Scene,
    id: NodeId,
    parent_id: Option<NodeId>,
    parent_origin_f64: [f64; 2],
    parent_anc_intent: u32,
) -> Option<(Presented, [f64; 2], u32)> {
    scene.presented_with_parent_origin(id, parent_id, parent_origin_f64, parent_anc_intent)
}

#[inline(always)]
#[doc(hidden)]
pub fn offscreen_rect_with_parent_origin(
    scene: &Scene,
    id: NodeId,
    parent_id: Option<NodeId>,
    parent_origin_f64: [f64; 2],
    parent_anc_intent: u32,
) -> Option<([f32; 4], [f64; 2], u32)> {
    scene.offscreen_rect_with_parent_origin(id, parent_id, parent_origin_f64, parent_anc_intent)
}

#[inline(always)]
#[doc(hidden)]
pub fn rigid_child_pose_with_parent_origin(
    scene: &Scene,
    id: NodeId,
    parent_id: Option<NodeId>,
    parent_origin_f64: [f64; 2],
    parent_anc_intent: u32,
    parent_anc_moving: bool,
) -> Option<(RigidChildPose, [f64; 2], u32, bool)> {
    scene.rigid_child_pose_with_parent_origin(
        id,
        parent_id,
        parent_origin_f64,
        parent_anc_intent,
        parent_anc_moving,
    )
}

#[inline(always)]
#[doc(hidden)]
pub fn presented_stationary_top_down(
    scene: &Scene,
    id: NodeId,
    parent_id: Option<NodeId>,
    parent_origin_f64: [f64; 2],
) -> Option<(Presented, [f64; 2], [f32; 2])> {
    scene.presented_stationary_top_down(id, parent_id, parent_origin_f64)
}

#[inline(always)]
#[doc(hidden)]
pub fn resting_child_world_pose(
    scene: &Scene,
    id: NodeId,
    parent_id: Option<NodeId>,
    parent_world_origin: (f64, f64),
) -> Option<(MRect, f64, f32)> {
    scene.resting_child_world_pose(id, parent_id, parent_world_origin)
}

#[inline(always)]
#[doc(hidden)]
pub fn presented_resting_with_parent_origin(
    scene: &Scene,
    id: NodeId,
    parent_origin_f64: [f64; 2],
) -> Option<(Presented, [f64; 2])> {
    scene.presented_resting_with_parent_origin(id, parent_origin_f64)
}

// Mutator free functions for callers that split-borrow `&mut Scene`.

#[inline(always)] #[doc(hidden)] pub fn set<T: Animatable>(scene: &mut Scene, id: NodeId, prop: Prop<T>, value: T) { scene.set(id, prop, value); }
#[inline(always)] #[doc(hidden)] pub fn animate<T: Animatable>(scene: &mut Scene, id: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) { scene.animate(id, prop, target, anim); }
#[inline(always)] #[doc(hidden)] pub fn snap<T: Animatable>(scene: &mut Scene, id: NodeId, prop: Prop<T>, value: T) { scene.snap(id, prop, value); }
#[inline(always)] #[doc(hidden)] pub fn set_frame(scene: &mut Scene, id: NodeId, frame: MRect, anim: impl Into<LayoutAnim>) { scene.set_frame(id, frame, anim); }
#[inline(always)] #[doc(hidden)] pub fn land_frame(scene: &mut Scene, id: NodeId, frame: MRect) { scene.land_frame(id, frame); }
#[inline(always)] #[doc(hidden)] pub fn set_transition(scene: &mut Scene, id: NodeId, transition: Transition) { scene.set_transition(id, transition); }
#[inline(always)] #[doc(hidden)] pub fn remove(scene: &mut Scene, id: NodeId) { scene.remove(id); }
#[inline(always)] #[doc(hidden)] pub fn remove_delayed(scene: &mut Scene, id: NodeId, delay: f32) { scene.remove_delayed(id, delay); }
#[inline(always)] #[doc(hidden)] pub fn unmount(scene: &mut Scene, id: NodeId) { scene.unmount(id); }

// `RuntimeCore` inherent forwarding methods.

impl RuntimeCore {
    #[inline(always)] #[doc(hidden)] pub fn ensure_scene_mounted(&mut self, _slot: usize) {}
    #[inline(always)] #[doc(hidden)] pub fn ensure_scene_mounted_id(&mut self, _id: NodeId) {}

    #[inline(always)] #[doc(hidden)] pub fn scene_presented(&self, id: NodeId) -> Option<Presented> { self.scene.presented(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_presented_at(&self, _slot: usize, id: NodeId) -> Option<Presented> { self.scene.presented(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_contains(&self, id: NodeId) -> bool { self.scene.contains(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_contains_at(&self, _slot: usize, id: NodeId) -> bool { self.scene.contains(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_phase(&self, id: NodeId) -> Option<PresencePhase> { self.scene.phase(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_phase_at(&self, _slot: usize, id: NodeId) -> Option<PresencePhase> { self.scene.phase(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_slot_of(&self, id: NodeId) -> Option<u32> { self.scene.slot_of(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rect(&self, id: NodeId) -> Option<MRect> { self.scene.exact_rect(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rect_at(&self, _slot: usize, id: NodeId) -> Option<MRect> { self.scene.exact_rect(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_rest(&self, id: NodeId) -> Option<MRect> { self.scene.rest(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_rest_at(&self, _slot: usize, id: NodeId) -> Option<MRect> { self.scene.rest(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest(&self, id: NodeId) -> Option<MRect> { self.scene.exact_rest(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest_at(&self, _slot: usize, id: NodeId) -> Option<MRect> { self.scene.exact_rest(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest_with_y_f64(&self, id: NodeId) -> Option<(MRect, f64)> { self.scene.exact_rest_with_y_f64(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_rest_with_y_f64_at(&self, _slot: usize, id: NodeId) -> Option<(MRect, f64)> { self.scene.exact_rest_with_y_f64(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_x_f64(&self, id: NodeId) -> Option<f64> { self.scene.exact_x_f64(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_x_f64_at(&self, _slot: usize, id: NodeId) -> Option<f64> { self.scene.exact_x_f64(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_y_f64(&self, id: NodeId) -> Option<f64> { self.scene.exact_y_f64(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_y_f64_at(&self, _slot: usize, id: NodeId) -> Option<f64> { self.scene.exact_y_f64(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_scroll_pose(&self, id: NodeId) -> Option<(MRect, f64, f32)> { self.scene.exact_scroll_pose(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_exact_scroll_pose_at(&self, _slot: usize, id: NodeId) -> Option<(MRect, f64, f32)> { self.scene.exact_scroll_pose(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_world(&self, id: NodeId) -> Option<MRect> { self.scene.world(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_world_at(&self, _slot: usize, id: NodeId) -> Option<MRect> { self.scene.world(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_resting(&self, id: NodeId) -> bool { self.scene.is_resting(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_resting_at(&self, id: NodeId, frame: MRect) -> bool { self.scene.is_resting_at(id, frame) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_pose_settled(&self, id: NodeId) -> bool { self.scene.is_pose_settled(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_presented(&self, id: NodeId) -> bool { self.scene.is_presented(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_presented_at(&self, _slot: usize, id: NodeId) -> bool { self.scene.is_presented(id) }
    #[inline(always)] #[doc(hidden)] pub fn scene_is_all_resting(&self) -> bool { self.scene.is_all_resting() }
    #[inline(always)] #[doc(hidden)] pub fn scene_len(&self) -> usize { self.scene.len() }
    #[inline(always)] #[doc(hidden)] pub fn scene_get<T: Animatable>(&self, id: NodeId, prop: Prop<T>) -> Option<T> { self.scene.get(id, prop) }
    #[inline(always)] #[doc(hidden)] pub fn scene_get_at<T: Animatable>(&self, _slot: usize, id: NodeId, prop: Prop<T>) -> Option<T> { self.scene.get(id, prop) }

    #[inline(always)]
    #[doc(hidden)]
    pub fn scene_presented_with_parent_origin(
        &self,
        id: NodeId,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
    ) -> Option<(Presented, [f64; 2], u32)> {
        self.scene.presented_with_parent_origin(id, parent_id, parent_origin_f64, parent_anc_intent)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn scene_resting_child_world_pose(
        &self,
        id: NodeId,
        parent_id: Option<NodeId>,
        parent_world_origin: (f64, f64),
    ) -> Option<(MRect, f64, f32)> {
        self.scene.resting_child_world_pose(id, parent_id, parent_world_origin)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn scene_presented_resting_with_parent_origin(
        &self,
        id: NodeId,
        parent_origin_f64: [f64; 2],
    ) -> Option<(Presented, [f64; 2])> {
        self.scene.presented_resting_with_parent_origin(id, parent_origin_f64)
    }

    #[inline(always)] #[doc(hidden)] pub fn scene_set<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted_id(id); self.scene.set(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_at<T: Animatable>(&mut self, slot: usize, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted(slot); self.scene.set(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_animate<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) { self.ensure_scene_mounted_id(id); self.scene.animate(id, prop, target, anim); }
    #[inline(always)] #[doc(hidden)] pub fn scene_animate_at<T: Animatable>(&mut self, slot: usize, id: NodeId, prop: Prop<T>, target: T, anim: impl Into<Anim>) { self.ensure_scene_mounted(slot); self.scene.animate(id, prop, target, anim); }
    #[inline(always)] #[doc(hidden)] pub fn scene_snap<T: Animatable>(&mut self, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted_id(id); self.scene.snap(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_snap_at<T: Animatable>(&mut self, slot: usize, id: NodeId, prop: Prop<T>, value: T) { self.ensure_scene_mounted(slot); self.scene.snap(id, prop, value); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_frame(&mut self, id: NodeId, frame: MRect, anim: impl Into<LayoutAnim>) { self.ensure_scene_mounted_id(id); self.scene.set_frame(id, frame, anim); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_frame_at(&mut self, slot: usize, id: NodeId, frame: MRect, anim: impl Into<LayoutAnim>) { self.ensure_scene_mounted(slot); self.scene.set_frame(id, frame, anim); }
    #[inline(always)] #[doc(hidden)] pub fn scene_land_frame(&mut self, id: NodeId, frame: MRect) { self.ensure_scene_mounted_id(id); self.scene.land_frame(id, frame); }
    #[inline(always)] #[doc(hidden)] pub fn scene_land_frame_at(&mut self, slot: usize, id: NodeId, frame: MRect) { self.ensure_scene_mounted(slot); self.scene.land_frame(id, frame); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_transition(&mut self, id: NodeId, transition: Transition) { self.ensure_scene_mounted_id(id); self.scene.set_transition(id, transition); }
    #[inline(always)] #[doc(hidden)] pub fn scene_set_transition_at(&mut self, slot: usize, id: NodeId, transition: Transition) { self.ensure_scene_mounted(slot); self.scene.set_transition(id, transition); }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove(&mut self, id: NodeId) { self.ensure_scene_mounted_id(id); self.scene.remove(id); }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove_at(&mut self, slot: usize, id: NodeId) { self.ensure_scene_mounted(slot); self.scene.remove(id); }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove_delayed(&mut self, id: NodeId, delay: f32) { self.ensure_scene_mounted_id(id); self.scene.remove_delayed(id, delay); }
    #[inline(always)] #[doc(hidden)] pub fn scene_remove_delayed_at(&mut self, slot: usize, id: NodeId, delay: f32) { self.ensure_scene_mounted(slot); self.scene.remove_delayed(id, delay); }
    #[inline(always)] #[doc(hidden)] pub fn scene_unmount(&mut self, id: NodeId) { self.scene.unmount(id); }
    #[inline(always)] #[doc(hidden)] pub fn scene_unmount_at(&mut self, _slot: usize, id: NodeId) { self.scene.unmount(id); }
}
