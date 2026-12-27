//! Build entering virtual rows and apply an admitted remount plan in place on `self.tree`.

mod empty;

use super::emit::{EmitCtx, build_indexed_row};
use super::*;

#[cold]
#[inline(never)]
fn collect_pinned_row(
    v: &mut crate::el::virtual_list::VirtualList,
    plan: &ListPlan,
    row: &El,
    i: usize,
    state: crate::states::StatesRef<'_>,
    frozen_texts: Option<&selectable::freeze::FrozenMap>,
) {
    let before = v.selection.pins.texts().len();
    selectable::virtual_selection::collect_row_into_pins_with_state(
        &mut v.selection.pins,
        row,
        &plan.path,
        &v.keys[i],
        i,
        plan.list_group.as_deref(),
        plan.inert,
        plan.selection_off,
        plan.in_secure,
        state,
    );
    if let Some(fm) = frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
        crate::runtime::hooks::apply_frozen_offscreen(
            row, &plan.path, &v.keys[i], plan.freeze_while_selected, plan.in_secure, fm, &mut texts[before..],
        );
    }
}

#[cold]
#[inline(never)]
fn prepare_special_list_row(
    v: &crate::el::virtual_list::VirtualList,
    plan: &ListPlan,
    row_i: usize,
    row: &mut El,
) {
    if let Some(ppos) = plan.pinned_headers.position(row_i) {
        let pinned_top = plan.pinned_tops.as_slice()[ppos];
        let depth = v.sticky_header_depth(row_i);
        crate::el::virtual_rows::prepare_pinned_row(row, depth, Some((pinned_top, v.pad_left, v.pad_right)));
    } else {
        if v.is_grid_full_row(row_i) {
            crate::el::virtual_rows::prepare_grid_full_row(row, v.grid_full_row_width());
        }
        if let Some(depth) = v.sticky_header_depth(row_i) {
            crate::el::virtual_rows::prepare_pinned_row(row, Some(depth), None);
        }
    }
}

#[cold]
#[inline(never)]
fn preserve_above_fit_styles(
    tree: &types::TreeState,
    above_fit_styles: Vec<(usize, CompactStyle)>,
    scroll_idx: usize,
) -> Vec<(usize, CompactStyle)> {
    let mut preserved = Vec::new();
    for (slot, orig_style) in above_fit_styles {
        if tree.is_present(slot) && !tree.contains_descendant(scroll_idx, slot) {
            preserved.push((slot, orig_style));
        }
    }
    preserved
}

impl Measurement<'_> {
    #[cold]
    #[inline(never)]
    fn collect_items_kept_rows(&self, plan: &virtual_items::ItemsPlan, kept_rows: &mut HashSet<u64>) {
        for key in &plan.next_mounted {
            if emit::can_reuse_item(&*self.tree, self.layout, plan, key) {
                kept_rows.insert(crate::memo::virtual_row_tag(&plan.path, key));
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn collect_skipped_kept_rows(&self, skipped: &SkippedVirtuals, kept_rows: &mut HashSet<u64>) {
        for path in &skipped.lists {
            if let Some(v) = self.virtuals.get(path) {
                for key in &v.shown {
                    kept_rows.insert(crate::memo::virtual_row_tag(path, key));
                }
            }
        }
        for path in &skipped.items {
            for key in self.virtual_items.mounted_keys(path) {
                kept_rows.insert(crate::memo::virtual_row_tag(path, key));
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn build_offscreen_list_rows(
        &mut self,
        plan: &ListPlan,
        state: crate::states::StatesRef<'_>,
        enclosing: Option<u64>,
    ) {
        let v = self.virtuals.get_mut(&plan.path).unwrap();
        if let Some(i) = plan.focused {
            let row = build_indexed_row(&plan.rows, state, &plan.path, &v.keys[i], i, enclosing, self.key_diagnostics);
            measure::collect_virtual_inputs(&row, &plan.path, i, plan.inert, plan.in_secure, self.virtual_inputs);
            if let Some(fp) = self.focused {
                let list_node = self.tree.node(plan.old_list_idx);
                let ctx = crate::runtime::input::focus::virtual_focus::CollectVirtualFocusCtx {
                    list_path: &plan.path, row_index: i, focused_path: fp, inert: plan.inert,
                    disabled: list_node.focus.disabled
                        || crate::runtime::input::focus::ancestor_disabled_tree(&*self.tree, plan.old_list_idx),
                    in_secure: plan.in_secure, flow: list_node.flow(),
                };
                measure::collect_virtual_focus(&row, &v.keys[i], &ctx, self.virtual_focus);
            }
            if plan.pinned.contains(&i) {
                collect_pinned_row(v, plan, &row, i, state, self.frozen_texts);
            }
        }
        for &i in &plan.pinned {
            if Some(i) == plan.focused { continue; }
            let row = build_indexed_row(&plan.rows, state, &plan.path, &v.keys[i], i, enclosing, self.key_diagnostics);
            collect_pinned_row(v, plan, &row, i, state, self.frozen_texts);
        }
    }

    #[cold]
    #[inline(never)]
    fn build_items_plan_rows(
        &mut self,
        plan: &mut virtual_items::ItemsPlan,
        retained_blocker: &mut Option<String>,
        nested_virtual: &mut bool,
    ) {
        let enclosing = self.retained.enclosing_id(&plan.path);
        for (pos, key) in plan.next_mounted.iter().enumerate() {
            if !emit::can_reuse_item(&*self.tree, self.layout, plan, key) {
                let p_before = crate::el::portal::portal_gen();
                let t_before = crate::el::portal::overlay_target_gen();
                let mut build_item = || virtual_items::build_item_el(&*plan.source, &plan.path, key, self.key_diagnostics);
                let item = match enclosing {
                    Some(region_id) => crate::memo::in_retained_region(region_id, build_item),
                    None => build_item(),
                };
                if Measurement::may_have_retained_in(&item) {
                    *retained_blocker = Some(plan.path.clone());
                    break;
                }
                if item.flags.has(crate::el::ElFlags::HAS_VIRTUAL)
                    || item.flags.has(crate::el::ElFlags::HAS_PORTAL)
                    || ((crate::el::portal::portal_gen() != p_before
                        || crate::el::portal::overlay_target_gen() != t_before)
                        && crate::el::portal::scan_portal_flags(&item) != (false, false))
                {
                    *nested_virtual = true;
                    break;
                }
                plan.built_items.push((pos, item));
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn remount_uniform_grid_hint(&self, plan: &ListPlan) -> Option<(NodeId, u64, u32)> {
        let v = &self.virtuals[&plan.path];
        let list_node = self.tree.node(plan.old_list_idx);
        if v.has_grid_full_rows()
            || !v.pinned_headers.is_empty()
            || list_node.in_whole_rows()
        {
            return None;
        }
        let mut u_hb: Option<u32> = None;
        for (_, _, row) in &plan.built_rows {
            match measure::virtuals::fixed_uniform_cell_height(row) {
                Some(h) if u_hb.is_none() || u_hb == Some(h.to_bits()) => u_hb = Some(h.to_bits()),
                _ => return None,
            }
        }
        let hb = u_hb?;
        emit::staying_grid_rows_match_uniform(&*self.tree, self.layout, self.prev_geom(self.layout), v, plan, hb)
            .then_some((list_node.id, self.commits, hb))
    }

    #[cold]
    #[inline(never)]
    fn collect_partial_dirty_slots(
        &self,
        plans: &[Plan],
        dirty_slots: &mut Vec<SlotId>,
        staying_slots: &mut HashSet<usize>,
    ) {
        dirty_slots.clear();
        let tree = &*self.tree;
        for plan in plans {
            let container_slot = plan.old_idx();
            debug_assert!(tree.is_present(container_slot));
            let container_taffy = tree.node(container_slot).taffy;
            debug_assert_eq!(container_taffy.0 as usize, container_slot);
            dirty_slots.push(container_taffy);
            staying_slots.clear();
            match plan {
                Plan::List(p) => {
                    let keys = &self.virtuals[&p.path].keys;
                    let mut built_iter = p.built_rows.iter().peekable();
                    for (pos, row_i) in p.mounted_indices().enumerate() {
                        if built_iter.peek().is_some_and(|(bp, _, _)| *bp == pos) {
                            built_iter.next();
                        } else if let Some(&rs) = p.mounted_rows.get(keys[row_i].as_str()) {
                            staying_slots.insert(rs);
                        }
                    }
                }
                Plan::Items(p) => {
                    let mut built_iter = p.built_items.iter().peekable();
                    for (pos, key) in p.next_mounted.iter().enumerate() {
                        if built_iter.peek().is_some_and(|(bp, _)| *bp == pos) {
                            built_iter.next();
                        } else if let Some(&rs) = p.mounted_items.get(key) {
                            staying_slots.insert(rs);
                        }
                    }
                }
            }
            for child_slot in tree.children(container_slot).filter(|&c| tree.is_present(c)) {
                if !staying_slots.contains(&child_slot) {
                    for s in tree.walk_present_from(child_slot) {
                        debug_assert_eq!(tree.node(s).taffy.0 as usize, s);
                        dirty_slots.push(SlotId(s as u32));
                    }
                }
            }
        }
        staying_slots.clear();
    }

    #[cold]
    #[inline(never)]
    fn abort_remount_retry(
        &mut self,
        mut layout: LayoutEngine,
        mut pending: Vec<memo_reuse::PendingFlat>,
        commit_phase: measurement::LayoutCommitPhase,
        boxes_were_clean: bool,
        dirty_boundary: Option<usize>,
    ) -> RemountOutcome {
        match commit_phase {
            measurement::LayoutCommitPhase::Partial => {
                let _ = boxes_were_clean;
                layout.abort_partial_commit();
            }
            measurement::LayoutCommitPhase::None => {
                if boxes_were_clean {
                    layout.restore_and_clear_prev_boxes();
                }
            }
            measurement::LayoutCommitPhase::Full => {
                layout.abort_full_commit();
            }
        }
        self.tree.rollback_undo(&mut self.undo);
        flatten::plain_reuse::restore_deferred_text_undo(
            &mut *self.tree,
            &mut self.memo_reuse.defer_patch_undo,
            &mut layout,
        );
        self.delta.clear();
        measurement::restore_departing_glides(&mut self.tree, self.departing_glides);
        if let Some(b_idx) = dirty_boundary {
            boundary::dirty_boundary_ancestors_to_root(&mut layout, &*self.tree, b_idx);
        }
        pending.clear();
        self.memo_reuse.pending_scratch = pending;
        self.virtual_items.clear_staged();
        self.memo_reuse.remount_clean_scrollport = None;
        *self.layout = layout;
        self.recycle_all_scratch();
        RemountOutcome::Retry
    }

    #[inline(never)]
    fn finish_remount_measured(
        mut self,
        layout: LayoutEngine,
        pending: Vec<memo_reuse::PendingFlat>,
        commit_phase: measurement::LayoutCommitPhase,
        above_fit_styles: Vec<(usize, CompactStyle)>,
        carried_non_reused: bool,
    ) -> RemountOutcome {
        self.recycle_windowed_scratch();
        RemountOutcome::Measured(Measured {
            kind: relayout::CommitKind::Remount,
            layout,
            owns_layout: true,
            rehydrated_layout: false,
            delta: self.delta,
            undo: self.undo,
            commit_phase,
            probe_tree: self.tree.into_owned(),
            memo_reused_count: 0,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults.clone(),
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: Some(self.window_size_read),
            wm_state_read: None,
            window_focused_read: Some(self.window_focused_read),
            primary_pointer_read: None,
            edr_headroom_read: Some(self.edr_headroom_read),
            shader_status_reads: Some(self.shader_status_reads), shader_reads_epoch: self.shader_reads_epoch.get(),
            network_status_read: Some(self.network_status_read), input_source_read: Some(self.input_source_read), shortcuts_inhibit_status_read: Some(self.shortcuts_inhibit_status_read), blur_allowed_read: Some(self.blur_allowed_read), system_screen_reader_read: Some(self.system_screen_reader_read),
            clock_generation_read: Some(self.clock_generation_read), keyboard_inset_read: Some(self.keyboard_inset_read),
            view_wall_wake: Some(self.view_wall_wake),
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(pending),
            selection: Vec::new(),
            above_fit_styles,
            root_authored_height: None,
            carried_non_reused,
            retained_rebuilt: 0,
            retained_region_reads: Vec::new(),
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: None,
            #[cfg(debug_assertions)]
            retained_snapshots: Vec::new(),
        })
    }

    #[doc(hidden)] pub fn apply_remount_plan(
        mut self,
        text: &mut TextSystem,
        boundary_env: RemountBoundaryEnv,
        mut plans: Vec<Plan>,
        skipped: &SkippedVirtuals,
        allow_retry_preserve: bool,
    ) -> RemountOutcome {
        if plans.is_empty() {
            return self.finish_empty_remount(text, &boundary_env);
        }
        let mut apply_scratch = super::take_remount_apply_scratch();
        let super::RemountApplyScratch { kept_rows, dirty_slots, staying_slots, .. } = &mut *apply_scratch;
        for plan in &plans {
            match plan {
                Plan::List(plan) => {
                    let keys = &self.virtuals[&plan.path].keys;
                    for row_i in plan.mounted_indices() {
                        let key = &keys[row_i];
                        if plan.can_reuse_row(&*self.tree, self.layout, key, row_i) {
                            kept_rows.insert(crate::memo::virtual_row_tag(&plan.path, key));
                        }
                    }
                }
                Plan::Items(plan) => self.collect_items_kept_rows(plan, kept_rows),
            }
        }
        if !skipped.lists.is_empty() || !skipped.items.is_empty() {
            self.collect_skipped_kept_rows(skipped, kept_rows);
        }

        let capture_loc = self.panic.enabled() && self.panic.capture_location();
        let emptied = self.panic.enabled().then(|| self.memo.emptied());
        let boundaries = self.enter_boundaries(false);
        let memo = crate::memo::enter_partial(
            std::mem::take(self.memo),
            &*kept_rows,
            self.env,
            self.system_accent,
            self.system_reduced_motion,
            self.system_reduced_transparency,
            self.system_increased_contrast,
            self.languages_gen,
            crate::theme::blends_srgb(),
            self.memo_chrome_bits(),
            self.window_size,
            self.viewport_metrics,
            self.window_focused, self.a11y_active,
            self.caret.clone(),
            self.layout_seen.clone(),
        );
        let view_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::View);
        let app = self.app;
        let state = app.states_ref();
        let mut nested_virtual = false;
        let mut retained_blocker: Option<String> = None;
        let active_plan_idx = std::cell::Cell::new(None::<usize>);
        let mut build_rows = || {
            for (plan_idx, plan) in plans.iter_mut().enumerate() {
                active_plan_idx.set(Some(plan_idx));
                match plan {
                    Plan::List(plan) => {
                        let enclosing = self.retained.enclosing_id(&plan.path);
                        if plan.focused.is_some() || !plan.pinned.is_empty() {
                            self.build_offscreen_list_rows(plan, state, enclosing);
                        }
                        let v = self.virtuals.get_mut(&plan.path).unwrap();
                        let mounted_iter = plan.mounted_indices();
                        for (pos, row_i) in mounted_iter.enumerate() {
                            let key = &v.keys[row_i];
                            if !plan.can_reuse_row(&*self.tree, self.layout, key, row_i) {
                                #[cfg(debug_assertions)]
                                v.check_append_row_key(&plan.path, row_i, self.commits, &plan.rows, state);
                                let p_before = crate::el::portal::portal_gen();
                                let t_before = crate::el::portal::overlay_target_gen();
                                let mut row = build_indexed_row(&plan.rows, state, &plan.path, key, row_i, enclosing, self.key_diagnostics);
                                if Measurement::may_have_retained_in(&row) {
                                    retained_blocker = Some(plan.path.clone());
                                    break;
                                }
                                if row.flags.has(crate::el::ElFlags::HAS_VIRTUAL)
                                    || row.flags.has(crate::el::ElFlags::HAS_PORTAL)
                                    || ((crate::el::portal::portal_gen() != p_before
                                        || crate::el::portal::overlay_target_gen() != t_before)
                                        && crate::el::portal::scan_portal_flags(&row) != (false, false))
                                {
                                    nested_virtual = true;
                                    break;
                                }
                                if !plan.pinned_headers.is_empty() || v.has_grid_full_rows() || v.sticky_header_depth(row_i).is_some() {
                                    prepare_special_list_row(v, plan, row_i, &mut row);
                                }
                                plan.built_rows.push((pos, row_i, row));
                            }
                        }
                    }
                    Plan::Items(plan) => self.build_items_plan_rows(plan, &mut retained_blocker, &mut nested_virtual),
                }
                if nested_virtual || retained_blocker.is_some() {
                    break;
                }
            }
        };
        if let Some(emptied) = emptied {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(capture_loc);
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build_rows)) {
                drop((memo, view_time));
                let el_ctx = active_plan_idx.get().and_then(|idx| plans.get(idx)).map(|p| p.path().to_owned());
                self.note_remount_panic(emptied, el_ctx.as_deref(), payload);
                boundaries.finish(self.panic);
                return self.remount_fallback();
            }
        } else {
            build_rows();
        }
        let (memo, replayed) = memo.finish();
        boundaries.finish(self.panic);
        drop(view_time);
        self.restore_memo(memo);
        if let Some(path) = retained_blocker {
            return self.remount_fallback_blocked(path);
        }
        if replayed.retained_seen {
            let path = plans.first().map(|p| p.path().to_owned()).unwrap_or_default();
            return self.remount_fallback_blocked(path);
        }
        if nested_virtual {
            return self.remount_fallback();
        }
        self.caret_read |= replayed.caret;
        self.window_size_read = self.window_size_read.merge(replayed.window_size);
        self.window_focused_read |= replayed.window_focused;
        if replayed.a11y_active && let Some(r) = &mut self.a11y_view { **r = Some(self.a11y_active); }
        self.edr_headroom_read |= replayed.edr_headroom;
        for hash in replayed.shader_statuses {
            cx::shader_status::note_shader_read(&mut self.shader_status_reads, hash);
        }
        self.network_status_read |= replayed.network_status;
        self.input_source_read |= replayed.input_source;
        self.shortcuts_inhibit_status_read |= replayed.shortcuts_inhibit_status;
        self.blur_allowed_read |= replayed.blur_allowed;
        self.system_screen_reader_read |= replayed.system_screen_reader;
        self.clock_generation_read |= replayed.clock_generation;
        self.keyboard_inset_read |= replayed.keyboard_inset;
        if let Some(replayed_wake) = replayed.wall_wake {
            self.view_wall_wake = Some(match self.view_wall_wake {
                Some(cur) => cur.min(replayed_wake),
                None => replayed_wake,
            });
        }
        for read in replayed.layout {
            layout_read::note_read_at(&mut self.layout_reads, &read.key, read.same, read.at);
        }

        let mut remount_uniform_grid: Option<(NodeId, u64, u32)> = None;
        let single_plan = plans.len() == 1;
        for plan in &mut plans {
            if let Plan::List(plan) = plan {
                let v = self.virtuals.get_mut(&plan.path).unwrap();
                plan.quiet = plan.mounted_indices().map(|i| v.mounts_quietly(i, self.commits)).collect();
                for (pos, row_i, row) in &mut plan.built_rows {
                    v.set_row_no_anchor(*row_i, row.cold.scroll_edges.no_anchor);
                    row.flags.set(crate::el::ElFlags::VIRTUAL_MOUNT, plan.quiet[*pos]);
                }
                let check_grid = single_plan && v.is_grid();
                v.reanchor_if_excluded();
                if check_grid {
                    remount_uniform_grid = self.remount_uniform_grid_hint(plan);
                }
            }
        }

        let slot_cap = self.tree.slot_cap();
        let mut on_spine = std::mem::take(&mut self.memo_reuse.remount_spine);
        on_spine.clear();
        on_spine.resize(slot_cap, false);
        for plan in &plans {
            let idx = plan.old_idx();
            on_spine[idx] = true;
            let mut cur = self.tree.parent_of(idx);
            while let Some(p) = cur {
                if on_spine[p] {
                    break;
                }
                on_spine[p] = true;
                cur = self.tree.parent_of(p);
            }
        }

        text.sync_external_fonts();
        let start_text_epoch = text.text_epoch();
        let (emit_boundary, mut pre_blocker) = match self.admit_pre_emit(
            &plans,
            &on_spine,
            start_text_epoch,
            &boundary_env,
        ) {
            Ok(candidate) => {
                let mut eb = boundary::EmitBoundary::new(candidate);
                eb.scan_exterior(&*self.tree);
                (Some(eb), None)
            }
            Err(blocker) => (None, blocker),
        };

        self.collect_partial_dirty_slots(&plans, dirty_slots, staying_slots);
        self.delta.clear();
        self.undo.clear();
        self.tree.save_commit_scalars(&mut self.undo);

        let scale = self.env.scale;
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        let boxes_were_clean = taffy.boxes_clean_since_apply() && !taffy.has_any_box_written();
        taffy.begin_partial_commit(dirty_slots.iter().copied());
        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();
        let mut path_buf = std::mem::take(&mut self.memo_reuse.path_scratch);
        path_buf.clear();
        let empty_committed = HashMap::default();

        let (mut taffy, pending, mut path_buf, emit_boundary) = {
            let mut emit = EmitCtx {
                tree: &mut *self.tree,
                delta: &mut self.delta,
                undo: &mut self.undo,
                committing: self.committing,
                empty_committed: &empty_committed,
                foreground: self.defaults.foreground,
                frozen_texts: self.frozen_texts,
                scale,
                virtuals: self.virtuals,
                taffy,
                pending,
                path_buf,
                boundary: emit_boundary,
            };
            emit.apply_plans(plans);
            (emit.taffy, emit.pending, emit.path_buf, emit.boundary)
        };

        // Remove unmounted outgoing/rebuilt slots in reverse pre-order (children before parents) so
        // `remove_slot` records valid pre-removal parent `SlotTopo` links for `rollback_undo` and
        // `OldTreeView`.
        for &slot in dirty_slots.iter().rev() {
            let s = slot.0 as usize;
            if !taffy.is_slot_mounted(slot) && self.tree.is_present(s) {
                self.tree.remove_slot(s, &mut self.undo, &mut self.delta);
            }
        }

        on_spine.clear();
        types::reserve_quarter_octave(&mut on_spine, self.tree.slot_cap());
        self.memo_reuse.remount_spine = on_spine;
        path_buf.clear();
        self.memo_reuse.path_scratch = path_buf;

        let commit_phase = measurement::LayoutCommitPhase::Partial;
        let Some(root_slot) = self.tree.root_slot().filter(|&r| self.tree.is_present(r)) else {
            return self.abort_remount_retry(taffy, pending, commit_phase, boxes_were_clean, None);
        };
        let root_id = self.tree.node(root_slot).taffy;
        let mut solved_boundary: Option<(usize, memo_reuse::CleanScrollport)> = None;
        let (layout, above_fit_styles, carried_non_reused) = if let Some(eb) = emit_boundary {
            let scroll_idx = eb.scroll_idx;
            match self.try_solve_remount_boundary(text, &mut taffy, eb, &boundary_env) {
                Ok((b_idx, clean)) => {
                    solved_boundary = Some((b_idx, clean));
                    let preserved = if boundary_env.above_fit_styles.is_empty() {
                        Vec::new()
                    } else {
                        preserve_above_fit_styles(&*self.tree, boundary_env.above_fit_styles, scroll_idx)
                    };
                    (taffy, preserved, false)
                }
                Err((blocker, b_idx_opt)) => {
                    pre_blocker = Some(blocker);
                    let dirty_text = text.text_epoch() != start_text_epoch;
                    self.solve_remount_full_fallback(text, taffy, empty::FullSolveFallback {
                        root_id,
                        above_fit_styles: &boundary_env.above_fit_styles,
                        dirty_boundary: b_idx_opt,
                        dirty_text,
                    })
                }
            }
        } else {
            self.solve_remount_full_fallback(text, taffy, empty::FullSolveFallback {
                root_id,
                above_fit_styles: &boundary_env.above_fit_styles,
                dirty_boundary: None,
                dirty_text: false,
            })
        };
        measure::virtuals::set_uniform_grid_cell_h(remount_uniform_grid);
        if self.measure_virtuals(&layout, false, None) {
            let dirty_boundary = solved_boundary.as_ref().and_then(|(b, _)| (!allow_retry_preserve).then_some(*b));
            return self.abort_remount_retry(layout, pending, commit_phase, boxes_were_clean, dirty_boundary);
        }
        if self.committing {
            if let Some((_, clean)) = solved_boundary {
                self.memo_reuse.remount_clean_scrollport =
                    (clean.scroll_id != NodeId(0)).then_some(clean);
                self.stats.bounded_remounts += 1;
                self.stats.layout_commit_kind = Some("remount_bounded");
            } else {
                self.memo_reuse.remount_clean_scrollport = None;
                if let Some(blocker) = pre_blocker {
                    blocker.record(self.stats);
                }
                self.stats.layout_commit_kind = Some("remount_full");
            }
        }
        // Defer `taffy.finish_partial_commit()` to `finalize_apply` (after `mark_slot_exiting`) so
        // `discard_measured` can still roll back byte-for-byte via `abort_partial_commit()`.
        self.finish_remount_measured(layout, pending, commit_phase, above_fit_styles, carried_non_reused)
    }
}
