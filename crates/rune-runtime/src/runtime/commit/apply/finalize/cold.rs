//! Outlined cold branches for [`RuntimeCore::finalize_apply`].
//!
//! Keeps staged park-slot pruning, accessibility reuse recording, removed-node retirement,
//! retained-region commit bookkeeping, settle-announcement dispatch, and replaced-input pool
//! recycling out of line so steady-state `finalize_apply` frames stay compact.

#![forbid(unsafe_code)]

use super::*;

pub(super) struct A11yReusedCtx<'a> {
    pub(super) prev_nodes_gen: u64, pub(super) next_nodes_gen: u64,
    pub(super) old_nodes: &'a [Node], pub(super) old_present_len: usize,
    pub(super) nodes: &'a [Node], pub(super) present_len: usize,
    pub(super) memo_reused: &'a [memo_reuse::ReusedSpan], pub(super) taffy: &'a LayoutEngine,
    pub(super) old_geom: types::NodeGeom<'a>, pub(super) new_geom: types::NodeGeom<'a>,
    pub(super) text_epoch_same: bool, pub(super) reflow_empty: bool,
    pub(super) exterior_box_clean: bool, pub(super) in_place: Option<retained::InPlaceApplyInfo>,
}

pub(super) struct RetireCtx<'a> {
    pub(super) nodes: &'a mut Vec<Node>, pub(super) old_nodes: Vec<Node>,
    pub(super) next_origins: &'a mut Vec<[f32; 2]>, pub(super) next_overrides: &'a HashMap<NodeId, MRect>,
    pub(super) taffy: &'a LayoutEngine, pub(super) flying_idx: &'a flying::FlyingIndex,
    pub(super) scratch: &'a mut apply_scratch::ApplyScratch,
    pub(super) drew_nothing: &'a [bool], pub(super) exit_parents: &'a HashSet<NodeId>,
    pub(super) old_present_len: usize, pub(super) present_len: usize,
    pub(super) has_sticky_next: bool, pub(super) instant: bool, pub(super) tracing: bool,
}

pub(super) struct RecycleInputs<'a> {
    pub(super) old_nodes: &'a mut [Node], pub(super) old_present_len: usize,
    pub(super) nodes: &'a [Node], pub(super) present_len: usize,
    pub(super) node_index: &'a NodeIndex, pub(super) prev_inputs: &'a [usize],
    pub(super) next_inputs: &'a [usize], pub(super) prev_summary_valid: bool,
    pub(super) slice_offset: Option<usize>,
}

#[cold] #[inline(never)]
pub(super) fn record_a11y_reused_cold(tracker: &mut memo_reuse::A11yReusedTracker, ctx: A11yReusedCtx<'_>) {
    if let Some(ip) = ctx.in_place {
        tracker.record_in_place_commit(
            ctx.prev_nodes_gen, ctx.next_nodes_gen, ctx.old_nodes, ip.container_idx, ip.start, ip.end,
            ctx.nodes, ctx.present_len, &ctx.memo_reused[ip.inner_reused_start..ip.inner_reused_end],
            ctx.taffy, ctx.old_geom, ctx.new_geom, ctx.text_epoch_same, ctx.reflow_empty,
            ctx.exterior_box_clean,
        );
    } else {
        tracker.record_commit(
            ctx.prev_nodes_gen, ctx.next_nodes_gen, ctx.old_nodes, ctx.old_present_len,
            ctx.nodes, ctx.present_len, ctx.memo_reused, ctx.taffy, ctx.old_geom, ctx.new_geom,
            ctx.text_epoch_same, ctx.reflow_empty,
        );
    }
}

#[cfg(debug_assertions)]
fn debug_check_retained_flags(present_nodes: &[Node], flags: &crate::memo::retained::RetainedNodeFlags) {
    let mut expected = crate::memo::retained::RetainedNodeFlags::default();
    for n in present_nodes {
        expected.has_non_reusable_global |= n.has_aspect_or_above_fit();
        expected.has_redacted |= n.text().is_some_and(|t| t.redacted);
        if expected.has_non_reusable_global && expected.has_redacted { break; }
    }
    debug_assert_eq!(flags.has_non_reusable_global, expected.has_non_reusable_global);
    debug_assert_eq!(flags.has_redacted, expected.has_redacted);
}

#[cfg(not(debug_assertions))]
#[inline(always)]
fn debug_check_retained_flags(_present_nodes: &[Node], _flags: &crate::memo::retained::RetainedNodeFlags) {}

fn retained_node_flags(present_nodes: &[Node], flag_bits: u64) -> crate::memo::retained::RetainedNodeFlags {
    use crate::runtime::commit::prune::flags::{F_ASPECT_OR_ABOVE_FIT, F_REDACTED_TEXT};
    let flags = crate::memo::retained::RetainedNodeFlags {
        has_non_reusable_global: (flag_bits & F_ASPECT_OR_ABOVE_FIT) != 0,
        has_redacted: (flag_bits & F_REDACTED_TEXT) != 0,
    };
    debug_check_retained_flags(present_nodes, &flags);
    flags
}

impl RuntimeCore {
    /// Drops any staged parked subtree whose outgoing root was already `Exiting` before
    /// `retire_removed_nodes` starts new exit transitions.
    #[cold] #[inline(never)]
    pub(super) fn drop_exiting_park_staging_cold(&mut self, taffy: &mut LayoutEngine) {
        let scene = &self.scene;
        self.commit.memo_reuse.park_staging.retain(|p| {
            let keep = !matches!(scene.phase(p.root_id), Some(PresencePhase::Exiting { .. }));
            if !keep {
                taffy.release_staged_park_slots(p.id_slot_pairs());
            }
            keep
        });
    }

    #[cold] #[inline(never)]
    pub(super) fn retire_removed_nodes_cold(&mut self, tx: &Tx, mut ctx: RetireCtx<'_>) {
        let mut pruned = apply_scratch::take_cleared(&mut ctx.scratch.pruned);
        let has_sticky = self.tree.has_sticky || ctx.has_sticky_next || self.scroll.holding();
        exits::retire_removed_nodes(
            &mut self.tree.node_index, &mut self.tree.exit_slots, &mut self.tree.exiting_boxes,
            &self.tree.root_origins, ctx.next_origins, &self.tree.local_overrides,
            ctx.next_overrides, &self.tree.hidden_boxes, &self.tree.tables,
            &mut self.scene, ctx.taffy, &self.commit.virtuals, ctx.flying_idx, &mut self.text,
            self.env.scale, self.reduced_motion, has_sticky, ctx.nodes, &mut ctx.old_nodes,
            ctx.old_present_len, ctx.present_len, tx, ctx.instant, ctx.drew_nothing,
            ctx.exit_parents, ctx.scratch, &mut self.motion.retreating_shadows,
            &self.pointer.hover_within, &self.pointer.hover_delays,
            self.pointer.link_hover.as_deref().map(|h| h.node_id),
            self.pointer.text_hover.active_node_id(), &mut pruned,
            ctx.tracing.then_some(&mut self.motion.landed),
        );
        if !pruned.is_empty() {
            for old in &pruned { self.hover_pruned(old); }
            pruned.clear();
        }
        ctx.scratch.pruned = pruned;
        self.tree.spare_nodes = ctx.old_nodes;
    }

    #[cold] #[inline(never)]
    pub(super) fn commit_retained_regions_cold(
        &mut self,
        kind: relayout::CommitKind,
        present_len: usize,
        retained_rebuilt: u64,
        retained_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
        #[cfg(debug_assertions)] retained_snapshots: Vec<(u64, Vec<String>)>,
    ) {
        let env_stamp = self.retained_env_stamp();
        let present_nodes = &self.tree.nodes[..present_len];
        let flag_bits = self.commit.apply_scratch.prev_summary.flags.flag_bits;
        let node_flags = || retained_node_flags(present_nodes, flag_bits);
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
    pub(super) fn run_settle_announcements_cold(&mut self, present_len: usize, initial_commit: bool) {
        let view = self.semantic_view();
        let modal_mask = view.active_modal().and_then(|_| crate::runtime::semantic::hooks::modal_mask(view));
        let mut candidates: Vec<(NodeId, Option<(u64, usize)>)> = Vec::new();
        for (i, node) in self.tree.nodes[..present_len].iter().enumerate() {
            let Some(ann) = node.a11y.more.as_deref().and_then(|m| m.settle_announce.as_deref()) else {
                continue;
            };
            let suppressed = !crate::runtime::semantic::hooks::in_tree_visible(view, i)
                || std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent()).any(|k| self.tree.nodes[k].inert())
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
                    if let Some(ann) = self.tree.nodes[i].a11y.more.as_deref().and_then(|m| m.settle_announce.as_deref()) {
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
pub(super) fn sync_time_scales_cold(motion: &mut tracks::MotionState, scene: &mut Scene, nodes: &[Node], time_scales: &mut Vec<f32>) {
    // Exits keep following their present ancestors' scale, so one under a frozen subtree
    // finishes once it resumes.
    motion.sync_time_scales(scene, nodes, time_scales, true);
    motion.set_time_scaled(time_scales.iter().any(|&k| k != 1.0));
}

#[cold] #[inline(never)]
pub(super) fn retain_motion_tracks_cold(
    motion: &mut tracks::MotionState,
    tree: &types::TreeState,
    scene: &Scene,
    final_geom: types::NodeGeom<'_>,
    present_len: usize,
) {
    if !motion.reflow_widths.is_empty() {
        motion.reflow_widths.retain(|&id, last| {
            let Some(&i) = tree.node_index.get(&id).filter(|&&i| i < present_len) else { return false };
            let n = &tree.nodes[i];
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
        motion.wrap_glides.retain(|id, g| {
            scene.store().is_animating(*id, prop::FRAME)
                && tree.node_index.get(id).is_some_and(|&i| i < present_len && g.matches(&tree.nodes[i], final_geom.size(&tree.nodes[i])))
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

/// Recycles retired non-secure `Box<InputSpec>` allocations (carrying pre-allocated `String`
/// capacity) for text fields that stay mounted as plain non-secure inputs, while guaranteeing that
/// secure, inherited-secure, transitioning-to-secure, exiting, and unmounted fields drop normally
/// so `TextEdit::drop` zeroizes their buffers immediately.
#[cold] #[inline(never)]
pub(super) fn recycle_replaced_inputs_cold(ctx: RecycleInputs<'_>) {
    let RecycleInputs {
        old_nodes, old_present_len, nodes, present_len, node_index,
        prev_inputs, next_inputs, prev_summary_valid, slice_offset,
    } = ctx;
    let handle = |old: &mut Node, is_present: bool| {
        if old.is_moved_stub() { return; }
        let Some(old_inp) = old.input.as_deref() else { return };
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
            if !edit_secure { wipe_unmasked_secure_old(old, had_text); }
            return;
        }
        let (mut found_live, mut any_live_secure) = (false, false);
        for &ni in next_inputs {
            let Some(new_node) = nodes.get(ni).filter(|_| ni < present_len) else { continue };
            let Some(new_inp) = new_node.input.as_deref() else { continue };
            if new_inp.edit.model_id() != model_id { continue; }
            found_live = true;
            if new_node.is_secure()
                || new_node.in_secure()
                || new_inp.edit.is_secure()
                || std::iter::successors(new_node.parent(), |&p| nodes[p].parent())
                    .any(|k| nodes[k].is_secure() || nodes[k].in_secure())
            {
                any_live_secure = true;
                break;
            }
        }
        if !found_live || any_live_secure {
            crate::el::InputSpec::evict_model_from_pool(model_id);
            if any_live_secure { wipe_unmasked_secure_old(old, had_text); }
            return;
        }
        if !is_present || !node_index.get(&old.id).is_some_and(|&ni| ni < present_len) { return; }
        if !old.cold.extra().is_some_and(|e| e.cold.strong_count() == 1 && e.cold.rare.strong_count() == 1)
            || !old_inp.is_edit_unique()
        {
            return;
        }
        if let Some(boxed) = old
            .cold
            .get_mut_if_some()
            .and_then(|c| c.rare.get_mut_if_some())
            .and_then(|r| r.input.take())
        {
            crate::el::InputSpec::recycle_box(model_id, boxed);
        }
    };
    if let Some(start) = slice_offset {
        for &oi in prev_inputs {
            if let Some(local) = oi.checked_sub(start)
                && let Some(old) = old_nodes.get_mut(local)
            {
                handle(old, true);
            }
        }
        return;
    }
    for old in &mut old_nodes[old_present_len..] {
        handle(old, false);
    }
    if prev_summary_valid {
        for &oi in prev_inputs {
            if let Some(old) = old_nodes.get_mut(oi).filter(|_| oi < old_present_len) {
                handle(old, true);
            }
        }
    } else {
        for old in &mut old_nodes[..old_present_len] {
            handle(old, true);
        }
    }
}
