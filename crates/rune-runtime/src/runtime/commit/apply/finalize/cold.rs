//! Outlined cold branches for [`RuntimeCore::finalize_apply`].
//!
//! Keeps staged park-slot pruning, accessibility delta recording, removed-node retirement,
//! retained-region commit bookkeeping, settle-announcement dispatch, and replaced-input pool
//! recycling out of line so steady-state `finalize_apply` frames stay compact.

#![forbid(unsafe_code)]

use super::*;

pub(super) struct A11yReusedCtx<'a> {
    pub(super) prev_nodes_gen: u64,
    pub(super) next_nodes_gen: u64,
    pub(super) tree: &'a types::TreeState,
    pub(super) taffy: &'a LayoutEngine,
    pub(super) delta: &'a types::CommitDelta,
    pub(super) undo: &'a types::CommitUndo,
    pub(super) text_epoch_same: bool,
    pub(super) reflow_empty: bool,
}

pub(super) struct RetireCtx<'a> {
    pub(super) undo: &'a mut types::CommitUndo,
    pub(super) delta: &'a mut types::CommitDelta,
    pub(super) taffy: &'a mut LayoutEngine,
    pub(super) flying_idx: &'a flying::FlyingIndex,
    pub(super) scratch: &'a mut apply_scratch::ApplyScratch,
    pub(super) drew_nothing: &'a [bool],
    pub(super) exit_parents: &'a HashSet<NodeId>,
    pub(super) park_scene_roots: &'a [u32],
    pub(super) has_sticky_next: bool,
    pub(super) instant: bool,
    pub(super) tracing: bool,
}

#[cold] #[inline(never)]
pub(super) fn record_a11y_reused_cold(
    tracker: &mut memo_reuse::A11yDeltaTracker,
    ctx: A11yReusedCtx<'_>,
    box_dirty: &mut Vec<types::NodeSlot>,
    xy_dirty: &mut Vec<types::NodeSlot>,
) {
    if !ctx.text_epoch_same || !ctx.reflow_empty || ctx.tree.tables.needs_compact() {
        tracker.clear();
        return;
    }
    let cap = ctx.tree.slot_cap();
    box_dirty.clear();
    for (wi, &raw) in ctx.taffy.box_written_slots().iter().enumerate() {
        let mut word = raw;
        while word != 0 {
            let bit = word.trailing_zeros() as usize;
            word &= word - 1;
            let s = (wi << 6) | bit;
            if s < cap && ctx.tree.is_present(s) {
                box_dirty.push(s);
            }
        }
    }
    xy_dirty.clear();
    for &(s, _) in &ctx.undo.origins {
        if s < cap && ctx.tree.is_present(s) {
            xy_dirty.push(s);
        }
    }
    for &(id, _) in &ctx.undo.overrides {
        if let Some(s) = ctx.tree.slot_of_id(id) && ctx.tree.is_present(s) {
            xy_dirty.push(s);
        }
    }
    tracker.record_commit(
        ctx.prev_nodes_gen,
        ctx.next_nodes_gen,
        cap,
        ctx.delta,
        box_dirty,
        xy_dirty,
    );
    box_dirty.clear();
    xy_dirty.clear();
}

#[cfg(debug_assertions)]
fn debug_check_retained_flags(tree: &types::TreeState, flags: &crate::memo::retained::RetainedNodeFlags) {
    let mut expected = crate::memo::retained::RetainedNodeFlags::default();
    for n in tree.iter_present_nodes() {
        expected.has_non_reusable_global |= n.has_aspect_or_above_fit();
        expected.has_redacted |= n.text().is_some_and(|t| t.redacted);
        if expected.has_non_reusable_global && expected.has_redacted { break; }
    }
    debug_assert_eq!(flags.has_non_reusable_global, expected.has_non_reusable_global);
    debug_assert_eq!(flags.has_redacted, expected.has_redacted);
}

#[cfg(not(debug_assertions))]
#[inline(always)]
fn debug_check_retained_flags(_tree: &types::TreeState, _flags: &crate::memo::retained::RetainedNodeFlags) {}

fn retained_node_flags(tree: &types::TreeState, flag_bits: u64) -> crate::memo::retained::RetainedNodeFlags {
    use crate::runtime::commit::prune::flags::{F_ASPECT_OR_ABOVE_FIT, F_REDACTED_TEXT};
    let flags = crate::memo::retained::RetainedNodeFlags {
        has_non_reusable_global: (flag_bits & F_ASPECT_OR_ABOVE_FIT) != 0,
        has_redacted: (flag_bits & F_REDACTED_TEXT) != 0,
    };
    debug_check_retained_flags(tree, &flags);
    flags
}

impl RuntimeCore {
    /// Drops any staged parked subtree whose outgoing root was already `Exiting` before
    /// `retire_removed_nodes` starts new exit transitions.
    #[cold] #[inline(never)]
    pub(super) fn drop_exiting_park_staging_cold(
        &mut self,
        taffy: &mut LayoutEngine,
        dropped_staged: &mut Vec<types::NodeSlot>,
    ) {
        let scene = &self.scene;
        let tree = &self.tree;
        let slot_buf = self.commit.memo_reuse.parked.slot_buf_mut();
        self.commit.memo_reuse.park_staging.retain(|p| {
            let keep = !matches!(scene.phase(p.root_id), Some(PresencePhase::Exiting { .. }));
            if !keep {
                tree.collect_parked_slots_with_overwritten(
                    &p.roots,
                    p.core.node_count as usize,
                    &[],
                    slot_buf,
                );
                taffy.release_staged_park_slots(slot_buf.iter().copied().filter_map(|slot| {
                    let s = slot.0 as usize;
                    tree.is_parked(s).then(|| (tree.parked_node(s).id.0, slot))
                }));
                dropped_staged.extend(slot_buf.iter().map(|s| s.0 as types::NodeSlot));
            }
            keep
        });
    }

    /// Drops any staged parked subtree whose slots are no longer all `PARKED_STAGED` (for example
    /// after `retire_removed_nodes_cold` calls `mark_slot_exiting` on a newly exiting node).
    #[cold] #[inline(never)]
    pub(super) fn drop_unstaged_park_staging_cold(
        &mut self,
        taffy: &mut LayoutEngine,
        dropped_staged: &mut Vec<types::NodeSlot>,
    ) {
        let tree = &self.tree;
        let scene = &mut self.scene;
        let slot_buf = self.commit.memo_reuse.parked.slot_buf_mut();
        self.commit.memo_reuse.park_staging.retain(|p| {
            let keep = p.all_slots_staged_in(taffy, tree, slot_buf);
            if !keep {
                if scene.has_parked() {
                    for &r in &p.roots {
                        scene.unmount_parked_slot(r.0);
                    }
                }
                tree.collect_parked_slots_with_overwritten(
                    &p.roots,
                    p.core.node_count as usize,
                    &[],
                    slot_buf,
                );
                taffy.release_staged_park_slots(slot_buf.iter().copied().filter_map(|slot| {
                    let s = slot.0 as usize;
                    tree.is_parked(s).then(|| (tree.parked_node(s).id.0, slot))
                }));
                dropped_staged.extend(slot_buf.iter().map(|s| s.0 as types::NodeSlot));
            }
            keep
        });
    }

    #[cold] #[inline(never)]
    pub(super) fn retire_removed_nodes_cold(&mut self, tx: &Tx, ctx: RetireCtx<'_>) {
        let mut pruned = apply_scratch::take_cleared(&mut ctx.scratch.pruned);
        let mut reinsert = Vec::new();
        let has_sticky = self.tree.has_sticky || ctx.has_sticky_next || self.scroll.holding();
        exits::retire_removed_nodes(
            &mut self.tree,
            ctx.undo,
            ctx.delta,
            &mut self.scene,
            ctx.taffy,
            &self.commit.virtuals,
            ctx.flying_idx,
            &mut self.text,
            self.env.scale,
            self.reduced_motion,
            has_sticky,
            tx,
            ctx.instant,
            self.commit.defaults.default_transition,
            ctx.drew_nothing,
            ctx.exit_parents,
            ctx.park_scene_roots,
            ctx.scratch,
            &mut self.motion.retreating_shadows,
            &self.pointer.hover_within,
            &self.pointer.hover_delays,
            self.pointer.link_hover.as_deref().map(|h| h.node_id),
            self.pointer.text_hover.active_node_id(),
            &mut pruned,
            &mut reinsert,
            ctx.tracing.then_some(&mut self.motion.landed),
        );
        if !pruned.is_empty() {
            for old in &pruned { self.hover_pruned(old); }
            pruned.clear();
        }
        ctx.scratch.pruned = pruned;
    }

    #[cold] #[inline(never)]
    pub(super) fn commit_retained_regions_cold(
        &mut self,
        kind: relayout::CommitKind,
        retained_rebuilt: u64,
        retained_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
        #[cfg(debug_assertions)] retained_snapshots: Vec<(u64, Vec<String>)>,
    ) {
        let env_stamp = self.retained_env_stamp();
        let tree = &self.tree;
        let flag_bits = self.commit.apply_scratch.prev_summary.flags.flag_bits;
        let node_flags = || retained_node_flags(tree, flag_bits);
        match kind {
            relayout::CommitKind::Rebuild => {
                self.commit.retained.commit_staged(node_flags, self.frame.live.waker(), env_stamp);
            }
            relayout::CommitKind::Retained => {
                self.commit.retained.stats.splices = self.commit.retained.stats.splices.saturating_add(1);
                self.commit.retained.stats.regions_rebuilt =
                    self.commit.retained.stats.regions_rebuilt.saturating_add(retained_rebuilt);
                self.commit.retained.commit_splice(
                    node_flags, env_stamp, retained_region_reads,
                    #[cfg(debug_assertions)] retained_snapshots,
                );
            }
            relayout::CommitKind::Relayout => self.commit.retained.update_env_stamp(env_stamp),
            relayout::CommitKind::Remount => self.commit.retained.refresh_global_node_flags(node_flags),
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn refresh_retained_env_stamp_cold(&mut self) {
        let env_stamp = self.retained_env_stamp();
        self.commit.retained.update_env_stamp(env_stamp);
    }

    #[cold] #[inline(never)]
    pub(super) fn run_settle_announcements_cold(&mut self, initial_commit: bool) {
        let view = self.semantic_view();
        let modal_mask = view.active_modal().and_then(|_| crate::runtime::semantic::hooks::modal_mask(view));
        let mut candidates: Vec<(NodeId, Option<(u64, usize)>)> = Vec::new();
        for (i, node) in self.tree.walk_present_nodes() {
            let Some(ann) = node.a11y.more.as_deref().and_then(|m| m.settle_announce.as_deref()) else {
                continue;
            };
            let suppressed = !crate::runtime::semantic::hooks::in_tree_visible(view, i)
                || std::iter::successors(Some(i), |&p| self.tree.parent_of(p)).any(|k| self.tree.node(k).inert())
                || (view.active_modal().is_some()
                    && !view.modal_member(i)
                    && !modal_mask.as_ref().is_some_and(|m| m.visible(i)));
            candidates.push((node.id, if suppressed { None } else { Some((ann.attempt, i)) }));
        }
        let a11y_active = self.host.a11y_slot().is_some() || cfg!(target_arch = "wasm32");
        for (id, visible) in candidates {
            match visible {
                None => self.host.announcement.touch_settled_region(id),
                Some((attempt, i)) => {
                    if let Some(ann) = self.tree.get_node(i).and_then(|n| n.a11y.more.as_deref()).and_then(|m| m.settle_announce.as_deref()) {
                        self.host.announcement.note_region_settle(
                            id, attempt, &ann.text, ann.how, initial_commit, a11y_active,
                        );
                    }
                }
            }
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn sync_time_scales_cold(
    motion: &mut tracks::MotionState,
    scene: &mut Scene,
    tree: &types::TreeState,
    time_scales: &mut Vec<f32>,
) {
    // Exits keep following their present ancestors' scale, so one under a frozen subtree
    // finishes once it resumes.
    super::super::cold::sync_time_scales_tree(motion, scene, tree, time_scales, true);
    motion.set_time_scaled(time_scales.iter().any(|&k| k != 1.0));
}

#[cold] #[inline(never)]
pub(super) fn retain_motion_tracks_cold(
    motion: &mut tracks::MotionState,
    tree: &types::TreeState,
    scene: &Scene,
    final_geom: types::NodeGeom<'_>,
) {
    if !motion.reflow_widths.is_empty() {
        motion.reflow_widths.retain(|&id, last| {
            let Some(i) = tree.slot_of_id(id).filter(|&i| tree.is_present(i)) else { return false };
            let n = tree.node(i);
            if !n.text().is_some_and(|t| t.wrap) || !scene.store().is_animating(id, prop::FRAME) {
                return false;
            }
            let live = n.text_spec().is_some_and(|s| s.cold.live.is_some())
                && n.cold.get().is_some_and(|c| c.live_text_seen.is_some());
            *last = tracks::ReflowState { width: final_geom.w(n), live };
            true
        });
    }
    if !motion.wrap_glides.is_empty() {
        motion.wrap_glides.retain(|&id, g| {
            scene.store().is_animating(id, prop::FRAME)
                && tree.slot_of_id(id).is_some_and(|i| tree.is_present(i) && {
                    let n = tree.node(i);
                    g.matches(n, final_geom.size(n))
                })
        });
    }
}

fn wipe_unmasked_secure_old(old: &mut Node, had_text: bool) {
    drop(
        old.cold
            .get_mut_if_some()
            .and_then(|c| c.rare.get_mut_if_some())
            .and_then(|r| r.input.take()),
    );
    if let Some(tn) = old.cold.text_mut() {
        let spec = &mut tn.spec;
        spec.redacted = true;
        spec.set_input_plain_content(false);
        spec.conceal();
        if had_text && spec.content.is_empty() {
            spec.content = crate::el::TextStr::from_static(crate::edit::MULTILINE_SECURE_MASK);
        }
        tn.layout = None;
    }
    old.set_elided(None);
}

#[derive(Clone, Copy)]
enum InputAction {
    None,
    Wipe(bool),
    Recycle,
}

fn classify_replaced_input(
    tree: &types::TreeState,
    next_inputs: &[usize],
    old: &Node,
    is_present: bool,
) -> InputAction {
    let Some(old_inp) = old.input.as_deref() else { return InputAction::None };
    let model_id = old_inp.edit.model_id();
    let had_text = !old_inp.edit.text.is_empty();
    let edit_secure = old_inp.edit.is_secure();
    let node_secure = old.is_secure() || old.in_secure();
    if edit_secure || node_secure {
        crate::el::InputSpec::evict_model_from_pool(model_id);
        // `exits/retire.rs` calls `TextEdit::conceal()`, which is a no-op when
        // `!edit.is_secure()`. Wipe inherited/view-only secure inputs immediately so
        // exiting nodes never retain plaintext, while preserving `edit.is_secure()`
        // snapshots for `retire_removed_nodes` to conceal with their exact mask.
        return if !edit_secure { InputAction::Wipe(had_text) } else { InputAction::None };
    }
    let (mut found_live, mut any_live_secure) = (false, false);
    for &ni in next_inputs {
        if !tree.is_present(ni) { continue; }
        let new_node = tree.node(ni);
        let Some(new_inp) = new_node.input.as_deref() else { continue };
        if new_inp.edit.model_id() != model_id { continue; }
        found_live = true;
        if new_node.is_secure()
            || new_node.in_secure()
            || new_inp.edit.is_secure()
            || std::iter::successors(new_node.parent(), |&p| tree.parent_of(p))
                .any(|k| { let kn = tree.node(k); kn.is_secure() || kn.in_secure() })
        {
            any_live_secure = true;
            break;
        }
    }
    if !found_live || any_live_secure {
        crate::el::InputSpec::evict_model_from_pool(model_id);
        return if any_live_secure { InputAction::Wipe(had_text) } else { InputAction::None };
    }
    if !is_present || !tree.index_of_id(old.id).is_some_and(|ni| tree.is_present(ni)) {
        return InputAction::None;
    }
    if !old.cold.extra().is_some_and(|e| e.cold.strong_count() == 1 && e.cold.rare.strong_count() == 1)
        || !old_inp.is_edit_unique()
    {
        return InputAction::None;
    }
    InputAction::Recycle
}

/// Recycles retired non-secure `Box<InputSpec>` allocations (carrying pre-allocated `String`
/// capacity) for text fields that stay mounted as plain non-secure inputs, while guaranteeing that
/// secure, inherited-secure, transitioning-to-secure, exiting, and unmounted fields drop normally
/// so `TextEdit::drop` zeroizes their buffers immediately.
#[cold] #[inline(never)]
pub(super) fn recycle_replaced_inputs_cold(
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    next_inputs: &[usize],
) {
    let apply_action = |tree: &types::TreeState, old: &mut Node, is_present: bool| {
        if old.input.is_none() { return; }
        match classify_replaced_input(tree, next_inputs, old, is_present) {
            InputAction::None => {}
            InputAction::Wipe(had_text) => wipe_unmasked_secure_old(old, had_text),
            InputAction::Recycle => {
                let model_id = old.input.as_deref().map(|i| i.edit.model_id());
                if let (Some(mid), Some(boxed)) = (
                    model_id,
                    old.cold
                        .get_mut_if_some()
                        .and_then(|c| c.rare.get_mut_if_some())
                        .and_then(|r| r.input.take()),
                ) {
                    crate::el::InputSpec::recycle_box(mid, boxed);
                }
            }
        }
    };
    for (_, old, _, _, was_exiting) in &mut undo.removed {
        apply_action(tree, old, !*was_exiting);
    }
    for (_, old) in &mut undo.updated_nodes {
        let is_present = !old.geom_flags.is_exiting();
        apply_action(tree, old, is_present);
    }
    if tree.has_exiting() {
        for idx in 0..tree.exiting_count() {
            let es = tree.exiting_slots_slice()[idx];
            if !tree.is_exiting(es) || tree.node(es).input.is_none() { continue; }
            if let InputAction::Wipe(had_text) = classify_replaced_input(tree, next_inputs, tree.node(es), false) {
                wipe_unmasked_secure_old(tree.node_mut(es), had_text);
            }
        }
    }
}
