//! Remounting [`El::virtual_rows`](crate::El::virtual_rows) windows when a commit only shifted a
//! virtual scroll window or filled overscan (`CommitWhy::VIRTUAL`).
//!
//! With app state, scale, blend mode and layout reads unchanged, non-list nodes and rows already
//! mounted stay as they were: they move directly out of `self.nodes` into the new pass's node
//! buffer without running `view` or calling `RowSource::build` on staying rows. Only newly
//! entering rows (and unmounted focused or selection-pinned rows) build and flatten.

use super::*;

mod boundary;
#[cfg(test)]
mod boundary_fallback_tests;
#[cfg(test)]
mod boundary_overlay_tests;
#[cfg(test)]
mod boundary_parity_tests;
pub(super) mod eligibility;
mod emit;
#[cfg(test)]
mod tests;

pub(in crate::runtime) use boundary::RemountBoundaryEnv;
use emit::{EmitCtx, ListPlan, Plan};

#[allow(clippy::large_enum_variant, reason = "built, matched and dropped in one call; boxing would only add an allocation")]
pub(in crate::runtime) enum RemountOutcome {
    Measured(Measured),
    Retry,
    Fallback,
    FallbackBlocked(String, eligibility::RemountBlocker),
}

fn build_indexed_row(
    rows: &crate::el::virtual_rows::RowSource,
    state: crate::states::StatesRef<'_>,
    path: &str,
    key: &str,
    i: usize,
    key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
) -> El {
    let tag = crate::memo::virtual_row_tag(path, key);
    let mut row = crate::memo::in_virtual_row(tag, || rows.build_row(state, i)).key(key.to_owned());
    if crate::input::key_diagnostics::clean(&row) {
        return row;
    }
    let duplicates = crate::input::key_diagnostics::repair_at(&mut row, &format!("{path}/{key}"));
    key_diagnostics.record_duplicates(duplicates);
    row
}

impl Measurement<'_> {
    pub(in crate::runtime) fn remount_virtuals(
        mut self,
        text: &mut TextSystem,
        boundary_env: RemountBoundaryEnv,
    ) -> RemountOutcome {
        self.virtual_culled.clear();
        self.key_diagnostics.begin_commit();

        let mut ordered_virtuals: Vec<(usize, String)> = Vec::with_capacity(self.virtuals.len());
        let mut skipped_virtuals: Vec<String> = Vec::new();
        let mut skipped_indices: Vec<usize> = Vec::new();
        for (path, v) in self.virtuals.iter() {
            if eligibility::virtual_list_blocker(
                self.nodes,
                self.path_ids,
                self.node_index,
                self.virtual_items,
                self.retained,
                path,
                v,
            )
            .is_none()
            {
                ordered_virtuals.push((self.node_index[&self.path_ids[path.as_str()]], path.clone()));
            } else {
                if let Some(&idx) = self.path_ids.get(path.as_str()).and_then(|id| self.node_index.get(id)) {
                    skipped_indices.push(idx);
                }
                skipped_virtuals.push(path.clone());
            }
        }
        if skipped_virtuals.is_empty() {
            self.virtual_inputs.clear();
        } else {
            // Untouched ineligible lists stay moved intact, so preserve their offscreen focused inputs.
            self.virtual_inputs.retain(|p, _| {
                skipped_virtuals
                    .iter()
                    .any(|sp| p.strip_prefix(sp.as_str()).is_some_and(|r| r.starts_with('/')))
            });
        }
        // Plan outer lists before nested ones, matching `window_tree` pre-order.
        ordered_virtuals.sort_unstable_by_key(|(idx, _)| *idx);
        let mut plans: Vec<Plan> = Vec::with_capacity(ordered_virtuals.len() + self.virtual_items.keys().count());
        for (old_list_idx, path) in ordered_virtuals {
            let Some(v) = self.virtuals.get_mut(&path) else { continue };
            let scroll_id = self.path_ids[v.scroll_path.as_str()];
            let scroll_idx = self.node_index[&scroll_id];

            let mut list_subtree_end = old_list_idx + 1;
            while list_subtree_end < self.nodes.len()
                && self.nodes[list_subtree_end].parent().is_some_and(|p| p >= old_list_idx)
            {
                list_subtree_end += 1;
            }
            let mut mounted_rows = HashMap::default();
            let mut cur = old_list_idx + 1;
            while cur < list_subtree_end {
                debug_assert_eq!(self.nodes[cur].parent(), Some(old_list_idx));
                let mut row_end = cur + 1;
                while row_end < list_subtree_end
                    && self.nodes[row_end].parent().is_some_and(|p| p >= cur)
                {
                    row_end += 1;
                }
                if let Some(k) = &self.nodes[cur].key {
                    mounted_rows.insert(k.to_string(), (cur, row_end));
                }
                cur = row_end;
            }

            let horizontal = v.horizontal;
            let sticky = self.nodes[scroll_idx].scroll.unwrap().stick_bottom;
            let old_scroll = self.scrolls.get(&scroll_id);
            let held = !horizontal && sticky && old_scroll.is_none_or(|s| s.pinned());
            let offset = if horizontal { old_scroll.map_or(0.0, |s| s.x.offset) } else { old_scroll.map_or(0.0, |s| s.offset) };
            v.viewport = if horizontal { self.nodes[scroll_idx].local.w } else { self.nodes[scroll_idx].local.h };
            let (mut offset, pinned) = v.locate(offset, held);
            v.anchor = if pinned || v.passed() || v.no_anchor { None } else { v.first_visible(offset, |_| true) };
            let owned = self.scroll_requests.owns_anchor(&v.scroll_path);
            let delta = if held || owned { 0.0 } else { v.anchor_delta() };
            offset = (offset + delta).max(0.0);
            if !held && !owned {
                scroll_offset::shift_scroll_anchor(self.scrolls, self.touch_scroll, scroll_id, horizontal, delta);
            }
            let shown = std::mem::take(&mut v.shown);
            let budget = if pinned {
                if v.has_deferred_pinned_fill() {
                    crate::el::virtual_list::SelectBudget::PinnedFill(&shown)
                } else {
                    crate::el::virtual_list::SelectBudget::None
                }
            } else {
                crate::el::virtual_list::SelectBudget::Scroll(&shown)
            };
            v.select_with(offset, pinned, budget, true);
            for key in shown.iter().filter(|k| v.index_of(k).is_some_and(|i| !v.is_mounted(i))) {
                self.virtual_culled.insert(node_path(&path, Some(key), 0));
            }
            v.shown = shown;

            let list_group = v.selection.scope.group_path.clone();
            let inert = v.selection.scope.inert;
            let selection_off = v.selection.scope.selection_off;
            let freeze_while_selected = v.selection.scope.freeze_while_selected;
            let in_secure = v.selection.scope.in_secure;
            // Cleared in place: a later plan that falls back keeps this list's buffers too.
            v.selection.pins.clear_texts();
            let rows = v.selection.pins.source().and_then(|s| s.rebuild())
                .expect("an index-built list keeps its row builder").clone();

            let under = |f: &str| f.strip_prefix(path.as_str()).is_some_and(|rest| rest.starts_with('/'));
            let focused = v
                .focused_row
                .as_deref()
                .filter(|_| self.focused.is_some_and(under))
                .and_then(|key| v.index_of(key))
                .filter(|&i| !v.is_mounted(i));
            let pinned_rows: Vec<usize> = v
                .selection
                .pins
                .rows()
                .iter()
                .filter_map(|key| v.index_of(key))
                .filter(|&i| !v.is_mounted(i))
                .collect();

            rows.retain_rows(|i| v.is_mounted(i) || focused == Some(i) || pinned_rows.contains(&i));

            let unchanged = v.mounted == Some(crate::el::virtual_list::Mounted::of(v))
                && focused.is_none()
                && pinned_rows.is_empty();
            let keep_flat = unchanged
                .then(|| self.memo.flattened_lists.get(&rows.id.get()))
                .flatten()
                .map(|f| (rows.id.get(), f.inherited, f.hover_within));
            let pinned_top = v.pinned_header.map_or(0.0, |h| v.pad_top + (v.prefix(h) - v.layout_origin) as f32);
            plans.push(Plan::List(ListPlan {
                path: path.clone(),
                old_list_idx,
                list_subtree_end,
                range: v.range.clone(),
                pinned_header: v.pinned_header,
                pinned_top,
                pad_start: v.pad_start() + v.taffy_before(),
                pad_end: v.pad_end() + v.taffy_after(),
                horizontal,
                mounted_rows,
                focused,
                pinned: pinned_rows,
                rows,
                list_group,
                inert,
                selection_off,
                freeze_while_selected,
                in_secure,
                quiet: Vec::new(),
                built_rows: Vec::new(),
                keep_flat,
            }));
        }
        let mut skipped_items: Vec<String> = Vec::new();
        if !self.virtual_items.is_empty() {
            let mut eligible_items = HashSet::default();
            for path in self.virtual_items.keys() {
                if eligibility::virtual_items_blocker(
                    self.nodes,
                    self.path_ids,
                    self.node_index,
                    self.virtuals,
                    self.virtual_items,
                    self.retained,
                    path,
                )
                .is_none()
                {
                    eligible_items.insert(path.to_owned());
                } else {
                    if let Some(&idx) = self.path_ids.get(path.as_str()).and_then(|id| self.node_index.get(id)) {
                        skipped_indices.push(idx);
                    }
                    skipped_items.push(path.to_owned());
                }
            }
            if !eligible_items.is_empty() {
                let item_plans = self.virtual_items.plan_remounts(
                    self.nodes,
                    self.path_ids,
                    self.node_index,
                    self.focused,
                    self.key_diagnostics,
                    self.virtual_culled,
                    |path| eligible_items.contains(path),
                );
                plans.extend(item_plans.into_iter().map(Plan::Items));
            }
        }
        if plans.is_empty() {
            self.virtual_items.clear_staged();
            return RemountOutcome::Fallback;
        }
        plans.sort_unstable_by_key(Plan::old_idx);

        // If an outer list unmounts a row containing a nested virtual list (planned or skipped),
        // fall back to a full rebuild so pruning and exits tear down the nested list cleanly.
        for (i, plan) in plans.iter().enumerate() {
            let Plan::List(outer) = plan else { continue };
            let outer_keys = &self.virtuals[&outer.path].keys;
            let row_stays = |child_idx: usize| {
                outer.mounted_indices().any(|row_i| {
                    outer.can_reuse_row(self.nodes, self.layout, &outer_keys[row_i], row_i)
                        && outer
                            .mounted_rows
                            .get(outer_keys[row_i].as_str())
                            .is_some_and(|&(rs, re)| rs <= child_idx && child_idx < re)
                })
            };
            for child in &plans[i + 1..] {
                let child_idx = child.old_idx();
                if child_idx >= outer.list_subtree_end {
                    break;
                }
                if !row_stays(child_idx) {
                    self.virtual_items.clear_staged();
                    return RemountOutcome::Fallback;
                }
            }
            for &child_idx in &skipped_indices {
                if outer.old_list_idx < child_idx && child_idx < outer.list_subtree_end && !row_stays(child_idx) {
                    self.virtual_items.clear_staged();
                    return RemountOutcome::Fallback;
                }
            }
        }

        // Scroll-only remount bypasses `relocate_portals`: fall back to a full rebuild whenever
        // any leaving or rebuilt row/item owns a portal, hosts an `OverlayTarget`, or is referenced
        // as the logical owner of a mounted portal root.
        let nodes = &*self.nodes;
        let mut portal_owners: Option<Vec<&str>> = None;
        let mut range_has_portal = |rs: usize, re: usize| -> bool {
            let Some(row_node) = nodes.get(rs) else { return false };
            if nodes[rs..re].iter().any(Node::has_portal_state) {
                return true;
            }
            let owners = portal_owners.get_or_insert_with(|| {
                nodes.iter().filter_map(Node::portal_owner_path).collect()
            });
            if owners.is_empty() {
                return false;
            }
            let row_path = row_node.path.as_str();
            owners.iter().any(|&owner| {
                owner == row_path
                    || owner.strip_prefix(row_path).is_some_and(|rest| rest.starts_with('/'))
            })
        };
        for plan in &plans {
            match plan {
                Plan::List(plan) => {
                    let keys = &self.virtuals[&plan.path].keys;
                    for (key, &(rs, re)) in &plan.mounted_rows {
                        let stays = plan.mounted_indices().any(|row_i| {
                            &keys[row_i] == key
                                && plan.can_reuse_row(self.nodes, self.layout, key, row_i)
                        });
                        if !stays && range_has_portal(rs, re) {
                            self.virtual_items.clear_staged();
                            return RemountOutcome::Fallback;
                        }
                    }
                }
                Plan::Items(plan) => {
                    for (key, &(is, ie)) in &plan.mounted_items {
                        if !plan.next_mounted.contains(key) && range_has_portal(is, ie) {
                            self.virtual_items.clear_staged();
                            return RemountOutcome::Fallback;
                        }
                    }
                }
            }
        }

        // Staying keyed rows/items keep their exact paths and moved subtrees (`Node::take_moved`),
        // so mounted `RetainedRegion`s inside staying reused rows stay valid in `RetainedRegistry`
        // even when rows enter or leave above them. Fall back to a full rebuild whenever any
        // mounted `RetainedRegion` under a planned list or `virtual_items` container sits outside
        // a staying reused row/item (so leaving regions disconnect cleanly). Entering rows with a
        // `RetainedRegion` are caught below by `Measurement::may_have_retained_in` and `replayed.retained_seen`.
        if !self.retained.path_to_id.is_empty() {
            fn direct_child_path<'a>(p: &'a str, parent: &str) -> Option<&'a str> {
                p.strip_prefix(parent)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .map(|rest| {
                        let seg_len = rest.find('/').unwrap_or(rest.len());
                        &p[..parent.len() + 1 + seg_len]
                    })
            }
            for plan in &plans {
                let plan_path = plan.path();
                if !self.retained.has_under(plan_path) {
                    continue;
                }
                let staying_paths: HashSet<&str> = match plan {
                    Plan::List(plan) => {
                        let keys = &self.virtuals[&plan.path].keys;
                        plan.mounted_indices()
                            .filter_map(|row_i| {
                                let key = &keys[row_i];
                                plan.can_reuse_row(self.nodes, self.layout, key, row_i)
                                    .then(|| plan.mounted_rows.get(key.as_str()))
                                    .flatten()
                                    .map(|&(rs, _)| self.nodes[rs].path.as_str())
                            })
                            .collect()
                    }
                    Plan::Items(plan) => plan
                        .next_mounted
                        .iter()
                        .filter_map(|key| {
                            plan.mounted_items
                                .get(key)
                                .map(|&(is, _)| self.nodes[is].path.as_str())
                        })
                        .collect(),
                };
                let all_stay = self.retained.paths_under(plan_path).all(|p| {
                    direct_child_path(p, plan_path)
                        .is_some_and(|rp| staying_paths.contains(rp))
                });
                if !all_stay {
                    let blocked_path = plan_path.to_owned();
                    self.virtual_items.clear_staged();
                    return RemountOutcome::FallbackBlocked(
                        blocked_path,
                        eligibility::RemountBlocker::ContainsRetained,
                    );
                }
            }
        }

        let mut kept_rows = HashSet::default();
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
                        if plan.mounted_items.contains_key(key) {
                            kept_rows.insert(crate::memo::virtual_row_tag(&plan.path, key));
                        }
                    }
                }
            }
        }
        for path in &skipped_virtuals {
            if let Some(v) = self.virtuals.get(path) {
                for key in &v.shown {
                    kept_rows.insert(crate::memo::virtual_row_tag(path, key));
                }
            }
        }
        for path in &skipped_items {
            for key in self.virtual_items.mounted_keys(path) {
                kept_rows.insert(crate::memo::virtual_row_tag(path, key));
            }
        }

        let emptied = self.panic.enabled().then(|| self.memo.emptied());
        let memo = crate::memo::enter_partial(
            std::mem::take(self.memo),
            &kept_rows,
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
            self.caret.clone(),
            self.layout_seen.clone(),
        );
        let view_time = crate::frame::profile::Scope::new(crate::frame::profile::Phase::View);
        let state = self.app.states_ref();
        let mut nested_virtual = false;
        let mut retained_blocker: Option<String> = None;
        let mut build_rows = || {
        for plan in &mut plans {
            match plan {
                Plan::List(plan) => {
                    let v = self.virtuals.get_mut(&plan.path).unwrap();
                    if let Some(i) = plan.focused {
                        let row = build_indexed_row(&plan.rows, state, &plan.path, &v.keys[i], i, self.key_diagnostics);
                        measure::collect_virtual_inputs(&row, &plan.path, i, plan.inert, self.virtual_inputs);
                        if plan.pinned.contains(&i) {
                            let before = v.selection.pins.texts().len();
                            selectable::virtual_selection::collect_row_into_pins(
                                &mut v.selection.pins,
                                &row,
                                &plan.path,
                                &v.keys[i],
                                i,
                                plan.list_group.as_deref(),
                                plan.inert,
                                plan.selection_off,
                            );
                            if let Some(fm) = self.frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
                                selectable::freeze::apply_frozen_offscreen(&row, &plan.path, &v.keys[i], plan.freeze_while_selected, plan.in_secure, fm, &mut texts[before..]);
                            }
                        }
                    }
                    for &i in &plan.pinned {
                        if Some(i) == plan.focused {
                            continue;
                        }
                        let row = build_indexed_row(&plan.rows, state, &plan.path, &v.keys[i], i, self.key_diagnostics);
                        let before = v.selection.pins.texts().len();
                        selectable::virtual_selection::collect_row_into_pins(
                            &mut v.selection.pins,
                            &row,
                            &plan.path,
                            &v.keys[i],
                            i,
                            plan.list_group.as_deref(),
                            plan.inert,
                            plan.selection_off,
                        );
                        if let Some(fm) = self.frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
                            selectable::freeze::apply_frozen_offscreen(&row, &plan.path, &v.keys[i], plan.freeze_while_selected, plan.in_secure, fm, &mut texts[before..]);
                        }
                    }
                    let mounted_iter = plan.mounted_indices();
                    for (pos, row_i) in mounted_iter.enumerate() {
                        let key = &v.keys[row_i];
                        if !plan.can_reuse_row(self.nodes, self.layout, key, row_i) {
                            #[cfg(debug_assertions)]
                            v.check_append_row_key(&plan.path, row_i, self.commits, |i| (plan.rows.key)(state, i));
                            let p_before = crate::el::portal::portal_gen();
                            let t_before = crate::el::portal::overlay_target_gen();
                            let mut row = build_indexed_row(&plan.rows, state, &plan.path, key, row_i, self.key_diagnostics);
                            if Measurement::may_have_retained_in(&row) {
                                retained_blocker = Some(plan.path.clone());
                                break;
                            }
                            if row.flags.has(crate::el::ElFlags::HAS_VIRTUAL)
                                || ((crate::el::portal::portal_gen() != p_before
                                    || crate::el::portal::overlay_target_gen() != t_before)
                                    && crate::el::portal::scan_portal_flags(&row) != (false, false))
                            {
                                nested_virtual = true;
                                break;
                            }
                            if plan.pinned_header == Some(row_i) {
                                crate::el::virtual_rows::prepare_sticky_row(&mut row, Some((plan.pinned_top, v.pad_left, v.pad_right)));
                            } else if v.is_sticky_header(row_i) {
                                crate::el::virtual_rows::prepare_sticky_row(&mut row, None);
                            }
                            plan.built_rows.push((pos, row_i, row));
                        }
                    }
                }
                Plan::Items(plan) => {
                    for (pos, key) in plan.next_mounted.iter().enumerate() {
                        if !plan.mounted_items.contains_key(key) {
                            let p_before = crate::el::portal::portal_gen();
                            let t_before = crate::el::portal::overlay_target_gen();
                            let item = virtual_items::build_item_el(&*plan.source, &plan.path, key, self.key_diagnostics);
                            if Measurement::may_have_retained_in(&item) {
                                retained_blocker = Some(plan.path.clone());
                                break;
                            }
                            if item.flags.has(crate::el::ElFlags::HAS_VIRTUAL)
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
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build_rows)) {
                drop((memo, view_time));
                self.note_remount_panic(emptied, payload);
                return RemountOutcome::Fallback;
            }
        } else { build_rows(); }
        let (memo, replayed) = memo.finish();
        drop(view_time);
        *self.memo = memo;
        if let Some(path) = retained_blocker {
            self.virtual_items.clear_staged();
            return RemountOutcome::FallbackBlocked(path, eligibility::RemountBlocker::ContainsRetained);
        }
        if replayed.retained_seen {
            let path = plans.first().map(|p| p.path().to_owned()).unwrap_or_default();
            self.virtual_items.clear_staged();
            return RemountOutcome::FallbackBlocked(path, eligibility::RemountBlocker::ContainsRetained);
        }
        if nested_virtual {
            self.virtual_items.clear_staged();
            return RemountOutcome::Fallback;
        }
        self.caret_read |= replayed.caret;
        self.window_size_read |= replayed.window_size;
        self.edr_headroom_read |= replayed.edr_headroom;
        for read in replayed.layout {
            layout_read::note_read_at(&mut self.layout_reads, &read.key, read.same, read.at);
        }

        for plan in &mut plans {
            if let Plan::List(plan) = plan {
                let v = self.virtuals.get_mut(&plan.path).unwrap();
                plan.quiet = plan.mounted_indices().map(|i| v.mounts_quietly(i, self.commits)).collect();
                for (pos, row_i, row) in &mut plan.built_rows {
                    v.set_row_no_anchor(*row_i, row.cold.scroll_edges.no_anchor);
                    row.flags.set(crate::el::ElFlags::VIRTUAL_MOUNT, plan.quiet[*pos]);
                }
                v.reanchor_if_excluded();
            }
        }

        let old_len = self.nodes.len();
        let mut on_spine = std::mem::take(&mut self.memo.remount_spine);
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
            &skipped_virtuals,
            &skipped_items,
            &skipped_indices,
            &on_spine,
            start_text_epoch,
            boundary_env,
        ) {
            Ok(candidate) => (Some(boundary::EmitBoundary::new(candidate)), None),
            Err(blocker) => (None, blocker),
        };

        let scale = self.env.scale;
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        taffy.begin_commit();
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        nodes.reserve(old_len.max(32));
        let mut pending = std::mem::take(&mut self.memo.pending_scratch);
        pending.clear();
        let mut reused = std::mem::take(&mut self.memo.reused_scratch);
        reused.clear();
        let mut path_buf = std::mem::take(&mut self.memo.path_scratch);
        path_buf.clear();
        let mut old_to_new = std::mem::take(&mut self.memo.remount_old_to_new);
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
        self.memo.remount_spine = on_spine;
        old_to_new.clear();
        self.memo.remount_old_to_new = old_to_new;
        path_buf.clear();
        self.memo.path_scratch = path_buf;
        taffy.finish_flatten();
        let root_id = nodes[0].taffy;
        let mut solved_boundary_idx: Option<usize> = None;
        let (mut layout, mut nodes, above_fit_styles) = if let Some(eb) = emit_boundary {
            match self.try_solve_remount_boundary(
                text,
                &mut taffy,
                &mut nodes,
                &reused,
                eb,
                boundary_env,
            ) {
                Ok(b_idx) => {
                    solved_boundary_idx = Some(b_idx);
                    (taffy, nodes, Vec::new())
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
                    self.solve(text, taffy, root_id, nodes, &reused)
                }
            }
        } else {
            self.solve(text, taffy, root_id, nodes, &reused)
        };
        if self.measure_virtuals(&nodes, false, None) {
            if let Some(b_idx) = solved_boundary_idx {
                boundary::dirty_boundary_ancestors_to_root(&mut layout, &nodes, b_idx);
            }
            memo_reuse::restore_moved_nodes(self.nodes, &mut nodes, &reused);
            self.node_index.rebuild(self.nodes.len());
            for (i, n) in self.nodes.iter().enumerate() {
                self.node_index.insert(n.id, i);
            }
            nodes.clear();
            *self.spare_nodes = nodes;
            pending.clear();
            reused.clear();
            self.memo.pending_scratch = pending;
            self.memo.reused_scratch = reused;
            self.virtual_items.clear_staged();
            *self.layout = layout;
            return RemountOutcome::Retry;
        }
        if self.committing {
            if solved_boundary_idx.is_some() {
                self.stats.bounded_remounts += 1;
                self.stats.layout_commit_kind = Some("remount_bounded");
            } else {
                if let Some(blocker) = pre_blocker {
                    blocker.record(self.stats);
                }
                self.stats.layout_commit_kind = Some("remount_full");
            }
        }
        RemountOutcome::Measured(Measured {
            kind: relayout::CommitKind::Remount,
            layout,
            nodes,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults.clone(),
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: Some(self.window_size_read),
            wm_state_read: None,
            primary_pointer_read: None,
            edr_headroom_read: Some(self.edr_headroom_read),
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(pending),
            memo_reused: reused,
            selection: Vec::new(),
            above_fit_styles,
            retained_rebuilt: 0,
            #[cfg(debug_assertions)]
            retained_snapshots: Vec::new(),
        })
    }
}

#[cfg(test)]
impl<S: 'static> Runtime<S> {
    /// Runs one remount pass on its own and says whether it fell back, so a test can read what
    /// the fallback left in the lists before the full rebuild that follows it fills them again.
    pub(in crate::runtime) fn remount_falls_back(&mut self) -> bool {
        let (core, app) = self.split_mut();
        let (m, text) = core.measurement(&app, true);
        matches!(
            m.remount_virtuals(text, RemountBoundaryEnv::default()),
            RemountOutcome::Fallback | RemountOutcome::FallbackBlocked(..)
        )
    }
}
