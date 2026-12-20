//! Build entering virtual rows and apply an admitted remount plan to the layout tree.

use super::emit::{EmitCtx, build_indexed_row};
use super::*;

/// Restores authored unclamped styles for previously clamped `anchored_fit` overlays (reindexed
/// through `old_to_new`) before a full-root remount `solve()` so `fit_anchored` re-evaluates them
/// against current anchor positions and re-records `above_fit_styles` for future `Relayout`s.
fn restore_above_fit_for_full_solve(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    old_to_new: &[u32],
    above_fit_styles: &[(usize, CompactStyle)],
) {
    for &(old_idx, ref orig_style) in above_fit_styles {
        let Some(&new_idx_u32) = old_to_new.get(old_idx) else { continue };
        if new_idx_u32 == u32::MAX { continue; }
        let Some(n) = nodes.get(new_idx_u32 as usize) else { continue };
        taffy.set_style_and_mark_ancestors(
            n.taffy,
            orig_style.clone(),
            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
        );
    }
}

const EMPTY_ROLE_IN_SCOPE: u8 = 1 << 0;
const EMPTY_ROLE_ANCESTOR: u8 = 1 << 1;
const EMPTY_ROLE_PORTAL: u8 = 1 << 2;

/// Marks nodes that belong to a protected role during `finish_empty_remount`: any scrollport or
/// virtual container, every interior descendant inside one, every ancestor on their spine to the
/// root, and any portal/overlay node (plus its descendants). Only unmarked nodes are proven
/// exterior and eligible for resting `live_width` / `live_height` admission.
fn empty_remount_protected_roles(nodes: &[Node], roles: &mut Vec<u8>) {
    roles.clear();
    roles.resize(nodes.len(), 0);
    for (i, n) in nodes.iter().enumerate() {
        let is_scope_root = n.scroll.is_some() || n.virtual_list() || n.virtual_items();
        if is_scope_root
            || n.parent()
                .is_some_and(|p| (roles[p] & EMPTY_ROLE_IN_SCOPE) != 0)
        {
            roles[i] |= EMPTY_ROLE_IN_SCOPE;
        }
        if n.has_portal_state()
            || n.parent()
                .is_some_and(|p| (roles[p] & EMPTY_ROLE_PORTAL) != 0)
        {
            roles[i] |= EMPTY_ROLE_PORTAL;
        }
        if is_scope_root {
            let mut cur = n.parent();
            while let Some(p) = cur {
                if (roles[p] & EMPTY_ROLE_ANCESTOR) != 0 {
                    break;
                }
                roles[p] |= EMPTY_ROLE_ANCESTOR;
                cur = nodes[p].parent();
            }
        }
    }
}

impl Measurement<'_> {
    /// Fast path when `had_eligible == true && plans.is_empty()`: every virtual window stayed
    /// unchanged, so carry node geometry verbatim with zero Taffy solve and zero `MultiOrItems`
    /// blocker count (falling back to full-root `solve` without recording `MultiOrItems` if
    /// text/font epoch or secure/inline/aspect invariants require relayout).
    fn finish_empty_remount(
        mut self,
        text: &mut TextSystem,
        boundary_env: &RemountBoundaryEnv,
    ) -> RemountOutcome {
        text.sync_external_fonts();
        let start_text_epoch = text.text_epoch();
        let old_len = self.nodes.len();
        let scale = self.env.scale;
        let scale_bits = scale.to_bits();

        let mut can_skip_solve = old_len > 0
            && start_text_epoch == self.text_epoch
            && !self.content_sizing.fits_any()
            && boundary_env.above_fit_styles.is_empty()
            && self.viewport.0.is_finite()
            && self.viewport.0 > 0.0
            && self.viewport.1.is_finite()
            && self.viewport.1 > 0.0
            && scale.is_finite()
            && scale > 0.0;
        #[cfg(any(test, feature = "test-helpers"))]
        if boundary_env.force_full_solve {
            can_skip_solve = false;
        }

        let mut any_kept = false;
        let mut apply_scratch = super::take_remount_apply_scratch();
        let super::RemountApplyScratch { relayout_text, protected_roles, .. } = &mut *apply_scratch;
        let mut roles_built = false;
        if can_skip_solve {
            for (i, n) in self.nodes.iter().enumerate() {
                if n.is_secure()
                    || boundary::node_has_blocking_pixel_aspect(n, Some(self.layout.style(n.taffy)))
                {
                    can_skip_solve = false;
                    break;
                }
                if boundary::node_has_boundary_hazard(n) {
                    if !roles_built {
                        empty_remount_protected_roles(self.nodes, protected_roles);
                        roles_built = true;
                    }
                    if protected_roles[i] != 0
                        || boundary::node_has_exterior_hazard(
                            n,
                            true,
                            boundary_env.has_active_live_sizes,
                            self.live_clock,
                            self.clock,
                        )
                    {
                        can_skip_solve = false;
                        break;
                    }
                }
                if n.deferred_offscreen() {
                    continue;
                }
                if let Some(spec) = n.text_spec() {
                    if text_layout::needs_inline_placement(spec)
                        || n.text_epoch() != start_text_epoch
                    {
                        can_skip_solve = false;
                        break;
                    }
                    let mid_reflow = self
                        .reflow_widths
                        .filter(|m| !m.is_empty())
                        .and_then(|m| m.get(&n.id))
                        .is_some_and(|r| r.live || r.width != self.prev_geom(self.layout).w(n));
                    if n.input.is_some() || spec.cold.advance_in.is_some() || mid_reflow {
                        if spec.redacted {
                            can_skip_solve = false;
                            break;
                        }
                        relayout_text.push(i);
                    } else {
                        let can_keep = if spec.cold.live.is_some() {
                            n.text_layout().is_some()
                        } else {
                            (n.text_layout().is_some() || n.layout_released())
                                && !spec.redacted
                                && spec.cold.advance_in.is_none()
                                && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
                        };
                        if can_keep {
                            any_kept = true;
                        } else {
                            can_skip_solve = false;
                            break;
                        }
                    }
                }
            }
        }

        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        taffy.begin_commit();
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        types::reserve_quarter_octave(&mut nodes, old_len.max(32));
        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();
        let mut reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
        reused.clear();
        let mut old_to_new = std::mem::take(&mut self.memo_reuse.remount_old_to_new);
        old_to_new.clear();
        old_to_new.resize(old_len, u32::MAX);

        emit::move_slice(
            self.nodes,
            0..old_len,
            &mut nodes,
            &mut old_to_new,
            &mut taffy,
            &mut reused,
            None,
            None,
        );
        taffy.finish_flatten();

        let root_id = nodes[0].taffy;
        let mut skipped_solve = false;
        let (layout, mut nodes, above_fit_styles, carried_non_reused) = if can_skip_solve {
            self.next_overrides.clear(); self.next_origins.clear(); self.next_origins.extend_from_slice(&self.prev_origins[..nodes.len().min(self.prev_origins.len())]); self.next_origins.resize(nodes.len(), [0.0; 2]);
            for (old, n) in self.nodes.iter().zip(nodes.iter_mut()) {
                types::copy_geom_from(&mut self.next_overrides, self.prev_overrides, n, old);
            }
            let mut text_visited = 0usize;
            let mut span_idx = 0usize;
            for &i in relayout_text.iter() {
                if self.layout_remount_text_at(
                    &mut taffy,
                    text,
                    &mut nodes,
                    &reused,
                    &mut span_idx,
                    i,
                    scale,
                    &mut any_kept,
                ) {
                    text_visited += 1;
                }
            }
            if text.text_epoch() == start_text_epoch {
                let _ = any_kept;
                self.stats.layout_nodes = nodes.len();
                if self.committing {
                    self.stats.layout_total_nodes = nodes.len();
                    self.stats.layout_text_visited_nodes = self
                        .stats
                        .layout_text_visited_nodes
                        .saturating_add(text_visited);
                }
                skipped_solve = true;
                (taffy, nodes, Vec::new(), false)
            } else {
                for n in nodes.iter().filter(|n| n.text().is_some()) {
                    taffy.mark_dirty_and_ancestors(
                        n.taffy,
                        std::iter::successors(n.parent(), |&p| nodes[p].parent())
                            .map(|p| nodes[p].taffy),
                    );
                }
                restore_above_fit_for_full_solve(&mut taffy, &nodes, &old_to_new, &boundary_env.above_fit_styles);
                self.solve(text, taffy, root_id, nodes, &reused)
            }
        } else {
            restore_above_fit_for_full_solve(&mut taffy, &nodes, &old_to_new, &boundary_env.above_fit_styles);
            self.solve(text, taffy, root_id, nodes, &reused)
        };
        old_to_new.clear();
        self.memo_reuse.remount_old_to_new = old_to_new;

        if self.measure_virtuals(&nodes, &layout, false, None) {
            memo_reuse::restore_moved_nodes(self.nodes, &mut nodes, types::NodeGeom::prev(&layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), types::NodeGeom::with_overrides(&layout, &self.next_overrides), &reused, self.departing_glides); self.next_origins.clear();
            self.node_index.rebuild(self.nodes.len());
            for (i, n) in self.nodes.iter().enumerate() {
                self.node_index.insert(n.id, i);
            }
            nodes.clear(); *self.spare_nodes = nodes;
            pending.clear(); reused.clear();
            self.memo_reuse.pending_scratch = pending;
            self.memo_reuse.reused_scratch = reused;
            self.virtual_items.clear_staged();
            self.memo_reuse.remount_clean_scrollport = None;
            *self.layout = layout; self.recycle_all_scratch();
            return RemountOutcome::Retry;
        }
        if self.committing {
            self.memo_reuse.remount_clean_scrollport = None;
            if skipped_solve {
                self.stats.layout_commit_kind = Some("remount_empty");
            } else {
                self.stats.layout_commit_kind = Some("remount_full");
            }
        }
        self.recycle_windowed_scratch(); RemountOutcome::Measured(Measured {
            kind: relayout::CommitKind::Remount,
            layout,
            owns_layout: true,
            nodes, root_origins: self.next_origins, local_overrides: self.next_overrides,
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
            network_status_read: Some(self.network_status_read), shortcuts_inhibit_status_read: Some(self.shortcuts_inhibit_status_read), blur_allowed_read: Some(self.blur_allowed_read), system_screen_reader_read: Some(self.system_screen_reader_read),
            clock_generation_read: Some(self.clock_generation_read), keyboard_inset_read: Some(self.keyboard_inset_read),
            view_wall_wake: Some(self.view_wall_wake),
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(pending),
            memo_reused: reused,
            selection: Vec::new(),
            above_fit_styles,
            root_authored_height: None,
            carried_non_reused,
            retained_rebuilt: 0,
            retained_region_reads: Vec::new(),
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: None,
            in_place_retained: None,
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
        let mut apply_scratch = super::take_remount_apply_scratch(); let kept_rows = &mut apply_scratch.kept_rows;
        for plan in &plans {
            match plan {
                Plan::List(plan) => {
                    let keys = &self.virtuals[&plan.path].keys;
                    for row_i in plan.mounted_indices() {
                        let key = &keys[row_i];
                        if plan.can_reuse_row(self.nodes, self.layout, key, row_i) {
                            kept_rows.insert(crate::memo::virtual_row_tag(&plan.path, key));
                        }
                    }
                }
                Plan::Items(plan) => {
                    for key in &plan.next_mounted {
                        if emit::can_reuse_item(self.nodes, self.layout, plan, key) {
                            kept_rows.insert(crate::memo::virtual_row_tag(&plan.path, key));
                        }
                    }
                }
            }
        }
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

        let capture_loc = self.panic.enabled() && self.panic.capture_location();
        let emptied = self.panic.enabled().then(|| self.memo.emptied()); let boundaries = self.enter_boundaries(false);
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
        let state = self.app.states_ref();
        let mut nested_virtual = false;
        let mut retained_blocker: Option<String> = None;
        let active_plan_idx = std::cell::Cell::new(None::<usize>);
        let mut build_rows = || {
            for (plan_idx, plan) in plans.iter_mut().enumerate() {
                active_plan_idx.set(Some(plan_idx));
                match plan {
                    Plan::List(plan) => {
                        let enclosing = self.retained.enclosing_id(&plan.path);
                        let v = self.virtuals.get_mut(&plan.path).unwrap();
                        if let Some(i) = plan.focused {
                            let row = build_indexed_row(&plan.rows, state, &plan.path, &v.keys[i], i, enclosing, self.key_diagnostics);
                            measure::collect_virtual_inputs(&row, &plan.path, i, plan.inert, plan.in_secure, self.virtual_inputs);
                            if let Some(fp) = self.focused {
                                let list_node = &self.nodes[plan.old_list_idx];
                                let ctx = crate::runtime::input::focus::virtual_focus::CollectVirtualFocusCtx {
                                    list_path: &plan.path, row_index: i, focused_path: fp, inert: plan.inert,
                                    disabled: list_node.focus.disabled || crate::runtime::input::focus::ancestor_disabled(self.nodes, plan.old_list_idx),
                                    in_secure: plan.in_secure, flow: list_node.flow(),
                                };
                                measure::collect_virtual_focus(&row, &v.keys[i], &ctx, self.virtual_focus);
                            }
                            if plan.pinned.contains(&i) {
                                let before = v.selection.pins.texts().len();
                                selectable::virtual_selection::collect_row_into_pins_with_state(
                                    &mut v.selection.pins,
                                    &row,
                                    &plan.path,
                                    &v.keys[i],
                                    i,
                                    plan.list_group.as_deref(),
                                    plan.inert,
                                    plan.selection_off, plan.in_secure,
                                    state,
                                );
                                if let Some(fm) = self.frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
                                    crate::runtime::hooks::apply_frozen_offscreen(&row, &plan.path, &v.keys[i], plan.freeze_while_selected, plan.in_secure, fm, &mut texts[before..]);
                                }
                            }
                        }
                        for &i in &plan.pinned {
                            if Some(i) == plan.focused {
                                continue;
                            }
                            let row = build_indexed_row(&plan.rows, state, &plan.path, &v.keys[i], i, enclosing, self.key_diagnostics);
                            let before = v.selection.pins.texts().len();
                            selectable::virtual_selection::collect_row_into_pins_with_state(
                                &mut v.selection.pins,
                                &row,
                                &plan.path,
                                &v.keys[i],
                                i,
                                plan.list_group.as_deref(),
                                plan.inert,
                                plan.selection_off, plan.in_secure,
                                state,
                            );
                            if let Some(fm) = self.frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
                                crate::runtime::hooks::apply_frozen_offscreen(&row, &plan.path, &v.keys[i], plan.freeze_while_selected, plan.in_secure, fm, &mut texts[before..]);
                            }
                        }
                        let mounted_iter = plan.mounted_indices();
                        for (pos, row_i) in mounted_iter.enumerate() {
                            let key = &v.keys[row_i];
                            if !plan.can_reuse_row(self.nodes, self.layout, key, row_i) {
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
                                if let Some(ppos) = plan.pinned_headers.position(row_i) {
                                    let pinned_top = plan.pinned_tops.as_slice()[ppos];
                                    let depth = v.sticky_header_depth(row_i);
                                    crate::el::virtual_rows::prepare_pinned_row(&mut row, depth, Some((pinned_top, v.pad_left, v.pad_right)));
                                } else {
                                    if v.is_grid_full_row(row_i) {
                                        crate::el::virtual_rows::prepare_grid_full_row(&mut row, v.grid_full_row_width());
                                    }
                                    if let Some(depth) = v.sticky_header_depth(row_i) {
                                        crate::el::virtual_rows::prepare_pinned_row(&mut row, Some(depth), None);
                                    }
                                }
                                plan.built_rows.push((pos, row_i, row));
                            }
                        }
                    }
                    Plan::Items(plan) => {
                        let enclosing = self.retained.enclosing_id(&plan.path);
                        for (pos, key) in plan.next_mounted.iter().enumerate() {
                            if !emit::can_reuse_item(self.nodes, self.layout, plan, key) {
                                let p_before = crate::el::portal::portal_gen();
                                let t_before = crate::el::portal::overlay_target_gen();
                                let mut build_item = || virtual_items::build_item_el(&*plan.source, &plan.path, key, self.key_diagnostics);
                                let item = match enclosing {
                                    Some(region_id) => crate::memo::in_retained_region(region_id, build_item),
                                    None => build_item(),
                                };
                                if Measurement::may_have_retained_in(&item) {
                                    retained_blocker = Some(plan.path.clone());
                                    break;
                                }
                                if item.flags.has(crate::el::ElFlags::HAS_VIRTUAL)
                                    || item.flags.has(crate::el::ElFlags::HAS_PORTAL)
                                    || ((crate::el::portal::portal_gen() != p_before
                                        || crate::el::portal::overlay_target_gen() != t_before)
                                        && crate::el::portal::scan_portal_flags(&item) != (false, false))
                                {
                                    nested_virtual = true;
                                    break;
                                }
                                plan.built_items.push((pos, item));
                            }
                        }
                    }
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
                self.note_remount_panic(emptied, el_ctx.as_deref(), payload); boundaries.finish(self.panic);
                return self.remount_fallback(RemountOutcome::Fallback);
            }
        } else { build_rows(); }
        let (memo, replayed) = memo.finish(); boundaries.finish(self.panic);
        drop(view_time);
        self.restore_memo(memo);
        if let Some(path) = retained_blocker {
            return self.remount_fallback(RemountOutcome::FallbackBlocked(path, eligibility::RemountBlocker::ContainsRetained));
        }
        if replayed.retained_seen {
            let path = plans.first().map(|p| p.path().to_owned()).unwrap_or_default();
            return self.remount_fallback(RemountOutcome::FallbackBlocked(path, eligibility::RemountBlocker::ContainsRetained));
        }
        if nested_virtual {
            return self.remount_fallback(RemountOutcome::Fallback);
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
        self.shortcuts_inhibit_status_read |= replayed.shortcuts_inhibit_status; self.blur_allowed_read |= replayed.blur_allowed; self.system_screen_reader_read |= replayed.system_screen_reader;
        self.clock_generation_read |= replayed.clock_generation; self.keyboard_inset_read |= replayed.keyboard_inset;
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
                let mut u_ok = single_plan && v.is_grid() && !v.has_grid_full_rows() && v.pinned_headers.is_empty() && !self.nodes[plan.old_list_idx].in_whole_rows();
                let mut u_hb: Option<u32> = None;
                for (pos, row_i, row) in &mut plan.built_rows {
                    v.set_row_no_anchor(*row_i, row.cold.scroll_edges.no_anchor);
                    row.flags.set(crate::el::ElFlags::VIRTUAL_MOUNT, plan.quiet[*pos]);
                    if u_ok {
                        match measure::virtuals::fixed_uniform_cell_height(row) {
                            Some(h) if u_hb.is_none() || u_hb == Some(h.to_bits()) => u_hb = Some(h.to_bits()),
                            _ => u_ok = false,
                        }
                    }
                }
                if u_ok && let Some(hb) = u_hb && emit::staying_grid_rows_match_uniform(self.nodes, self.layout, types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), v, plan, hb) {
                    remount_uniform_grid = Some((self.nodes[plan.old_list_idx].id, self.commits, hb));
                }
                v.reanchor_if_excluded();
            }
        }

        let old_len = self.nodes.len();
        let mut on_spine = std::mem::take(&mut self.memo_reuse.remount_spine);
        on_spine.clear();
        on_spine.resize(old_len, false);
        for plan in &plans {
            let idx = plan.old_idx();
            on_spine[idx] = true;
            let mut cur = self.nodes[idx].parent();
            while let Some(p) = cur {
                if on_spine[p] {
                    break;
                }
                on_spine[p] = true;
                cur = self.nodes[p].parent();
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
            Ok(candidate) => (Some(boundary::EmitBoundary::new(candidate)), None),
            Err(blocker) => (None, blocker),
        };

        let scale = self.env.scale;
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        taffy.begin_commit();
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        types::reserve_quarter_octave(&mut nodes, old_len.max(32));
        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();
        let mut reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
        reused.clear();
        let mut path_buf = std::mem::take(&mut self.memo_reuse.path_scratch);
        path_buf.clear();
        let mut old_to_new = std::mem::take(&mut self.memo_reuse.remount_old_to_new);
        old_to_new.clear();
        old_to_new.resize(old_len, u32::MAX);
        let empty_committed = HashMap::default();

        let mut emit = EmitCtx {
            old_nodes: self.nodes,
            node_index: self.node_index,
            committing: self.committing,
            empty_committed: &empty_committed,
            path_ids: self.path_ids,
            next_id: self.next_id,
            tables: self.tables,
            prev_overrides: Some(self.prev_overrides), hidden_boxes: self.hidden_boxes,
            foreground: self.defaults.foreground,
            frozen_texts: self.frozen_texts,
            scale,
            virtuals: self.virtuals,
            on_spine: &on_spine,
            plans: plans.into_iter().map(|p| (p.old_idx(), Some(p))).collect(),
            plan_cursor: 0,
            taffy,
            nodes,
            pending,
            reused,
            path_buf,
            old_to_new,
            boundary: emit_boundary,
        };
        emit.emit_range(0..old_len, None);
        let EmitCtx {
            mut taffy,
            mut nodes,
            mut pending,
            mut reused,
            mut path_buf,
            mut old_to_new,
            boundary: emit_boundary,
            ..
        } = emit;

        on_spine.clear();
        types::reserve_quarter_octave(&mut on_spine, nodes.len());
        self.memo_reuse.remount_spine = on_spine;
        path_buf.clear();
        self.memo_reuse.path_scratch = path_buf;
        taffy.finish_flatten();
        let root_id = nodes[0].taffy;
        let mut solved_boundary: Option<(usize, memo_reuse::CleanScrollport)> = None;
        let (mut layout, mut nodes, above_fit_styles, carried_non_reused) = if let Some(eb) = emit_boundary {
            let (old_scroll_idx, old_scroll_end) = (eb.old_scroll_idx, eb.old_scroll_end);
            match self.try_solve_remount_boundary(
                text,
                &mut taffy,
                &mut nodes,
                &reused,
                eb,
                &boundary_env,
            ) {
                Ok((b_idx, clean)) => {
                    solved_boundary = Some((b_idx, clean));
                    let mut preserved_above_fit = Vec::new();
                    for (old_idx, orig_style) in boundary_env.above_fit_styles {
                        if !(old_scroll_idx..old_scroll_end).contains(&old_idx)
                            && let Some(&new_idx_u32) = old_to_new.get(old_idx)
                            && new_idx_u32 != u32::MAX
                        {
                            let new_idx = new_idx_u32 as usize;
                            if new_idx < nodes.len() {
                                preserved_above_fit.push((new_idx, orig_style));
                            }
                        }
                    }
                    (taffy, nodes, preserved_above_fit, false)
                }
                Err((blocker, b_idx_opt)) => {
                    pre_blocker = Some(blocker);
                    if let Some(b_idx) = b_idx_opt {
                        boundary::dirty_boundary_ancestors_to_root(&mut taffy, &nodes, b_idx);
                    }
                    if text.text_epoch() != start_text_epoch {
                        for n in nodes.iter().filter(|n| n.text().is_some()) {
                            taffy.mark_dirty_and_ancestors(
                                n.taffy,
                                std::iter::successors(n.parent(), |&p| nodes[p].parent())
                                    .map(|p| nodes[p].taffy),
                            );
                        }
                    }
                    restore_above_fit_for_full_solve(&mut taffy, &nodes, &old_to_new, &boundary_env.above_fit_styles);
                    self.solve(text, taffy, root_id, nodes, &reused)
                }
            }
        } else {
            restore_above_fit_for_full_solve(&mut taffy, &nodes, &old_to_new, &boundary_env.above_fit_styles);
            self.solve(text, taffy, root_id, nodes, &reused)
        };
        old_to_new.clear();
        types::reserve_quarter_octave(&mut old_to_new, nodes.len());
        self.memo_reuse.remount_old_to_new = old_to_new;
        measure::virtuals::set_uniform_grid_cell_h(remount_uniform_grid);
        if self.measure_virtuals(&nodes, &layout, false, None) {
            if !allow_retry_preserve
                && let Some((b_idx, _)) = solved_boundary
            {
                boundary::dirty_boundary_ancestors_to_root(&mut layout, &nodes, b_idx);
            }
            memo_reuse::restore_moved_nodes(self.nodes, &mut nodes, types::NodeGeom::prev(&layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), types::NodeGeom::with_overrides(&layout, &self.next_overrides), &reused, self.departing_glides); self.next_origins.clear();
            self.node_index.rebuild(self.nodes.len());
            for (i, n) in self.nodes.iter().enumerate() {
                self.node_index.insert(n.id, i);
            }
            nodes.clear(); *self.spare_nodes = nodes;
            pending.clear(); reused.clear();
            self.memo_reuse.pending_scratch = pending;
            self.memo_reuse.reused_scratch = reused;
            self.virtual_items.clear_staged();
            self.memo_reuse.remount_clean_scrollport = None;
            *self.layout = layout; self.recycle_all_scratch();
            return RemountOutcome::Retry;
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
        self.recycle_windowed_scratch(); RemountOutcome::Measured(Measured {
            kind: relayout::CommitKind::Remount,
            layout,
            owns_layout: true,
            nodes, root_origins: self.next_origins, local_overrides: self.next_overrides,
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
            network_status_read: Some(self.network_status_read), shortcuts_inhibit_status_read: Some(self.shortcuts_inhibit_status_read), blur_allowed_read: Some(self.blur_allowed_read), system_screen_reader_read: Some(self.system_screen_reader_read),
            clock_generation_read: Some(self.clock_generation_read), keyboard_inset_read: Some(self.keyboard_inset_read),
            view_wall_wake: Some(self.view_wall_wake),
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(pending),
            memo_reused: reused,
            selection: Vec::new(),
            above_fit_styles,
            root_authored_height: None,
            carried_non_reused,
            retained_rebuilt: 0,
            retained_region_reads: Vec::new(),
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: None,
            in_place_retained: None,
            #[cfg(debug_assertions)]
            retained_snapshots: Vec::new(),
        })
    }
}
