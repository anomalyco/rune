//! Post-diff commit finalization for [`RuntimeCore::apply`]: retiring removed nodes, committing
//! flattened/parked memo spans, syncing retained regions, pruning detached tables, and compacting
//! the layout engine.

#![forbid(unsafe_code)]

use super::*;

mod cold;

#[doc(hidden)] pub struct FinalizeApply {
    #[doc(hidden)] pub kind: relayout::CommitKind,
    #[doc(hidden)] pub taffy: LayoutEngine,
    #[doc(hidden)] pub delta: types::CommitDelta,
    #[doc(hidden)] pub undo: types::CommitUndo,
    #[doc(hidden)] pub commit_phase: measurement::LayoutCommitPhase,
    #[doc(hidden)] pub probe_tree: Option<Box<types::TreeState>>,
    #[doc(hidden)] pub titlebar: crate::titlebar::TitlebarSet,
    #[doc(hidden)] pub memo_flattened: Option<Vec<memo_reuse::PendingFlat>>,
    #[doc(hidden)] pub reused_count: usize,
    #[doc(hidden)] pub above_fit_styles: Vec<(usize, CompactStyle)>,
    #[doc(hidden)] pub root_authored_height: Option<Dimension>,
    #[doc(hidden)] pub carried_non_reused: bool,
    #[doc(hidden)] pub retained_rebuilt: u64,
    #[doc(hidden)] pub retained_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
    #[doc(hidden)] pub eager_scroll_culls: Option<Vec<eager_scroll_cull::EagerCullViewport>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub retained_snapshots: Vec<(u64, Vec<String>)>,
    #[doc(hidden)] pub rebound_press: Option<String>,
    #[doc(hidden)] pub scratch: apply_scratch::ApplyScratch,
    #[doc(hidden)] pub summary: scan::TreeScanSummary,
    #[doc(hidden)] pub first: bool,
    #[doc(hidden)] pub instant: bool,
    #[doc(hidden)] pub tracing: bool,
    #[doc(hidden)] pub prev_summary_valid: bool,
    #[doc(hidden)] pub any_gone: bool,
    #[doc(hidden)] pub drew_nothing: Vec<bool>,
    #[doc(hidden)] pub exit_parents: HashSet<NodeId>,
    #[doc(hidden)] pub time_scaled: bool,
    #[doc(hidden)] pub time_scales: Vec<f32>,
    #[doc(hidden)] pub landed: bool,
    #[doc(hidden)] pub flying_idx: flying::FlyingIndex,
}

impl RuntimeCore {
    #[doc(hidden)] pub fn finalize_apply(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &Tx,
        fin: FinalizeApply,
    ) -> bool {
        let FinalizeApply {
            kind, mut taffy, mut delta, mut undo, commit_phase, probe_tree, titlebar,
            memo_flattened, reused_count, above_fit_styles, root_authored_height,
            carried_non_reused, retained_rebuilt, retained_region_reads, eager_scroll_culls,
            #[cfg(debug_assertions)] retained_snapshots,
            rebound_press, mut scratch, mut summary, first, instant, tracing,
            prev_summary_valid, any_gone, mut drew_nothing, mut exit_parents, time_scaled,
            mut time_scales, landed, flying_idx,
        } = fin;

        debug_assert!(probe_tree.is_none(), "finalize_apply called with non-committing probe_tree");
        if let Some(mut pt) = probe_tree {
            pt.clear_keep_cap();
            self.commit.spare_tree = Some(pt);
        }

        scratch.old_finder.reset();
        let mut dropped_staged: Vec<types::NodeSlot> = Vec::new();
        if !self.commit.memo_reuse.park_staging.is_empty() {
            self.drop_exiting_park_staging_cold(&mut taffy, &mut dropped_staged);
        }
        // Capture `prev_nodes_gen` before bumping `nodes_gen`, keeping `topo_gen` synced across the
        // bump so `carry_live_bindings` / `retire_removed_nodes` can traverse the in-place `SlotTopo`.
        let prev_nodes_gen = self.tree.nodes_gen();
        self.tree.nodes_changed();
        let cur_nodes_gen = self.tree.nodes_gen();
        self.tree.on_identity_nodes_gen(prev_nodes_gen, cur_nodes_gen);

        exits::carry_live_bindings(
            &mut self.tree,
            &scratch.old_tree,
            &undo,
            &taffy,
            &mut self.scene,
            tx,
            Some(summary.node_lists.live.as_slice()),
        );
        let same_scale_srgb = !first
            && self.commit.reuse.scale == self.env.scale
            && self.commit.reuse.srgb == Some(self.paint.srgb_blend());
        if same_scale_srgb {
            keep_epoch::preserve_unchanged_epochs(
                &mut self.tree,
                &scratch.old_tree,
                &undo,
                &taffy,
                &delta,
                &scratch.released_layouts,
                &self.text,
            );
        }
        #[cfg(debug_assertions)]
        if kind == relayout::CommitKind::Rebuild && self.commit.watch.meter.wants_noop_check() {
            let unchanged = same_scale_srgb
                && keep_epoch::rebuild_unchanged(
                    &self.tree,
                    &scratch.old_tree,
                    &undo,
                    &taffy,
                    &delta,
                );
            self.commit.watch.meter.rebuild_done(unchanged);
        }
        if kind == relayout::CommitKind::Relayout {
            for s in 0..self.tree.slot_cap() {
                if self.tree.is_present(s) {
                    let n = self.tree.node(s);
                    if n.rebuilt() || n.repainted() {
                        self.tree.node_mut(s).clear_commit_marks();
                    }
                }
            }
        }
        if !self.tree.versioned_shape_nodes.is_empty() {
            self.carry_versioned_shapes_cold(&scratch.old_tree, &undo);
        }
        let layer_order_structurally_same = {
            let old = self.tree.old_tree_view(&scratch.old_tree, &undo);
            self.check_layer_order_unchanged(
                &old,
                &delta,
                scratch.layer_order_guard,
                (prev_summary_valid, any_gone, landed),
            )
        };
        scratch.released_layouts.clear();
        if !undo.removed.is_empty() || !undo.updated_nodes.is_empty() || self.tree.has_exiting() {
            cold::recycle_replaced_inputs_cold(&mut self.tree, &mut undo, &summary.flags.inputs);
        }
        let mut same_id_topo = !first
            && delta.inserted.is_empty()
            && delta.removed.is_empty()
            && delta.topo_changed.is_empty()
            && delta.parked.is_empty()
            && delta.unparked.is_empty()
            && undo.exiting_changed.is_empty()
            && {
                let old = self.tree.old_tree_view(&scratch.old_tree, &undo);
                delta.updated.iter().all(|&s| {
                    self.tree.get_node(s).is_some_and(|n| old.old_node(s).is_some_and(|o| o.id == n.id))
                })
            };

        // 1. Removed nodes stay mounted in `Scene` until their exit transition settles at opacity 0.
        if !delta.removed.is_empty() || !delta.parked.is_empty() || self.tree.has_exiting() {
            let mut park_scene_roots: Vec<u32> = Vec::new();
            if kind == relayout::CommitKind::Rebuild
                && !self.commit.memo_reuse.park_staging.is_empty()
                && !delta.parked.is_empty()
                && !self.scene.is_empty()
            {
                for entry in &self.commit.memo_reuse.park_staging {
                    for &r in &entry.roots {
                        if self.scene.slot_raw(r.0) != rune_motion::SCENE_NONE {
                            park_scene_roots.push(r.0);
                        }
                    }
                }
                if park_scene_roots.len() > 1 {
                    park_scene_roots.sort_unstable();
                    park_scene_roots.dedup();
                }
            }
            self.retire_removed_nodes_cold(
                tx,
                cold::RetireCtx {
                    undo: &mut undo,
                    delta: &mut delta,
                    taffy: &mut taffy,
                    flying_idx: &flying_idx,
                    scratch: &mut scratch,
                    drew_nothing: &drew_nothing,
                    exit_parents: &exit_parents,
                    park_scene_roots: &park_scene_roots,
                    has_sticky_next: summary.flags.has_sticky(),
                    instant,
                    tracing,
                },
            );
            same_id_topo &= delta.removed.is_empty() && delta.topo_changed.is_empty();
        } else {
            self.tree.exit_slots.clear();
            self.tree.exiting_boxes.clear();
        }
        if !self.tree.local_overrides.is_empty() && self.tree.has_exiting() {
            for idx in 0..self.tree.exiting_count() {
                let s = self.tree.exiting_slots_slice()[idx];
                let id = self.tree.node(s).id;
                self.tree.local_overrides.remove(&id);
            }
        }
        drew_nothing.clear();
        scratch.drew_nothing = drew_nothing;
        scratch.culled.clear();

        if time_scaled {
            cold::sync_time_scales_cold(&mut self.motion, &mut self.scene, &self.tree, &mut time_scales);
        }
        exit_parents.clear();
        scratch.time_scales = time_scales;
        scratch.exit_parents = exit_parents;
        if !self.tree.hidden_boxes.is_empty() {
            self.tree.hidden_boxes = Vec::new();
        }

        // Drop any staged parked subtree whose slots were marked `EXITING` by retirement above.
        if !self.commit.memo_reuse.park_staging.is_empty() {
            self.drop_unstaged_park_staging_cold(&mut taffy, &mut dropped_staged);
        }

        // 2. Finalize `LayoutStore` after `mark_slot_exiting` has run for surviving exits.
        match commit_phase {
            measurement::LayoutCommitPhase::Full => taffy.commit_staged_retire(),
            measurement::LayoutCommitPhase::Partial => taffy.finish_partial_commit(),
            measurement::LayoutCommitPhase::None => {}
        }

        // 3. Seal authoritative `SlotTopo` and `NodeIndex`.
        self.tree.mark_topo_synced();
        self.tree.node_index.mark_synced(self.tree.live_len());
        let bumped_reused_epoch = self.tree.node_index.last_solve_bumped_reused_epoch();
        self.tree.node_index.clear_solve_meta();

        let clean_prefix = if same_id_topo || kind == relayout::CommitKind::Retained {
            let cap = self.tree.slot_cap();
            let mut min_mut = cap;
            for &s in delta
                .inserted
                .iter()
                .chain(&delta.updated)
                .chain(&delta.removed)
                .chain(&delta.topo_changed)
                .chain(&delta.parked)
                .chain(&delta.unparked)
            {
                min_mut = min_mut.min(s);
            }
            for &(s, _) in &undo.exiting_changed {
                min_mut = min_mut.min(s);
            }
            if summary.flags.has_non_preorder() {
                if min_mut == cap { cap } else { 0 }
            } else {
                min_mut
            }
        } else {
            0
        };
        self.tree.report_gates.note_commit(
            self.commit.commit_gen,
            cur_nodes_gen,
            same_id_topo,
            kind == relayout::CommitKind::Rebuild,
            kind == relayout::CommitKind::Retained,
            clean_prefix,
        );

        if cfg!(any(target_arch = "wasm32", any(test, feature = "test-helpers"))) || self.a11y_active() {
            let text_epoch_same = self.commit.text_epoch == self.text.text_epoch();
            cold::record_a11y_reused_cold(
                &mut self.commit.a11y_reused,
                cold::A11yReusedCtx {
                    prev_nodes_gen,
                    next_nodes_gen: cur_nodes_gen,
                    tree: &self.tree,
                    taffy: &taffy,
                    delta: &delta,
                    undo: &undo,
                    text_epoch_same,
                    reflow_empty: self.motion.reflow_widths.is_empty(),
                },
                &mut scratch.a11y_box_dirty,
                &mut scratch.a11y_xy_dirty,
            );
        } else {
            self.commit.a11y_reused.clear();
        }

        // 4. Notify paint keep after retirement and `mark_topo_synced()`.
        crate::runtime::hooks::paint::note_commit_delta(
            &mut self.paint,
            prev_nodes_gen,
            cur_nodes_gen,
            self.tree.slot_cap(),
            &delta,
            self.tree.text_fill_gen,
        );
        if !same_id_topo {
            crate::runtime::hooks::paint::clear_same_id_topo(&mut self.paint);
            self.paint.dirty_epochs_clean = false;
            self.paint.dirty_epochs_clean_gen = None;
        } else {
            let base_clean = self.paint.dirty_epochs_clean
                && self.paint.dirty_epochs_clean_gen == Some(prev_nodes_gen)
                && !bumped_reused_epoch
                && undo.inserted.is_empty()
                && undo.exiting_changed.is_empty()
                && summary.virtual_list.is_empty()
                && summary.node_lists.live.is_empty();
            let dirty_clean = base_clean
                && if undo.updated_nodes.len().saturating_mul(delta.updated.len()) <= 1024 {
                    undo.updated_nodes.iter().all(|(s, prev)| {
                        !self.tree.is_alive(*s)
                            || delta.updated.contains(s)
                            || (self.tree.node(*s).epoch == prev.epoch
                                && self.tree.node(*s).flags.epoch_bits() == prev.flags.epoch_bits())
                    })
                } else {
                    let cap = self.tree.slot_cap();
                    if scratch.dirty_anc_gen.len() < cap {
                        scratch.dirty_anc_gen.resize(cap, 0);
                    }
                    scratch.dirty_anc_epoch = scratch.dirty_anc_epoch.wrapping_add(1);
                    if scratch.dirty_anc_epoch == 0 {
                        scratch.dirty_anc_gen.fill(0);
                        scratch.dirty_anc_epoch = 1;
                    }
                    let mark = scratch.dirty_anc_epoch;
                    let g = &mut scratch.dirty_anc_gen[..cap];
                    for &s in &delta.updated {
                        if let Some(cell) = g.get_mut(s) {
                            *cell = mark;
                        }
                    }
                    undo.updated_nodes.iter().all(|(s, prev)| {
                        !self.tree.is_alive(*s)
                            || g.get(*s).copied() == Some(mark)
                            || (self.tree.node(*s).epoch == prev.epoch
                                && self.tree.node(*s).flags.epoch_bits() == prev.flags.epoch_bits())
                    })
                };
            self.paint.dirty_epochs_clean = dirty_clean;
            self.paint.dirty_epochs_clean_gen = dirty_clean.then_some(cur_nodes_gen);
        }

        if !self.motion.reflow_widths.is_empty() || !self.motion.wrap_glides.is_empty() {
            let final_geom = self.tree.geom(&taffy);
            cold::retain_motion_tracks_cold(&mut self.motion, &self.tree, &self.scene, final_geom);
        }

        // 5. Update sticky node index.
        self.scroll.sticky_nodes.update_tree(cur_nodes_gen, &self.tree, &summary.sticky);

        let no_live_nodes = summary.node_lists.live.is_empty();
        // 6. Stamp and restore `prev_summary`.
        summary.mark_valid(
            cur_nodes_gen,
            self.tree.present_count(),
            self.tree.live_len(),
            self.tree.slot_cap(),
            self.tree.storage_ptr(),
        );
        scratch.prev_summary = summary;
        scratch.departing_glides.clear();
        scratch.last_apply_scene_gen = Some(self.scene.presence_gen());

        // 7. Reset `OldTreeScratch` in `O(|undo|)` and restore `apply_scratch`.
        scratch.old_tree.reset(&undo);
        self.commit.apply_scratch = scratch;
        if !dropped_staged.is_empty() {
            for s in dropped_staged.drain(..) {
                self.tree.free_parked_slot(s);
            }
        }

        // 8. Commit memo reuse metadata.
        let had_reused = reused_count > 0;
        let frozen_texts = (!self.edit.selectable.frozen_texts.is_empty())
            .then_some(&self.edit.selectable.frozen_texts);
        let had_pending = memo_flattened.is_some();
        self.commit.memo_reuse.evict_rebuilt_roots(&self.tree, &delta);
        self.commit.memo_reuse.commit_flattened_with_frozen(&self.tree, memo_flattened, frozen_texts);
        #[cfg(any(test, feature = "test-helpers"))]
        if had_pending {
            self.commit.memo_reuse.last_reused_nodes = reused_count;
        }

        // 9. Commit parked subtrees.
        let park_now_s = self.memo_cold_clock();
        self.commit.memo_reuse.commit_parked(kind == relayout::CommitKind::Rebuild, park_now_s, &mut taffy, &mut self.tree, &mut self.scene, &undo.overwritten_parked);

        // 10. Clear per-commit layout write tracking.
        taffy.clear_box_written();

        if retained::retained_region_active()
            && (self.commit.retained.is_active() || kind == relayout::CommitKind::Retained)
        {
            self.commit_retained_regions_cold(
                kind,
                retained_rebuilt,
                retained_region_reads,
                #[cfg(debug_assertions)] retained_snapshots,
            );
        }
        if !matches!(kind, relayout::CommitKind::Relayout) {
            self.sync_effective_view_wall_wake();
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        crate::runtime::host_hooks::ensure_drag_out_portal_probe();
        if self.clock_generation_read() {
            self.host.clock_generation_cached = true;
        }
        self.find_app_root();
        self.commit.commit_gen = self.commit.commit_gen.wrapping_add(1);

        // 11. Install or prune eager scroll cull state.
        match eager_scroll_culls {
            Some(culls) => self.commit.eager_scroll_cull.set(culls),
            None => self.commit.eager_scroll_cull.prune_for_tree(&self.tree),
        }

        // 12. Reinstall `self.commit.layout` and compact when sparse (storing `above_fit_styles`
        // first so `apply_compaction_remap` remaps the newly solved slot indices too).
        self.commit.reuse.above_fit_styles = above_fit_styles;
        self.commit.layout = taffy;
        self.compact_layout_and_tree(crate::runtime::commit::compact::CompactMode::IfSparseAtCommitEnd);

        // 14. Recycle `delta` and `undo` scratch buffers.
        delta.clear();
        self.commit.delta_scratch = delta;
        undo.clear();
        self.commit.undo_scratch = undo;

        // 15. Post-compaction runtime synchronization.
        self.sync_virtual_scroll_owners();
        let live_layout_gen = self.frame.live_layout_gen;
        let summary_valid = self.commit.apply_scratch.prev_summary.matches(
            self.tree.nodes_gen(),
            self.tree.present_count(),
            self.tree.live_len(),
            self.tree.slot_cap(),
            self.tree.storage_ptr(),
        );
        if !summary_valid || !self.commit.apply_scratch.prev_summary.scroll.is_empty() {
            self.sync_scroll_overflows(summary_valid);
        }
        self.commit.memo_reuse.scroll_overflow_gen = Some((self.tree.nodes_gen(), live_layout_gen));
        let any_loop = self.prune_detached_tables_from_summary(true);
        self.commit.recent_virtuals.confirm_applied_drops(&self.commit.virtuals);
        self.sync_unmount_lifecycle_on_commit();
        self.sync_layer_paint_order(landed, layer_order_structurally_same && summary_valid);
        self.refresh_modal_index();
        self.sync_settle_announcements(first);
        self.tree.built = false;
        self.subscribe_live();
        if let Some(path) = rebound_press {
            self.rebind_press_path(&path);
        }
        let mut modal_cb = self.sync_modals(app);
        self.sync_held_drag(app);
        let follows_cb = self.sync_follows(app);
        self.sync_commit_loops(time_scaled, any_loop, tx.commit.lands(), instant);

        #[cfg(debug_assertions)]
        let viewport_resized = !first && self.commit.reuse.window_size != self.cx_window_size();
        // 13. Stamp relayout cache with `present_count()`.
        let relayout_stamp = matches!(kind, relayout::CommitKind::Relayout)
            .then_some((self.commit.commits, self.tree.nodes_gen(), self.tree.present_count()));
        let remapped_above_fit = std::mem::take(&mut self.commit.reuse.above_fit_styles);
        self.commit.reuse.built(
            self.env.scale,
            self.cx_window_size(),
            self.paint.srgb_blend(),
            remapped_above_fit,
            root_authored_height,
            relayout_stamp,
        );
        if (had_reused
            && self.stats.layout_commit_kind != Some("remount_bounded")
            && kind != relayout::CommitKind::Retained)
            || carried_non_reused
            || matches!(kind, relayout::CommitKind::Relayout)
        {
            self.text.touch_kept_layouts();
        }
        self.text.end_commit();
        self.commit.text_epoch = self.text.text_epoch();
        self.commit.memo_reuse.committed_text_epoch = self.commit.text_epoch;
        #[cfg(debug_assertions)]
        if viewport_resized {
            self.warn_resize_overflows();
        }
        self.commit.dirty = false;
        self.commit.relayout = false;
        self.clear_a11y_activation_build();
        self.tree.aspect_snap.clear();
        self.commit.viewport_stepped = false;
        self.commit.clear_settle();
        // After the commit: a new height changes the insets, which the next frame's view reads.
        self.set_titlebar(titlebar);
        if retained::retained_region_active()
            && self.commit.retained.is_active()
            && matches!(
                kind,
                relayout::CommitKind::Rebuild | relayout::CommitKind::Relayout | relayout::CommitKind::Retained
            )
        {
            self.refresh_retained_env_stamp_cold();
        }
        let step_cb = self.sync_focus_step(app);
        if self.kbd.modal_scope.is_some() && self.focused_or_virtual_host_index().is_none() {
            modal_cb |= self.sync_modals(app);
        }
        let space_cb = self.sync_armed_space(app);
        let place_clean_eligible = no_live_nodes
            && self.tree.nodes_gen() == cur_nodes_gen
            && !self.tree.has_exiting()
            && !self.tree.has_above
            && !self.tree.has_secure_nodes
            && !self.tree.has_released_text_layouts
            && self.tree.local_overrides.is_empty()
            && self.tree.hidden_boxes.is_empty()
            && self.commit.layout.boxes_clean_since_apply()
            && self.motion.reflow_widths.is_empty()
            && self.motion.wrap_glides.is_empty()
            && !self.frame.live_size_springs
            && self.frame.live_size_patches.is_empty()
            && self.frame.live_text_reflows.is_empty();
        debug_assert!(!place_clean_eligible || !self.commit.layout.has_any_box_written());
        anchor::layout::incremental::commit_pending_stamp(
            anchor::layout::incremental::CommitStampInput {
                tree: &self.tree,
                memo_reuse_ptr: std::ptr::from_ref(&self.commit.memo_reuse) as usize,
                live_clock_ptr: std::sync::Arc::as_ptr(&self.frame.live_clock) as usize,
                prev_nodes_gen,
                cur_nodes_gen,
                commits: self.commit.commits,
                text_epoch: self.commit.text_epoch,
                scale_bits: self.env.scale.to_bits(),
                defer_flag_gen: self.commit.memo_reuse.defer_flag_gen,
                eager_cull_release_gen: self.commit.eager_scroll_cull.release_gen,
                live_layout_gen: self.frame.live_layout_gen,
                culls: self.commit.eager_scroll_cull.viewports(),
                eligible: place_clean_eligible,
            },
        );
        modal_cb || step_cb || follows_cb || space_cb || self.kbd.focus_request.is_some()
    }

    #[cold] #[inline(never)]
    fn carry_versioned_shapes_cold(
        &mut self,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
    ) {
        let Self { tree, scene, paint, .. } = self;
        let old = tree.old_tree_view(old_scratch, undo);
        scan::carry_versioned_shapes(&tree.versioned_shape_nodes, &old, tree, scene, paint);
    }

    #[inline(never)]
    fn check_layer_order_unchanged(
        &self,
        old: &types::OldTreeView<'_>,
        delta: &types::CommitDelta,
        guard: scan::LayerOrderGuard,
        flags: (bool, bool, bool),
    ) -> bool {
        let (prev_summary_valid, any_gone, landed) = flags;
        let order_gen = self.paint.layer_order_gen();
        let has_flying = !self.motion.flying.is_empty();
        let has_holds = self.scroll.requests.keeps().any(|k| k.hold.is_some());
        let has_exiting = !self.scene.exiting().is_empty();
        scan::layer_order_unchanged(
            old,
            &self.tree,
            delta,
            guard,
            order_gen,
            prev_summary_valid,
            any_gone,
            has_flying,
            landed,
            has_holds,
            has_exiting,
        )
    }

    #[inline(never)]
    fn sync_scroll_overflows(&mut self, summary_valid: bool) {
        if self.scroll.scrolls.is_empty() {
            return;
        }
        if summary_valid {
            let scroll_indices = std::mem::take(&mut self.commit.apply_scratch.prev_summary.scroll);
            for &si in &scroll_indices {
                if self.tree.is_present(si) && {
                    let n = self.tree.node(si);
                    n.scroll_axes.y() && !n.hidden()
                } {
                    let ov = self.scroll_layout_overflow(si);
                    let id = self.tree.node(si).id;
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.prev_layout_overflow = Some(ov);
                    }
                }
            }
            self.commit.apply_scratch.prev_summary.scroll = scroll_indices;
        } else {
            let mut slots: rune_core::SmallVec<usize, 8> = rune_core::SmallVec::with_capacity(self.scroll.scrolls.len());
            for (si, n) in self.tree.iter_present_slot_nodes() {
                if n.scroll_axes.y() && !n.hidden() {
                    slots.push(si);
                }
            }
            for &si in slots.as_slice() {
                let ov = self.scroll_layout_overflow(si);
                let id = self.tree.node(si).id;
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.prev_layout_overflow = Some(ov);
                }
            }
        }
    }

    #[inline(never)]
    fn sync_commit_loops(
        &mut self,
        time_scaled: bool,
        any_loop: bool,
        lands: bool,
        instant: bool,
    ) {
        let mut fallback_matched: Vec<usize> = Vec::new();
        let summary = &self.commit.apply_scratch.prev_summary;
        let matched_or_loop = if summary.matches(
            self.tree.nodes_gen(),
            self.tree.present_count(),
            self.tree.live_len(),
            self.tree.slot_cap(),
            self.tree.storage_ptr(),
        ) {
            summary.matched_or_loop.as_slice()
        } else if any_loop {
            fallback_matched.extend(
                self.tree
                    .iter_present_slot_nodes()
                    .filter_map(|(i, n)| n.looping.is_some().then_some(i)),
            );
            fallback_matched.as_slice()
        } else {
            &[]
        };
        self.motion.sync_loops(
            &self.tree,
            self.tree.geom(&self.commit.layout),
            matched_or_loop,
            &self.scene,
            self.t,
            self.clock,
            self.time_scale,
            time_scaled,
            any_loop,
            lands,
            instant,
            self.reduced_motion,
        );
    }

    fn sync_settle_announcements(&mut self, initial_commit: bool) {
        self.host.announcement.begin_region_settle_pass();
        let summary = &self.commit.apply_scratch.prev_summary;
        let has_any = if summary.matches(
            self.tree.nodes_gen(),
            self.tree.present_count(),
            self.tree.live_len(),
            self.tree.slot_cap(),
            self.tree.storage_ptr(),
        ) {
            let flag = (summary.flags.flag_bits & super::super::prune::flags::F_SETTLE_ANNOUNCE) != 0;
            debug_assert_eq!(
                flag,
                self.tree
                    .iter_present_nodes()
                    .any(|n| n.a11y.more.as_deref().is_some_and(|m| m.settle_announce.is_some())),
            );
            flag
        } else {
            self.tree
                .iter_present_nodes()
                .any(|n| n.a11y.more.as_deref().is_some_and(|m| m.settle_announce.is_some()))
        };
        if has_any {
            self.run_settle_announcements_cold(initial_commit);
        }
        self.host.announcement.prune_settled_regions();
    }
}
