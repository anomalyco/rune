//! Concrete implementations for [`PaintSlotHooks`] registered lazily into `rune-runtime` by
//! [`crate::register_paint_hooks`].

#![forbid(unsafe_code)]

use rune_core::HashMap;

use rune_motion::NodeId;

use crate::frame::stage::{FrameExecPath, PaintKeepFastPathSnapshot};
use crate::runtime::frame::idle_paint::IdlePaintStamp;
use crate::runtime::types::{CommitDelta, TreeState};
use crate::runtime::paint as paint_mod;
use crate::runtime::paint::PaintSlotExt;
use rune_runtime::runtime::paint::state::PaintState;

use rune_runtime::runtime::hooks::paint::{
    DEFAULT_PAINT_SLOT_HOOKS, IdleFastSnapshot, PaintSlotHooks, register_slot_ops,
};

fn set_keep_off_once(ps: &mut PaintState) {
    if let Some(keep) = ps.keep.get_mut() {
        keep.off_once = true;
    }
}

fn on_identity_nodes_gen(ps: &mut PaintState, before_gen: u64, after_gen: u64) {
    if let Some(keep) = ps.keep.get_mut() {
        keep.on_identity_nodes_gen(before_gen, after_gen);
    }
}

fn note_commit_delta(
    ps: &mut PaintState,
    prev_gen: u64,
    cur_gen: u64,
    slot_cap: usize,
    delta: &CommitDelta,
    text_fill_gen: u64,
) {
    if let Some(keep) = ps.keep.get_mut() {
        keep.note_commit_delta(prev_gen, cur_gen, slot_cap, delta, text_fill_gen);
    }
}

fn clear_same_id_topo(ps: &mut PaintState) {
    if let Some(keep) = ps.keep.get_mut() {
        keep.clear_same_id_topo();
    }
}

fn carry_painted_rev_epoch(
    ps: &mut PaintState,
    id: NodeId,
    old_epoch: u32,
    new_epoch: u32,
) -> Option<u64> {
    ps.fast
        .get_mut()
        .and_then(|fast| fast.carry_painted_rev_epoch(id, old_epoch, new_epoch))
}

fn image_resume_pending(ps: &PaintState) -> bool {
    ps.fast.get().is_some_and(|fast| fast.image_resume_pending)
}

fn had_any_surface(ps: &PaintState) -> bool {
    ps.fast.get().is_some_and(|fast| fast.had_any_surface)
}

fn invalidate_idle(ps: &mut PaintState) {
    if let Some(fast) = ps.fast.get_mut() {
        fast.invalidate_idle();
    }
}

fn invalidate_upload_prefix(ps: &mut PaintState) {
    if let Some(fast) = ps.fast.get_mut() {
        fast.upload_prefix.invalidate();
    }
}

fn invalidate_keep_and_idle(ps: &mut PaintState, bump_paint: bool) {
    ps.deferred_width_rows.clear();
    ps.deferred_width_spans.clear();
    if let Some(keep) = ps.keep.get_mut() {
        if bump_paint {
            keep.cycles.bump_paint();
        }
        keep.invalidate();
    }
    if let Some(fast) = ps.fast.get_mut() {
        fast.invalidate_idle();
    }
}

fn invalidate_cycles(ps: &mut PaintState) {
    if let Some(keep) = ps.keep.get_mut() {
        keep.cycles.begin(u64::MAX);
    }
}

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
fn remap_pixel_probes(ps: &mut PaintState, tree: &TreeState, table: &[u32], new_len: usize) {
    use crate::runtime::paint_probe::PaintStateProbeExt as _;
    let Some(probes) = ps.pixel_probes_mut() else { return };
    if probes.is_empty() {
        return;
    }
    if new_len == 0 {
        probes.clear();
        return;
    }
    let mut next = vec![None; new_len];
    for (old, probe) in probes.drain(..).enumerate() {
        if let Some(&raw) = table.get(old)
            && raw != u32::MAX
            && (raw as usize) < new_len
            && tree.is_alive(raw as usize)
        {
            next[raw as usize] = probe;
        }
    }
    *probes = next;
}

#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
fn remap_pixel_probes(_ps: &mut PaintState, _tree: &TreeState, _table: &[u32], _new_len: usize) {}

fn clear_text_and_gradient_quads(ps: &mut PaintState) {
    if let Some(text_quads) = ps.text_quads.get_mut() {
        text_quads.clear();
    }
    if let Some(gradient_glyphs) = ps.gradient_glyphs.get_mut() {
        gradient_glyphs.clear();
    }
}

fn paint_keep_stats(ps: &PaintState) -> PaintKeepFastPathSnapshot {
    ps.keep
        .get()
        .map_or_else(Default::default, |keep| keep.stats)
}

fn last_frame_exec_path(ps: &PaintState) -> FrameExecPath {
    ps.keep
        .get()
        .map_or_else(Default::default, |keep| keep.frame_exec_path)
}

fn last_frame_paint_passes(ps: &PaintState) -> u8 {
    ps.keep.get().map_or(0, |keep| keep.frame_paint_passes)
}

#[cfg(any(test, feature = "test-helpers"))]
fn keep_track_reasons(ps: &PaintState) -> bool {
    ps.keep.get().is_some_and(|keep| keep.track_reasons)
}

fn begin_frame_telemetry(ps: &mut PaintState, track_reasons: bool) {
    if track_reasons {
        ps.keep.or_insert().begin_frame_telemetry(true);
    } else if let Some(keep) = ps.keep.get_mut() {
        keep.begin_frame_telemetry(false);
    }
}

fn finish_frame_telemetry(
    ps: &mut PaintState,
    committed: bool,
    retained_spliced: bool,
    view_committed: bool,
    paint_hits: u32,
    paint_misses: u32,
) {
    let Some(k) = (if paint_hits != 0 || paint_misses != 0 {
        Some(ps.keep.or_insert())
    } else {
        ps.keep.get_mut()
    }) else {
        return;
    };
    let passes = k.frame_paint_passes;
    let hits = u64::from(paint_hits);
    let misses = u64::from(paint_misses);
    let unshifted = if passes == 0 {
        hits
    } else {
        k.frame_unshifted_hits.min(hits)
    };
    let shifted = hits.saturating_sub(unshifted);
    k.stats.hits = k.stats.hits.saturating_add(hits);
    k.stats.unshifted_hits = k.stats.unshifted_hits.saturating_add(unshifted);
    k.stats.shifted_hits = k.stats.shifted_hits.saturating_add(shifted);
    k.stats.misses = k.stats.misses.saturating_add(misses);
    if passes > 0 {
        k.stats.frames_built = k.stats.frames_built.saturating_add(1);
        if k.frame_exec_path == FrameExecPath::Unknown {
            k.frame_exec_path = if retained_spliced && !view_committed {
                FrameExecPath::RetainedSplice
            } else if committed {
                FrameExecPath::Commit
            } else {
                FrameExecPath::PaintKeep
            };
        }
    }
}

fn set_frame_candidates(ps: &mut PaintState, quiet: bool, pixels: bool, active_shape: bool) {
    if quiet || pixels || active_shape {
        let fast = ps.fast.or_insert();
        fast.frame_quiet = quiet;
        fast.frame_pixels_candidate = pixels;
        fast.frame_active_shape_candidate = active_shape;
    } else if let Some(fast) = ps.fast.get_mut() {
        fast.frame_quiet = false;
        fast.frame_pixels_candidate = false;
        fast.frame_active_shape_candidate = false;
    }
}

fn has_node_caches(ps: &PaintState) -> bool {
    ps.node_caches.get().is_some_and(|m| !m.is_empty())
}

fn invalidate_resident_cache_idle(ps: &mut PaintState, resident_caches: &HashMap<u64, u64>) {
    if let Some(m) = ps.node_caches.get_mut() {
        let mut clear = false;
        for (id, c) in m.iter_mut() {
            let is_res = resident_caches.get(&id.0) == Some(&c.signature);
            if c.awaiting_elision && is_res {
                clear = true;
            } else if c.elided && !c.pixels.is_empty() && !is_res {
                c.elided = false;
                clear = true;
            }
        }
        if clear && let Some(fast) = ps.fast.get_mut() {
            fast.clear_idle_stamp();
        }
    }
}

fn note_atlas_miss_glyphs(ps: &mut PaintState, missed_now: bool) -> bool {
    if missed_now {
        let wake = ps.fast.get().is_none_or(|fast| !fast.prev_frame_missed_glyphs);
        ps.fast.or_insert().prev_frame_missed_glyphs = true;
        wake
    } else {
        if let Some(fast) = ps.fast.get_mut() {
            fast.prev_frame_missed_glyphs = false;
        }
        false
    }
}

fn can_reuse_keep_same_frame(ps: &PaintState) -> bool {
    ps.fast
        .get()
        .is_none_or(paint_mod::content::shape_patch::PaintFastState::can_reuse_keep_same_frame)
}

fn invalidate_idle_and_can_reuse_keep_same_frame(ps: &mut PaintState) -> bool {
    ps.fast.get_mut().is_none_or(|fast| {
        fast.invalidate_idle();
        fast.can_reuse_keep_same_frame()
    })
}

fn set_last_build_landed_entrance(ps: &mut PaintState) {
    ps.fast.or_insert().last_build_landed_entrance = true;
}

fn keep_subtree_end_for_gen(
    ps: &PaintState,
    o: usize,
    nodes_len: usize,
    nodes_gen: u64,
) -> Option<usize> {
    ps.keep
        .get()
        .and_then(|keep| keep.subtree_end_for_gen(o, nodes_len, nodes_gen))
}

fn on_animated_images_paused_changed(ps: &mut PaintState, paused: bool) {
    if let Some(fast) = ps.fast.get_mut() {
        fast.invalidate_idle();
    }
    if let Some(keep) = ps.keep.get_mut() {
        keep.off_once = true;
    }
    if paused {
        if let Some(fast) = ps.fast.get_mut() {
            fast.image_resume_pending = false;
        }
    } else {
        ps.fast.or_insert().image_resume_pending = true;
    }
}

fn keep_built_srgb_blend(ps: &PaintState) -> Option<bool> {
    ps.keep.get().and_then(|keep| keep.built_srgb_blend)
}

fn keep_rec_has_instances(ps: &PaintState, i: usize, nodes_len: usize) -> bool {
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    {
        ps.keep
            .get()
            .filter(|keep| keep.key.is_some() && keep.recs.len() == nodes_len)
            .and_then(|keep| keep.recs.get(i))
            .is_some_and(|r| !r.inst_empty())
    }
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    {
        let _ = (ps, i, nodes_len);
        false
    }
}

fn keep_retained_bytes(ps: &PaintState) -> usize {
    ps.keep.get().map_or(0, |keep| {
        std::mem::size_of_val(keep).saturating_add(keep.retained_bytes())
    })
}

fn snap_rigid(ps: &mut PaintState, id: NodeId) {
    if let Some(snap) = ps.pixel_snap.get_mut() {
        snap.snap_rigid(id);
    }
}

fn snap_rigid_x(ps: &mut PaintState, id: NodeId) {
    if let Some(snap) = ps.pixel_snap.get_mut() {
        snap.snap_rigid_x(id);
    }
}

fn snap_rigid_y(ps: &mut PaintState, id: NodeId) {
    if let Some(snap) = ps.pixel_snap.get_mut() {
        snap.snap_rigid_y(id);
    }
}

fn settle_rigid(ps: &mut PaintState, id: NodeId) {
    if let Some(snap) = ps.pixel_snap.get_mut() {
        snap.settle_rigid(id);
    }
}

fn idle_fast_base_eligible(ps: &PaintState, interaction_clean: bool) -> bool {
    ps.fast.get().is_none_or(|fast| {
        !fast.had_unkeepable_image
            && !fast.image_resume_pending
            && (!fast.last_build_interaction || interaction_clean)
    })
}

fn clear_last_idle_quiet_skip_and_has_stamp(ps: &mut PaintState) -> bool {
    ps.fast.get_mut().is_some_and(|fast| {
        fast.last_idle_quiet_skip = false;
        fast.idle_stamp.is_some()
    })
}

fn idle_fast_snapshot(ps: &PaintState) -> IdleFastSnapshot {
    ps.fast
        .get()
        .map_or_else(IdleFastSnapshot::default, |fast| IdleFastSnapshot {
            headless_step: fast.headless_step,
            headless_geom_only: fast.headless_geom_only,
            has_snapshot_recorder: fast.has_snapshot_recorder(),
            frame_quiet: fast.frame_quiet,
            frame_pixels_candidate: fast.frame_pixels_candidate,
            frame_active_shape_candidate: fast.frame_active_shape_candidate,
            idle_stamp: fast.idle_stamp,
        })
}

fn idle_stamp(ps: &PaintState) -> Option<IdlePaintStamp> {
    ps.fast.get().and_then(|fast| fast.idle_stamp)
}

fn set_idle_stamp(ps: &mut PaintState, stamp: Option<IdlePaintStamp>) {
    if let Some(stamp) = stamp {
        ps.fast.or_insert().idle_stamp = Some(stamp);
    } else if let Some(fast) = ps.fast.get_mut() {
        fast.idle_stamp = None;
    }
}

fn clear_idle_stamp(ps: &mut PaintState) {
    if let Some(fast) = ps.fast.get_mut() {
        fast.clear_idle_stamp();
    }
}

fn frame_quiet(ps: &PaintState) -> bool {
    ps.fast.get().is_some_and(|fast| fast.frame_quiet)
}

fn headless_geom_only(ps: &PaintState) -> bool {
    ps.fast.get().is_some_and(|fast| fast.headless_geom_only)
}

#[cfg_attr(not(any(test, feature = "test-helpers")), allow(unused_variables))]
fn record_shape_splice_skip(ps: &mut PaintState, next_stamp: IdlePaintStamp, active_only: bool) {
    ps.fast.or_insert().idle_stamp = Some(next_stamp);
    ps.keep.or_insert().record_shape_splice();
    #[cfg(any(test, feature = "test-helpers"))]
    {
        ps.fast.or_insert().active_shape_splices += u64::from(active_only);
    }
}

fn refresh_keep_images_and_clear_hold(ps: &mut PaintState, updated: &[(u64, u64)]) {
    if let Some(keep) = ps.keep.get_mut() {
        for held in &mut keep.images {
            for &(id, generation) in updated {
                held.refresh_generation(id, generation);
            }
        }
    }
    if let Some(fast) = ps.fast.get_mut() {
        fast.upload_prefix.hold_build_frame = None;
    }
}

fn record_pixels_build_skip(ps: &mut PaintState) {
    ps.keep.or_insert().record_idle_skip();
    #[cfg(any(test, feature = "test-helpers"))]
    {
        ps.fast.or_insert().pixels_build_skips += 1;
    }
}

fn record_quiet_idle_skip(ps: &mut PaintState) {
    ps.keep.or_insert().record_idle_skip();
    ps.fast.or_insert().last_idle_quiet_skip = true;
    #[cfg(any(test, feature = "test-helpers"))]
    {
        ps.fast.or_insert().idle_build_skips += 1;
    }
}

fn bump_paint_and_invalidate_upload_prefix(ps: &mut PaintState) {
    ps.keep.or_insert().cycles.bump_paint();
    if let Some(fast) = ps.fast.get_mut() {
        fast.invalidate_upload_prefix();
    }
}

fn record_tooltip_overlay_skip(ps: &mut PaintState, next_stamp: Option<IdlePaintStamp>) {
    set_idle_stamp(ps, next_stamp);
    ps.keep.or_insert().record_idle_skip();
    #[cfg(any(test, feature = "test-helpers"))]
    {
        ps.fast.or_insert().idle_build_skips += 1;
    }
}

fn record_quiet_loop_skip(ps: &mut PaintState, next_stamp: IdlePaintStamp) {
    ps.fast.or_insert().idle_stamp = Some(next_stamp);
    ps.keep.or_insert().record_idle_skip();
    #[cfg(any(test, feature = "test-helpers"))]
    {
        ps.fast.or_insert().quiet_loop_patches += 1;
    }
}

#[cfg(any(test, feature = "test-helpers"))]
fn idle_skip_counts(ps: &PaintState) -> (u64, u64, u64) {
    ps.fast.get().map_or((0, 0, 0), |fast| {
        (
            fast.idle_build_skips,
            fast.pixels_build_skips,
            fast.active_shape_splices,
        )
    })
}

#[allow(clippy::needless_update)]
static IN_CRATE_SLOT_HOOKS: PaintSlotHooks = PaintSlotHooks {
    set_keep_off_once,
    on_identity_nodes_gen,
    note_commit_delta,
    clear_same_id_topo,
    carry_painted_rev_epoch,
    image_resume_pending,
    had_any_surface,
    invalidate_idle,
    invalidate_upload_prefix,
    invalidate_keep_and_idle,
    invalidate_cycles,
    remap_pixel_probes,
    clear_text_and_gradient_quads,
    paint_keep_stats,
    last_frame_exec_path,
    last_frame_paint_passes,
    #[cfg(any(test, feature = "test-helpers"))]
    keep_track_reasons,
    begin_frame_telemetry,
    finish_frame_telemetry,
    set_frame_candidates,
    has_node_caches,
    invalidate_resident_cache_idle,
    note_atlas_miss_glyphs,
    can_reuse_keep_same_frame,
    invalidate_idle_and_can_reuse_keep_same_frame,
    set_last_build_landed_entrance,
    keep_subtree_end_for_gen,
    on_animated_images_paused_changed,
    keep_built_srgb_blend,
    keep_rec_has_instances,
    keep_retained_bytes,
    snap_rigid,
    snap_rigid_x,
    snap_rigid_y,
    settle_rigid,
    idle_fast_base_eligible,
    clear_last_idle_quiet_skip_and_has_stamp,
    idle_fast_snapshot,
    idle_stamp,
    set_idle_stamp,
    clear_idle_stamp,
    frame_quiet,
    headless_geom_only,
    record_shape_splice_skip,
    refresh_keep_images_and_clear_hold,
    record_pixels_build_skip,
    record_quiet_idle_skip,
    bump_paint_and_invalidate_upload_prefix,
    record_tooltip_overlay_skip,
    record_quiet_loop_skip,
    #[cfg(any(test, feature = "test-helpers"))]
    idle_skip_counts,
    ..DEFAULT_PAINT_SLOT_HOOKS
};

#[cold]
#[inline(never)]
pub(crate) fn install_slot_hooks() {
    register_slot_ops(IN_CRATE_SLOT_HOOKS);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_shape_splice_preserves_built_and_diagnostic_exec_paths() {
        let mut ps = PaintState::new();
        let reset = |ps: &mut PaintState, passes: u8| {
            let k = ps.keep.or_insert();
            k.begin_frame_telemetry(false);
            k.frame_paint_passes = passes;
        };

        // Post-step `repaint_dirty_versioned_shapes()` invokes `record_shape_splice()` after
        // `finish_frame_telemetry()`; it keeps counting while preserving built execution paths.
        reset(&mut ps, 1);
        finish_frame_telemetry(&mut ps, true, true, false, 1, 0);
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::RetainedSplice);
        ps.keep.or_insert().record_shape_splice();
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::RetainedSplice);
        assert_eq!(paint_keep_stats(&ps).shape_spliced_frames, 1);

        for (committed, expected) in [
            (true, FrameExecPath::Commit),
            (false, FrameExecPath::PaintKeep),
        ] {
            reset(&mut ps, 1);
            finish_frame_telemetry(&mut ps, committed, false, committed, 1, 0);
            assert_eq!(last_frame_exec_path(&ps), expected);
            ps.keep.or_insert().record_shape_splice();
            assert_eq!(last_frame_exec_path(&ps), expected);
        }

        // `Unknown` and `IdlePaintSkip` still promote to `ShapeSplice`.
        reset(&mut ps, 0);
        ps.keep.or_insert().record_shape_splice();
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::ShapeSplice);

        reset(&mut ps, 0);
        ps.keep.or_insert().record_idle_skip();
        finish_frame_telemetry(&mut ps, false, true, false, 1, 0);
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::IdlePaintSkip);
        ps.keep.or_insert().record_shape_splice();
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::ShapeSplice);

        // Pre-claimed skip/diagnostic paths stay intact across `finish_frame_telemetry`.
        reset(&mut ps, 1);
        ps.keep.or_insert().record_idle_skip();
        finish_frame_telemetry(&mut ps, false, true, false, 1, 0);
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::IdlePaintSkip);

        reset(&mut ps, 1);
        ps.keep.or_insert().record_retained_retry();
        finish_frame_telemetry(&mut ps, true, true, false, 1, 0);
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::RetainedRetry);
        ps.keep.or_insert().record_shape_splice();
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::RetainedRetry);

        reset(&mut ps, 1);
        ps.keep.or_insert().record_double_build_shape();
        finish_frame_telemetry(&mut ps, true, true, false, 1, 0);
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::DoubleBuildShape);
        ps.keep.or_insert().record_shape_splice();
        assert_eq!(last_frame_exec_path(&ps), FrameExecPath::DoubleBuildShape);

        assert_eq!(paint_keep_stats(&ps).shape_spliced_frames, 7);
    }
}
