//! Thin compile-time stub for `runtime::paint::build::spatial_scope` when `retained-paint` is
//! disabled outside unit-test builds. Every instance paints on the flat (`sid = 0`) path.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables, clippy::too_many_arguments, clippy::type_complexity)]

use crate::el::StickyEdge;
use super::*;

#[doc(hidden)]
pub struct SpatialScrollArgs<'a> {
    #[doc(hidden)] pub i: usize, #[doc(hidden)] pub s: f32, #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub presented_bottom_pt: f32, #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub anchor: [f32; 2], #[doc(hidden)] pub anchor_to: [f32; 2],
    #[doc(hidden)] pub turn_index: u32, #[doc(hidden)] pub snap_off: bool,
    #[doc(hidden)] pub has_own_turn: bool, #[doc(hidden)] pub has_cover: bool, #[doc(hidden)] pub has_origin_contain: bool,
    #[doc(hidden)] pub in_cache: bool, #[doc(hidden)] pub open_cache: bool, #[doc(hidden)] pub skip_paint: bool,
    #[doc(hidden)] pub is_flight: bool, #[doc(hidden)] pub raised: bool, #[doc(hidden)] pub loop_drawn: bool,
    #[doc(hidden)] pub pinh: &'a Inh, #[doc(hidden)] pub pcold_buf: Option<&'a InhCold>,
    #[doc(hidden)] pub next_cold: Option<&'a mut InhCold>, #[doc(hidden)] pub layers: &'a [(usize, usize, usize)],
    #[doc(hidden)] pub pre_offset: (f32, f32, [f32; 2]),
    #[doc(hidden)] pub dx: &'a mut f32, #[doc(hidden)] pub dy: &'a mut f32, #[doc(hidden)] pub next_rigid: &'a mut [f32; 2],
    #[doc(hidden)] pub clip: &'a mut [f32; 4], #[doc(hidden)] pub hit_clip: &'a mut [f32; 4],
    #[doc(hidden)] pub fade: &'a mut [f32; 4], #[doc(hidden)] pub fade_origin: &'a mut [f32; 4],
    #[doc(hidden)] pub hit_fade: &'a mut [f32; 4], #[doc(hidden)] pub hit_origin: &'a mut [f32; 4],
    #[doc(hidden)] pub rounded: &'a mut Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub outer_fade: ([f32; 4], [f32; 4]),
}

#[doc(hidden)]
pub trait PaintBuildSpatialScopeCoreExt {
    fn begin_spatial_frame(&mut self, retry: bool, vp: [f32; 4]);
    fn close_spatial_scopes_for_node(&mut self, node_parent: Option<usize>, lifted: bool);
    fn disable_keep_for_spatial_retry(&mut self);
    fn spill_active_spatial(&mut self);
    fn apply_spatial_sticky(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, sticky_y: Option<(StickyEdge, f32, bool)>, sticky_x: Option<(StickyEdge, f32)>, pinh: &mut Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)]) -> f32;
    fn try_open_spatial_promoted_scope(&mut self, i: usize, p: &mut rune_motion::Presented, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)], is_flight: bool, raised: bool, s: f32) -> bool;
    fn tag_spatial_node_instances(&mut self, i: usize, first_instance: usize, blocked: bool);
    fn try_open_scroll_spatial_scope(&mut self, a: SpatialScrollArgs<'_>) -> bool;
    fn abort_spatial_pass_for_retry(&mut self, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>) -> bool;
    fn snapshot_spatial_rigid_scopes(&mut self, s: f32);
    fn finish_spatial_frame(&mut self, s: f32, vp: [f32; 4], build_changed: bool);
    fn try_spatial_pure_scroll(&mut self, s: f32) -> bool;
    fn finish_spatial_pure_scroll_interaction(&mut self, hit_changed: bool) -> bool;
}

impl PaintBuildSpatialScopeCoreExt for RuntimeCore {
    #[inline(always)] fn begin_spatial_frame(&mut self, _retry: bool, _vp: [f32; 4]) {}
    #[inline(always)] fn close_spatial_scopes_for_node(&mut self, _node_parent: Option<usize>, _lifted: bool) {}
    #[inline(always)] fn disable_keep_for_spatial_retry(&mut self) {}
    #[inline(always)] fn spill_active_spatial(&mut self) {}
    #[inline(always)] fn apply_spatial_sticky(&mut self, _i: usize, _node_parent: Option<usize>, _p: &rune_motion::Presented, _sticky_y: Option<(StickyEdge, f32, bool)>, _sticky_x: Option<(StickyEdge, f32)>, _pinh: &mut Inh, _pinh_clips: ([f32; 4], [f32; 4]), _pcold_buf: &mut Option<InhCold>, _layers: &[(usize, usize, usize)]) -> f32 { 1.0 }
    #[inline(always)] fn try_open_spatial_promoted_scope(&mut self, _i: usize, _p: &mut rune_motion::Presented, _pinh: &mut Inh, _pinh_clips: &mut ([f32; 4], [f32; 4]), _pcold_buf: &mut Option<InhCold>, _layers: &[(usize, usize, usize)], _is_flight: bool, _raised: bool, _s: f32) -> bool { false }
    #[inline(always)] fn tag_spatial_node_instances(&mut self, _i: usize, _first_instance: usize, _blocked: bool) {}
    #[inline(always)] fn try_open_scroll_spatial_scope(&mut self, _a: SpatialScrollArgs<'_>) -> bool { false }
    #[inline(always)] fn abort_spatial_pass_for_retry(&mut self, _layers: &mut Vec<(usize, usize, usize)>, _active_cache: &mut Option<ActiveCache>) -> bool { false }
    #[inline(always)] fn snapshot_spatial_rigid_scopes(&mut self, _s: f32) {}
    #[inline(always)] fn finish_spatial_frame(&mut self, _s: f32, _vp: [f32; 4], _build_changed: bool) {}
    #[inline(always)] fn try_spatial_pure_scroll(&mut self, _s: f32) -> bool { false }
    #[inline(always)] fn finish_spatial_pure_scroll_interaction(&mut self, _hit_changed: bool) -> bool { false }
}
