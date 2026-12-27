//! Thin compile-time stub for `runtime::commit::eager_scroll_cull` when `eager-scroll-cull` is
//! disabled outside unit-test builds. Eager (non-virtual) scroll lists lay out and shape all rows
//! directly with identical rendered output.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use super::*;

#[doc(hidden)]
pub const MANDATORY_OVERSCAN_VIEWPORTS: f32 = 0.30;

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct EagerCullViewport {
    #[doc(hidden)] pub vp_id: NodeId,
    #[doc(hidden)] pub list_id: NodeId,
    #[doc(hidden)] pub list_top: f32,
    #[doc(hidden)] pub viewport_h: f32,
    #[doc(hidden)] pub content_h: f32,
    #[doc(hidden)] pub scroll_y: f32,
    #[doc(hidden)] pub mat_y0: f32,
    #[doc(hidden)] pub mat_y1: f32,
    #[doc(hidden)] pub active_start: u32,
    #[doc(hidden)] pub active_end: u32,
    #[doc(hidden)] pub pinned_bottom: bool,
    #[doc(hidden)] pub has_deferred: bool,
    #[doc(hidden)] pub overscan_incomplete: bool,
    #[doc(hidden)] pub pinned_children: Vec<u32>,
    #[doc(hidden)] pub revealed_rows: Vec<u32>,
}

impl EagerCullViewport {
    #[inline(always)] #[doc(hidden)] pub fn is_pinned(&self, _row_ordinal: u32) -> bool { true }
    #[inline(always)] #[doc(hidden)] pub fn list_idx(&self) -> usize { 0 }
    #[inline(always)] pub(crate) fn is_unpinned_offscreen_row_with_cursor(&self, _row_slot: usize, _cursor: &mut usize, _cached_run: &mut (usize, usize)) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn has_fresh_rows_tree(&self, _tree: &types::TreeState, _list_idx: usize) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn unpinned_offscreen_row_ordinals_at(&self, _tree: &types::TreeState, _row_slot: usize) -> Option<(usize, usize)> { None }
    #[inline(always)] #[doc(hidden)] pub fn unpinned_offscreen_run_at_tree(&self, _tree: &types::TreeState, _node_idx: usize) -> Option<(usize, usize)> { None }
    #[inline(always)] #[doc(hidden)] pub fn needs_materialize(&self, _cur_scroll_y: f32, _cur_vp_h: f32) -> bool { false }
}

#[derive(Default)]
#[doc(hidden)]
pub struct EagerScrollCullState {
    #[doc(hidden)] pub release_gen: u64,
}

impl EagerScrollCullState {
    #[inline(always)] #[doc(hidden)] pub fn is_empty(&self) -> bool { true }
    #[inline(always)] #[doc(hidden)] pub fn mutation_gen(&self) -> u64 { 0 }
    #[inline(always)] pub(crate) fn bump_mutation_gen(&mut self) {}
    #[inline(always)] #[doc(hidden)] pub fn disabled(&self) -> bool { true }
    #[inline(always)] #[doc(hidden)] pub fn viewports(&self) -> &[EagerCullViewport] { &[] }
    #[inline(always)] #[doc(hidden)] pub fn viewports_mut(&mut self) -> &mut [EagerCullViewport] { &mut [] }
    #[inline(always)] #[doc(hidden)] pub fn set(&mut self, _viewports: Vec<EagerCullViewport>) {}
    #[inline(always)] #[doc(hidden)] pub fn shrink(&mut self) {}
    #[inline(always)] #[doc(hidden)] pub fn estimated_bytes(&self) -> usize { 0 }
    #[inline(always)] #[doc(hidden)] pub fn has_incomplete_overscan(&self) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn needs_materialize_at(&self, _vp_id: NodeId, _scroll_y: f32) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn remap_or_clear(&mut self, _remap: &[u32]) {}
    #[inline(always)] #[doc(hidden)] pub fn prune_for_tree(&mut self, _tree: &types::TreeState) {}
}

#[derive(Default)]
#[doc(hidden)]
pub struct CullPlan;

impl CullPlan {
    #[inline(always)] #[doc(hidden)] pub fn is_empty(&self) -> bool { true }
}

#[inline(always)]
#[doc(hidden)]
pub fn prepare_cull_plan(_m: &mut Measurement<'_>, _taffy: &mut LayoutEngine) -> CullPlan {
    CullPlan
}

#[inline(always)]
#[doc(hidden)]
pub fn mark_deferred_rows(
    _m: &mut Measurement<'_>,
    _taffy: &mut LayoutEngine,
    _text: &mut TextSystem,
    _scale: f32,
    _plan: &CullPlan,
) -> Vec<EagerCullViewport> {
    Vec::new()
}

impl RuntimeCore {
    #[inline(always)] #[doc(hidden)] pub fn ensure_row_materialized(&mut self, _row_slot: types::NodeSlot) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn materialize_deferred_for_reveal(&mut self, _scope: Option<&str>, _key: &str, _highlight: Option<&str>) {}
    #[inline(always)] #[doc(hidden)] pub fn materialize_eager_scroll_culls(&mut self) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn materialize_eager_scroll_culls_within(&mut self, _budget: usize, _max_rows: usize) -> bool { false }
    #[inline(always)] #[doc(hidden)] pub fn materialize_all_eager_scroll_culls(&mut self) {}
}
