//! Zero-alloc-on-cold typed dispatch table for erased [`PaintState`] engine slots (`fast`, `keep`,
//! `pixel_snap`, `node_caches`, `text_quads`, `gradient_glyphs`).
//!
//! Every cold read, clear, or invalidation forwarder checks `slot.as_slot().is_some()` before
//! loading [`PAINT_SLOT_HOOK`], guaranteeing untouched slots never allocate or trigger hook
//! initialization.

#![forbid(unsafe_code)]

use rune_core::HashMap;
use std::sync::OnceLock;

use rune_motion::NodeId;

use crate::frame::stage::{FrameExecPath, PaintKeepFastPathSnapshot};
use crate::runtime::frame::idle_paint::IdlePaintStamp;
use crate::runtime::paint::state::PaintState;
use crate::runtime::types::{CommitDelta, TreeState};

use super::load_slot;

/// Snapshot of `PaintFastState` idle-build flags read in one call by `frame::idle_paint`.
#[derive(Clone, Copy, Default)]
#[doc(hidden)]
pub struct IdleFastSnapshot {
    #[doc(hidden)] pub headless_step: bool,
    #[doc(hidden)] pub headless_geom_only: bool,
    #[doc(hidden)] pub has_snapshot_recorder: bool,
    #[doc(hidden)] pub frame_quiet: bool,
    #[doc(hidden)] pub frame_pixels_candidate: bool,
    #[doc(hidden)] pub frame_active_shape_candidate: bool,
    #[doc(hidden)] pub idle_stamp: Option<IdlePaintStamp>,
}

/// Dispatch table covering every cross-crate read/mutation of erased [`PaintState`] slots.
#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct PaintSlotHooks {
    #[doc(hidden)] pub set_keep_off_once: fn(&mut PaintState),
    #[doc(hidden)] pub on_identity_nodes_gen: fn(&mut PaintState, u64, u64),
    #[doc(hidden)] pub note_commit_delta: fn(&mut PaintState, u64, u64, usize, &CommitDelta, u64),
    #[doc(hidden)] pub clear_same_id_topo: fn(&mut PaintState),
    #[doc(hidden)] pub carry_painted_rev_epoch: fn(&mut PaintState, NodeId, u32, u32) -> Option<u64>,
    #[doc(hidden)] pub image_resume_pending: fn(&PaintState) -> bool,
    #[doc(hidden)] pub had_any_surface: fn(&PaintState) -> bool,
    #[doc(hidden)] pub invalidate_idle: fn(&mut PaintState),
    #[doc(hidden)] pub invalidate_upload_prefix: fn(&mut PaintState),
    #[doc(hidden)] pub invalidate_keep_and_idle: fn(&mut PaintState, bool),
    #[doc(hidden)] pub invalidate_cycles: fn(&mut PaintState),
    #[doc(hidden)] pub remap_pixel_probes: fn(&mut PaintState, &TreeState, &[u32], usize),
    #[doc(hidden)] pub clear_text_and_gradient_quads: fn(&mut PaintState),
    #[doc(hidden)] pub paint_keep_stats: fn(&PaintState) -> PaintKeepFastPathSnapshot,
    #[doc(hidden)] pub last_frame_exec_path: fn(&PaintState) -> FrameExecPath,
    #[doc(hidden)] pub last_frame_paint_passes: fn(&PaintState) -> u8,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub keep_track_reasons: fn(&PaintState) -> bool,
    #[doc(hidden)] pub begin_frame_telemetry: fn(&mut PaintState, bool),
    #[doc(hidden)] pub finish_frame_telemetry: fn(&mut PaintState, bool, bool, bool, u32, u32),
    #[doc(hidden)] pub set_frame_candidates: fn(&mut PaintState, bool, bool, bool),
    #[doc(hidden)] pub has_node_caches: fn(&PaintState) -> bool,
    #[doc(hidden)] pub invalidate_resident_cache_idle: fn(&mut PaintState, &HashMap<u64, u64>),
    #[doc(hidden)] pub note_atlas_miss_glyphs: fn(&mut PaintState, bool) -> bool,
    #[doc(hidden)] pub can_reuse_keep_same_frame: fn(&PaintState) -> bool,
    #[doc(hidden)] pub invalidate_idle_and_can_reuse_keep_same_frame: fn(&mut PaintState) -> bool,
    #[doc(hidden)] pub set_last_build_landed_entrance: fn(&mut PaintState),
    #[doc(hidden)] pub keep_subtree_end_for_gen: fn(&PaintState, usize, usize, u64) -> Option<usize>,
    #[doc(hidden)] pub on_animated_images_paused_changed: fn(&mut PaintState, bool),
    #[doc(hidden)] pub keep_built_srgb_blend: fn(&PaintState) -> Option<bool>,
    #[doc(hidden)] pub keep_rec_has_instances: fn(&PaintState, usize, usize) -> bool,
    #[doc(hidden)] pub keep_retained_bytes: fn(&PaintState) -> usize,
    #[doc(hidden)] pub snap_rigid: fn(&mut PaintState, NodeId),
    #[doc(hidden)] pub snap_rigid_x: fn(&mut PaintState, NodeId),
    #[doc(hidden)] pub snap_rigid_y: fn(&mut PaintState, NodeId),
    #[doc(hidden)] pub settle_rigid: fn(&mut PaintState, NodeId),
    #[doc(hidden)] pub idle_fast_base_eligible: fn(&PaintState, bool) -> bool,
    #[doc(hidden)] pub clear_last_idle_quiet_skip_and_has_stamp: fn(&mut PaintState) -> bool,
    #[doc(hidden)] pub idle_fast_snapshot: fn(&PaintState) -> IdleFastSnapshot,
    #[doc(hidden)] pub idle_stamp: fn(&PaintState) -> Option<IdlePaintStamp>,
    #[doc(hidden)] pub set_idle_stamp: fn(&mut PaintState, Option<IdlePaintStamp>),
    #[doc(hidden)] pub clear_idle_stamp: fn(&mut PaintState),
    #[doc(hidden)] pub frame_quiet: fn(&PaintState) -> bool,
    #[doc(hidden)] pub headless_geom_only: fn(&PaintState) -> bool,
    #[doc(hidden)] pub record_shape_splice_skip: fn(&mut PaintState, IdlePaintStamp, bool),
    #[doc(hidden)] pub refresh_keep_images_and_clear_hold: fn(&mut PaintState, &[(u64, u64)]),
    #[doc(hidden)] pub record_pixels_build_skip: fn(&mut PaintState),
    #[doc(hidden)] pub record_quiet_idle_skip: fn(&mut PaintState),
    #[doc(hidden)] pub bump_paint_and_invalidate_upload_prefix: fn(&mut PaintState),
    #[doc(hidden)] pub record_tooltip_overlay_skip: fn(&mut PaintState, Option<IdlePaintStamp>),
    #[doc(hidden)] pub record_quiet_loop_skip: fn(&mut PaintState, IdlePaintStamp),
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub idle_skip_counts: fn(&PaintState) -> (u64, u64, u64),
}

/// No-op baseline [`PaintSlotHooks`] matching untouched/cold-slot semantics for FRU safety.
#[doc(hidden)]
pub const DEFAULT_PAINT_SLOT_HOOKS: PaintSlotHooks = PaintSlotHooks {
    set_keep_off_once: |_| {},
    on_identity_nodes_gen: |_, _, _| {},
    note_commit_delta: |_, _, _, _, _, _| {},
    clear_same_id_topo: |_| {},
    carry_painted_rev_epoch: |_, _, _, _| None,
    image_resume_pending: |_| false,
    had_any_surface: |_| false,
    invalidate_idle: |_| {},
    invalidate_upload_prefix: |_| {},
    invalidate_keep_and_idle: |_, _| {},
    invalidate_cycles: |_| {},
    remap_pixel_probes: |_, _, _, _| {},
    clear_text_and_gradient_quads: |_| {},
    paint_keep_stats: |_| PaintKeepFastPathSnapshot::default(),
    last_frame_exec_path: |_| FrameExecPath::default(),
    last_frame_paint_passes: |_| 0,
    #[cfg(any(test, feature = "test-helpers"))]
    keep_track_reasons: |_| false,
    begin_frame_telemetry: |_, _| {},
    finish_frame_telemetry: |_, _, _, _, _, _| {},
    set_frame_candidates: |_, _, _, _| {},
    has_node_caches: |_| false,
    invalidate_resident_cache_idle: |_, _| {},
    note_atlas_miss_glyphs: |_, missed_now| missed_now,
    can_reuse_keep_same_frame: |_| true,
    invalidate_idle_and_can_reuse_keep_same_frame: |_| true,
    set_last_build_landed_entrance: |_| {},
    keep_subtree_end_for_gen: |_, _, _, _| None,
    on_animated_images_paused_changed: |_, _| {},
    keep_built_srgb_blend: |_| None,
    keep_rec_has_instances: |_, _, _| false,
    keep_retained_bytes: |_| 0,
    snap_rigid: |_, _| {},
    snap_rigid_x: |_, _| {},
    snap_rigid_y: |_, _| {},
    settle_rigid: |_, _| {},
    idle_fast_base_eligible: |_, _| true,
    clear_last_idle_quiet_skip_and_has_stamp: |_| false,
    idle_fast_snapshot: |_| IdleFastSnapshot {
        headless_step: false,
        headless_geom_only: false,
        has_snapshot_recorder: false,
        frame_quiet: false,
        frame_pixels_candidate: false,
        frame_active_shape_candidate: false,
        idle_stamp: None,
    },
    idle_stamp: |_| None,
    set_idle_stamp: |_, _| {},
    clear_idle_stamp: |_| {},
    frame_quiet: |_| false,
    headless_geom_only: |_| false,
    record_shape_splice_skip: |_, _, _| {},
    refresh_keep_images_and_clear_hold: |_, _| {},
    record_pixels_build_skip: |_| {},
    record_quiet_idle_skip: |_| {},
    bump_paint_and_invalidate_upload_prefix: |_| {},
    record_tooltip_overlay_skip: |_, _| {},
    record_quiet_loop_skip: |_, _| {},
    #[cfg(any(test, feature = "test-helpers"))]
    idle_skip_counts: |_| (0, 0, 0),
};

static PAINT_SLOT_HOOK: OnceLock<PaintSlotHooks> = OnceLock::new();
static PAINT_SLOT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy bootstrap callback for [`PaintSlotHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_slot_ops_bootstrap(boot: fn()) {
    PAINT_SLOT_BOOTSTRAP.set(boot).ok();
}

/// Registers [`PaintSlotHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_slot_ops(hooks: PaintSlotHooks) -> &'static PaintSlotHooks {
    PAINT_SLOT_HOOK.get_or_init(|| hooks)
}

#[inline(always)]
fn slot_ops() -> &'static PaintSlotHooks {
    load_slot(&PAINT_SLOT_HOOK, &PAINT_SLOT_BOOTSTRAP, &DEFAULT_PAINT_SLOT_HOOKS)
}

#[inline] #[doc(hidden)] pub fn set_keep_off_once(ps: &mut PaintState) { if ps.keep.as_slot().is_some() { (slot_ops().set_keep_off_once)(ps); } }
#[inline] #[doc(hidden)] pub fn on_identity_nodes_gen(ps: &mut PaintState, before_gen: u64, after_gen: u64) { if ps.dirty_epochs_clean_gen == Some(before_gen) { ps.dirty_epochs_clean_gen = Some(after_gen); } if ps.keep.as_slot().is_some() { (slot_ops().on_identity_nodes_gen)(ps, before_gen, after_gen); } }
#[inline] #[doc(hidden)] pub fn note_commit_delta(ps: &mut PaintState, prev_gen: u64, cur_gen: u64, slot_cap: usize, delta: &CommitDelta, text_fill_gen: u64) { if ps.keep.as_slot().is_some() { (slot_ops().note_commit_delta)(ps, prev_gen, cur_gen, slot_cap, delta, text_fill_gen); } }
#[inline] #[doc(hidden)] pub fn clear_same_id_topo(ps: &mut PaintState) { ps.dirty_epochs_clean = false; ps.dirty_epochs_clean_gen = None; if ps.keep.as_slot().is_some() { (slot_ops().clear_same_id_topo)(ps); } }
#[inline] #[doc(hidden)] pub fn carry_painted_rev_epoch(ps: &mut PaintState, id: NodeId, old_epoch: u32, new_epoch: u32) -> Option<u64> { if ps.fast.as_slot().is_none() { return None; } (slot_ops().carry_painted_rev_epoch)(ps, id, old_epoch, new_epoch) }
#[inline] #[doc(hidden)] pub fn image_resume_pending(ps: &PaintState) -> bool { ps.fast.as_slot().is_some() && (slot_ops().image_resume_pending)(ps) }
#[inline] #[doc(hidden)] pub fn had_any_surface(ps: &PaintState) -> bool { ps.fast.as_slot().is_some() && (slot_ops().had_any_surface)(ps) }
#[inline] #[doc(hidden)] pub fn invalidate_idle(ps: &mut PaintState) { if ps.fast.as_slot().is_some() { (slot_ops().invalidate_idle)(ps); } }
#[inline] #[doc(hidden)] pub fn invalidate_upload_prefix(ps: &mut PaintState) { if ps.fast.as_slot().is_some() { (slot_ops().invalidate_upload_prefix)(ps); } }
#[inline] #[doc(hidden)] pub fn invalidate_keep_and_idle(ps: &mut PaintState, bump_paint: bool) { if ps.keep.as_slot().is_some() || ps.fast.as_slot().is_some() { (slot_ops().invalidate_keep_and_idle)(ps, bump_paint); } }
#[inline] #[doc(hidden)] pub fn invalidate_cycles(ps: &mut PaintState) { if ps.keep.as_slot().is_some() { (slot_ops().invalidate_cycles)(ps); } }
#[inline] #[doc(hidden)] pub fn remap_pixel_probes(ps: &mut PaintState, tree: &TreeState, table: &[u32], new_len: usize) {
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    if ps.pixel_probes.is_some() { (slot_ops().remap_pixel_probes)(ps, tree, table, new_len); }
    #[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
    let _ = (ps, tree, table, new_len);
}
#[inline] #[doc(hidden)] pub fn clear_text_and_gradient_quads(ps: &mut PaintState) { if ps.text_quads.as_slot().is_some() || ps.gradient_glyphs.as_slot().is_some() { (slot_ops().clear_text_and_gradient_quads)(ps); } }
#[inline] #[doc(hidden)] pub fn paint_keep_stats(ps: &PaintState) -> PaintKeepFastPathSnapshot { if ps.keep.as_slot().is_none() { return PaintKeepFastPathSnapshot::default(); } (slot_ops().paint_keep_stats)(ps) }
#[inline] #[doc(hidden)] pub fn last_frame_exec_path(ps: &PaintState) -> FrameExecPath { if ps.keep.as_slot().is_none() { return FrameExecPath::default(); } (slot_ops().last_frame_exec_path)(ps) }
#[inline] #[doc(hidden)] pub fn last_frame_paint_passes(ps: &PaintState) -> u8 { if ps.keep.as_slot().is_none() { return 0; } (slot_ops().last_frame_paint_passes)(ps) }
#[cfg(any(test, feature = "test-helpers"))]
#[inline] #[doc(hidden)] pub fn keep_track_reasons(ps: &PaintState) -> bool { ps.keep.as_slot().is_some() && (slot_ops().keep_track_reasons)(ps) }
#[inline] #[doc(hidden)] pub fn begin_frame_telemetry(ps: &mut PaintState, track_reasons: bool) { if track_reasons || ps.keep.as_slot().is_some() { (slot_ops().begin_frame_telemetry)(ps, track_reasons); } }
#[inline] #[doc(hidden)] pub fn finish_frame_telemetry(ps: &mut PaintState, committed: bool, retained_spliced: bool, view_committed: bool, paint_hits: u32, paint_misses: u32) { if paint_hits != 0 || paint_misses != 0 || ps.keep.as_slot().is_some() { (slot_ops().finish_frame_telemetry)(ps, committed, retained_spliced, view_committed, paint_hits, paint_misses); } }
#[inline] #[doc(hidden)] pub fn set_frame_candidates(ps: &mut PaintState, quiet: bool, pixels: bool, active_shape: bool) { if quiet || pixels || active_shape || ps.fast.as_slot().is_some() { (slot_ops().set_frame_candidates)(ps, quiet, pixels, active_shape); } }
#[inline] #[doc(hidden)] pub fn has_node_caches(ps: &PaintState) -> bool { ps.node_caches.as_slot().is_some() && (slot_ops().has_node_caches)(ps) }
#[inline] #[doc(hidden)] pub fn invalidate_resident_cache_idle(ps: &mut PaintState, resident_caches: &HashMap<u64, u64>) { if ps.node_caches.as_slot().is_some() { (slot_ops().invalidate_resident_cache_idle)(ps, resident_caches); } }
#[inline] #[doc(hidden)] pub fn note_atlas_miss_glyphs(ps: &mut PaintState, missed_now: bool) -> bool { if !missed_now && ps.fast.as_slot().is_none() { return false; } (slot_ops().note_atlas_miss_glyphs)(ps, missed_now) }
#[inline] #[doc(hidden)] pub fn can_reuse_keep_same_frame(ps: &PaintState) -> bool { ps.fast.as_slot().is_none() || (slot_ops().can_reuse_keep_same_frame)(ps) }
#[inline] #[doc(hidden)] pub fn invalidate_idle_and_can_reuse_keep_same_frame(ps: &mut PaintState) -> bool { if ps.fast.as_slot().is_none() { return true; } (slot_ops().invalidate_idle_and_can_reuse_keep_same_frame)(ps) }
#[inline] #[doc(hidden)] pub fn set_last_build_landed_entrance(ps: &mut PaintState) { (slot_ops().set_last_build_landed_entrance)(ps) }
#[inline] #[doc(hidden)] pub fn keep_subtree_end_for_gen(ps: &PaintState, o: usize, nodes_len: usize, nodes_gen: u64) -> Option<usize> { if ps.keep.as_slot().is_none() { return None; } (slot_ops().keep_subtree_end_for_gen)(ps, o, nodes_len, nodes_gen) }
#[inline] #[doc(hidden)] pub fn on_animated_images_paused_changed(ps: &mut PaintState, paused: bool) { if !paused || ps.fast.as_slot().is_some() || ps.keep.as_slot().is_some() { (slot_ops().on_animated_images_paused_changed)(ps, paused); } }
#[inline] #[doc(hidden)] pub fn keep_built_srgb_blend(ps: &PaintState) -> Option<bool> { if ps.keep.as_slot().is_none() { return None; } (slot_ops().keep_built_srgb_blend)(ps) }
#[inline] #[doc(hidden)] pub fn keep_rec_has_instances(ps: &PaintState, i: usize, nodes_len: usize) -> bool { if ps.keep.as_slot().is_none() { return false; } (slot_ops().keep_rec_has_instances)(ps, i, nodes_len) }
#[inline] #[doc(hidden)] pub fn keep_retained_bytes(ps: &PaintState) -> usize { if ps.keep.as_slot().is_none() { return 0; } (slot_ops().keep_retained_bytes)(ps) }
#[inline] #[doc(hidden)] pub fn snap_rigid(ps: &mut PaintState, id: NodeId) { if ps.pixel_snap.as_slot().is_some() { (slot_ops().snap_rigid)(ps, id); } }
#[inline] #[doc(hidden)] pub fn snap_rigid_x(ps: &mut PaintState, id: NodeId) { if ps.pixel_snap.as_slot().is_some() { (slot_ops().snap_rigid_x)(ps, id); } }
#[inline] #[doc(hidden)] pub fn snap_rigid_y(ps: &mut PaintState, id: NodeId) { if ps.pixel_snap.as_slot().is_some() { (slot_ops().snap_rigid_y)(ps, id); } }
#[inline] #[doc(hidden)] pub fn settle_rigid(ps: &mut PaintState, id: NodeId) { if ps.pixel_snap.as_slot().is_some() { (slot_ops().settle_rigid)(ps, id); } }
#[inline] #[doc(hidden)] pub fn idle_fast_base_eligible(ps: &PaintState, interaction_clean: bool) -> bool { ps.fast.as_slot().is_none() || (slot_ops().idle_fast_base_eligible)(ps, interaction_clean) }
#[inline] #[doc(hidden)] pub fn clear_last_idle_quiet_skip_and_has_stamp(ps: &mut PaintState) -> bool { ps.fast.as_slot().is_some() && (slot_ops().clear_last_idle_quiet_skip_and_has_stamp)(ps) }
#[inline] #[doc(hidden)] pub fn idle_fast_snapshot(ps: &PaintState) -> IdleFastSnapshot { if ps.fast.as_slot().is_none() { return IdleFastSnapshot::default(); } (slot_ops().idle_fast_snapshot)(ps) }
#[inline] #[doc(hidden)] pub fn idle_stamp(ps: &PaintState) -> Option<IdlePaintStamp> { if ps.fast.as_slot().is_none() { return None; } (slot_ops().idle_stamp)(ps) }
#[inline] #[doc(hidden)] pub fn set_idle_stamp(ps: &mut PaintState, stamp: Option<IdlePaintStamp>) { if stamp.is_some() || ps.fast.as_slot().is_some() { (slot_ops().set_idle_stamp)(ps, stamp); } }
#[inline] #[doc(hidden)] pub fn clear_idle_stamp(ps: &mut PaintState) { if ps.fast.as_slot().is_some() { (slot_ops().clear_idle_stamp)(ps); } }
#[inline] #[doc(hidden)] pub fn frame_quiet(ps: &PaintState) -> bool { ps.fast.as_slot().is_some() && (slot_ops().frame_quiet)(ps) }
#[inline] #[doc(hidden)] pub fn headless_geom_only(ps: &PaintState) -> bool { ps.fast.as_slot().is_some() && (slot_ops().headless_geom_only)(ps) }
#[inline] #[doc(hidden)] pub fn record_shape_splice_skip(ps: &mut PaintState, next_stamp: IdlePaintStamp, active_only: bool) { (slot_ops().record_shape_splice_skip)(ps, next_stamp, active_only) }
#[inline] #[doc(hidden)] pub fn refresh_keep_images_and_clear_hold(ps: &mut PaintState, updated: &[(u64, u64)]) { if ps.keep.as_slot().is_some() || ps.fast.as_slot().is_some() { (slot_ops().refresh_keep_images_and_clear_hold)(ps, updated); } }
#[inline] #[doc(hidden)] pub fn record_pixels_build_skip(ps: &mut PaintState) { (slot_ops().record_pixels_build_skip)(ps) }
#[inline] #[doc(hidden)] pub fn record_quiet_idle_skip(ps: &mut PaintState) { (slot_ops().record_quiet_idle_skip)(ps) }
#[inline] #[doc(hidden)] pub fn bump_paint_and_invalidate_upload_prefix(ps: &mut PaintState) { (slot_ops().bump_paint_and_invalidate_upload_prefix)(ps) }
#[inline] #[doc(hidden)] pub fn record_tooltip_overlay_skip(ps: &mut PaintState, next_stamp: Option<IdlePaintStamp>) { (slot_ops().record_tooltip_overlay_skip)(ps, next_stamp) }
#[inline] #[doc(hidden)] pub fn record_quiet_loop_skip(ps: &mut PaintState, next_stamp: IdlePaintStamp) { (slot_ops().record_quiet_loop_skip)(ps, next_stamp) }
#[cfg(any(test, feature = "test-helpers"))]
#[inline] #[doc(hidden)] pub fn idle_skip_counts(ps: &PaintState) -> (u64, u64, u64) { if ps.fast.as_slot().is_none() { return (0, 0, 0); } (slot_ops().idle_skip_counts)(ps) }
