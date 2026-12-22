//! Remounting [`El::virtual_rows`](crate::El::virtual_rows) windows when a commit only shifted a
//! virtual scroll window or filled overscan (`CommitWhy::VIRTUAL`).
//!
//! With app state, scale, blend mode and layout reads unchanged, non-list nodes and rows already
//! mounted stay in place in `self.tree` without running `view` or calling `RowSource::build` on
//! staying rows. Only newly entering rows (and unmounted focused or selection-pinned rows) build
//! and flatten directly into `self.tree` under a scoped `LayoutStore::begin_partial_commit`.

use std::cell::RefCell;
use std::cmp::Ordering;

use super::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_ordered_paths, clear_shrink_set,
    ordered_paths_bytes, push_ordered_path, rest_slot, set_cap_bytes, shrink_ordered_paths,
    take_slot, trim_slot, vec_cap_bytes,
};
use super::*;
use crate::runtime::rest::shrink_clear;

#[doc(hidden)] pub mod apply_plan;
#[doc(hidden)] pub mod boundary;
#[doc(hidden)] pub mod eligibility;
#[doc(hidden)] pub mod emit;

#[doc(hidden)] pub use boundary::RemountBoundaryEnv;
pub(crate) use emit::cmp_preorder;
use emit::{ListPlan, Plan};

#[allow(clippy::large_enum_variant, reason = "built, matched and dropped in one call; boxing would only add an allocation")]
#[doc(hidden)] pub enum RemountOutcome {
    Measured(Measured),
    Retry,
    Fallback,
    FallbackBlocked(String, eligibility::RemountBlocker),
}

#[derive(Default)]
struct SkippedVirtuals {
    lists: Vec<String>,
    #[doc(hidden)] pub items: Vec<String>,
    indices: Vec<usize>,
}

/// Whether the direct present child rows currently mounted under `old_list_idx` in `tree` match
/// `v.mounted_indices()` in exact key order, flow/pinned state, and pinned inset, with no extra
/// out-of-range focused or selection-pinned rows mounted.
#[cold]
#[inline(never)]
fn list_children_match_mounted(
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    old_list_idx: usize,
    v: &crate::el::virtual_list::VirtualList,
) -> bool {
    let mut expected = v.mounted_indices();
    for cur in tree.children(old_list_idx).filter(|&c| tree.is_present(c)) {
        let node = tree.node(cur);
        debug_assert_eq!(node.parent(), Some(old_list_idx));
        let Some(row_i) = expected.next() else { return false };
        if node.key.as_deref() != Some(v.keys[row_i].as_str()) { return false; }
        if !emit::subtree_taffy_live(tree, taffy, cur) { return false; }
        if v.pinned_headers.contains(row_i) {
            let pinned_top = v.pad_top + (v.item_offset(row_i) - v.layout_origin) as f32;
            if node.in_flow()
                || taffy.style(node.taffy).inset().top != LengthPercentageAuto::length(pinned_top)
            {
                return false;
            }
        } else if !node.in_flow() {
            return false;
        }
    }
    expected.next().is_none()
}

/// Whether a staged `virtual_items` container already has the exact same mounted direct present
/// children in the exact same order, so its entire subtree can stay intact untouched.
#[cold]
#[inline(never)]
fn items_plan_unchanged(
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    plan: &virtual_items::ItemsPlan,
) -> bool {
    let mut idx = 0usize;
    for cur in tree.children(plan.old_idx).filter(|&c| tree.is_present(c)) {
        let node = tree.node(cur);
        debug_assert_eq!(node.parent(), Some(plan.old_idx));
        let Some(expected) = plan.next_mounted.get(idx) else { return false };
        if node.key.as_deref() != Some(expected.as_str()) { return false; }
        idx += 1;
        if !emit::subtree_taffy_live(tree, taffy, cur) { return false; }
    }
    idx == plan.next_mounted.len()
}

#[cold]
#[inline(never)]
fn hydrate_remount_prefix(
    v: &mut crate::el::virtual_list::VirtualList,
    path: &str,
    pinned: bool,
    offset: f64,
    state: crate::states::StatesRef<'_>,
    key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
) {
    let target = if pinned { usize::MAX } else { v.prefix_hydration_target(offset) };
    let renamed = v.ensure_prefix_hydrated_to(target, state);
    key_diagnostics.record_virtual_duplicates(path, v.keys.len(), &renamed);
}

#[cold]
#[inline(never)]
fn collect_offscreen_pinned_rows(v: &crate::el::virtual_list::VirtualList) -> Vec<usize> {
    v.selection.pins.rows().iter()
        .filter_map(|key| v.index_of(key))
        .filter(|&i| !v.is_mounted(i))
        .collect()
}

#[cold]
#[inline(never)]
fn remount_grid_col_style(
    v: &crate::el::virtual_list::VirtualList,
) -> Option<(usize, f32, f32, f32, bool)> {
    v.mounted.as_ref().is_none_or(|m| !m.matches_col_window(v)).then(|| {
        let next_cols = v.mounted_grid_cols();
        let committed_cols = v.mounted.as_ref().map_or(v.grid_cols.max(1), |m| m.mounted_grid_cols());
        (
            next_cols,
            v.grid_cell_w,
            v.pad_left + v.pad_left_grid,
            v.pad_right + v.pad_right_grid,
            next_cols != committed_cols,
        )
    })
}

fn subtree_has_portal<'a>(
    tree: &'a types::TreeState,
    portal_owners: &mut Option<Vec<&'a str>>,
    root: usize,
) -> bool {
    if !tree.is_present(root) { return false; }
    if tree.walk_present_from(root).any(|s| tree.node(s).has_portal_state()) {
        return true;
    }
    let owners = portal_owners
        .get_or_insert_with(|| tree.iter_present_nodes().filter_map(Node::portal_owner_path).collect());
    if owners.is_empty() {
        return false;
    }
    let row_path = tree.node(root).path.as_str();
    owners.iter().any(|&owner| {
        owner == row_path || owner.strip_prefix(row_path).is_some_and(|rest| rest.starts_with('/'))
    })
}

#[cold]
#[inline(never)]
fn items_plan_drops_portal<'a>(
    tree: &'a types::TreeState,
    taffy: &LayoutEngine,
    plan: &virtual_items::ItemsPlan,
    portal_owners: &mut Option<Vec<&'a str>>,
) -> bool {
    for (key, &item_slot) in &plan.mounted_items {
        let stays = plan.next_mounted.contains(key) && emit::can_reuse_item(tree, taffy, plan, key);
        if !stays && subtree_has_portal(tree, portal_owners, item_slot) {
            return true;
        }
    }
    false
}

impl Measurement<'_> {
    #[cold]
    #[inline(never)]
    fn record_skipped_list(&self, path: &str, skipped: &mut SkippedVirtuals) {
        if let Some(idx) = self.tree.id_of_path(path)
            .and_then(|id| self.tree.index_of_id(id))
            .filter(|&i| self.tree.is_present(i))
        {
            skipped.indices.push(idx);
        }
        skipped.lists.push(path.to_owned());
    }

    #[cold]
    #[inline(never)]
    fn select_remount_grid_cols(&mut self, path: &str, old_list_idx: usize, scroll_idx: usize) {
        let Some(v) = self.virtuals.get_mut(path) else { return };
        let sx_opt = match v.grid_scroll_x_path.as_deref() {
            Some(p) => self.tree.id_of_path(p)
                .and_then(|id| self.tree.index_of_id(id))
                .filter(|&i| self.tree.is_present(i)),
            None => Some(scroll_idx),
        };
        if let Some(sx_idx) = sx_opt {
            let sx_node = self.tree.node(sx_idx);
            if !sx_node.hidden() {
                let vp_w = self.tree.prev_geom(self.layout).w(sx_node);
                let raw_x = if sx_node.scroll_axes.x() {
                    self.scrolls.get(&sx_node.id).map_or(0.0, |s| s.x.offset)
                } else {
                    0.0
                };
                let list_x = self.tree.root_origins.get(old_list_idx).map_or(0.0, |o| o[0]);
                let sx_x = self.tree.root_origins.get(sx_idx).map_or(0.0, |o| o[0]);
                let left = f64::from(list_x - sx_x).max(0.0);
                v.grid_viewport_w = vp_w;
                v.grid_left = left;
                let local_x = raw_x - left;
                if v.col_range.is_empty()
                    || v.col_range.end > v.grid_cols
                    || v.needs_col_window(local_x, vp_w)
                {
                    v.select_cols(local_x, vp_w);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn plan_virtual_items_remounts(
        &mut self,
        eligible_items: &mut HashSet<String>,
        skipped: &mut SkippedVirtuals,
        plans: &mut Vec<Plan>,
        is_retry: bool,
    ) -> bool {
        for path in self.virtual_items.keys() {
            if eligibility::virtual_items_blocker(
                &*self.tree, self.virtuals, self.virtual_items, self.retained, path,
            ).is_none() {
                eligible_items.insert(path.to_owned());
            } else {
                if let Some(idx) = self.tree.id_of_path(path.as_str())
                    .and_then(|id| self.tree.index_of_id(id))
                    .filter(|&i| self.tree.is_present(i))
                {
                    skipped.indices.push(idx);
                }
                skipped.items.push(path.to_owned());
            }
        }
        if eligible_items.is_empty() {
            return false;
        }
        let item_plans = self.virtual_items.plan_remounts(
            &*self.tree, self.focused, self.key_diagnostics,
            self.virtual_culled, |path| eligible_items.contains(path),
        );
        for item_plan in item_plans {
            if !is_retry && items_plan_unchanged(&*self.tree, self.layout, &item_plan) {
                skipped.indices.push(item_plan.old_idx);
                skipped.items.push(item_plan.path);
            } else {
                plans.push(Plan::Items(item_plan));
            }
        }
        true
    }

    #[cold]
    #[inline(never)]
    fn has_unmounted_nested_virtual(&self, plans: &[Plan], skipped: &SkippedVirtuals) -> bool {
        let tree = &*self.tree;
        for (i, plan) in plans.iter().enumerate() {
            let Plan::List(outer) = plan else { continue };
            let outer_keys = &self.virtuals[&outer.path].keys;
            let row_stays = |child_idx: usize| {
                outer.mounted_indices().any(|row_i| {
                    outer.can_reuse_row(tree, self.layout, &outer_keys[row_i], row_i)
                        && outer.mounted_rows.get(outer_keys[row_i].as_str())
                            .is_some_and(|&rs| tree.contains_descendant(rs, child_idx))
                })
            };
            for (j, child) in plans.iter().enumerate() {
                if j == i { continue; }
                let child_idx = child.old_idx();
                if child_idx != outer.old_list_idx
                    && tree.contains_descendant(outer.old_list_idx, child_idx)
                    && !row_stays(child_idx)
                {
                    return true;
                }
            }
            for &child_idx in &skipped.indices {
                if child_idx != outer.old_list_idx
                    && tree.contains_descendant(outer.old_list_idx, child_idx)
                    && !row_stays(child_idx)
                {
                    return true;
                }
            }
        }
        false
    }

    #[cold]
    #[inline(never)]
    fn retained_remount_blocker(&self, plans: &[Plan]) -> Option<String> {
        fn direct_child_path<'a>(p: &'a str, parent: &str) -> Option<&'a str> {
            p.strip_prefix(parent).and_then(|rest| rest.strip_prefix('/')).map(|rest| {
                let seg_len = rest.find('/').unwrap_or(rest.len());
                &p[..parent.len() + 1 + seg_len]
            })
        }
        let tree = &*self.tree;
        for plan in plans {
            let plan_path = plan.path();
            if !self.retained.has_under(plan_path) { continue; }
            let staying_paths: HashSet<&str> = match plan {
                Plan::List(plan) => {
                    let keys = &self.virtuals[&plan.path].keys;
                    plan.mounted_indices().filter_map(|row_i| {
                        let key = &keys[row_i];
                        plan.can_reuse_row(tree, self.layout, key, row_i)
                            .then(|| plan.mounted_rows.get(key.as_str()))
                            .flatten()
                            .map(|&rs| tree.node(rs).path.as_str())
                    }).collect()
                }
                Plan::Items(plan) => plan.next_mounted.iter().filter_map(|key| {
                    emit::can_reuse_item(tree, self.layout, plan, key)
                        .then(|| plan.mounted_items.get(key))
                        .flatten()
                        .map(|&is| tree.node(is).path.as_str())
                }).collect(),
            };
            let all_stay = self.retained.paths_under(plan_path).all(|p| {
                direct_child_path(p, plan_path).is_some_and(|rp| staying_paths.contains(rp))
            });
            if !all_stay {
                return Some(plan_path.to_owned());
            }
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn retain_skipped_virtual_focus(&mut self, skipped: &SkippedVirtuals) {
        let kept = |p: &str| {
            skipped.lists.iter().chain(skipped.items.iter())
                .any(|sp| p.strip_prefix(sp.as_str()).is_some_and(|r| r.starts_with('/')))
        };
        self.virtual_inputs.retain(|p, _| kept(p));
        if self.virtual_focus.as_deref().is_some_and(|vf| !kept(&vf.path)) {
            *self.virtual_focus = None;
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn remount_virtuals(
        self,
        text: &mut TextSystem,
        boundary_env: RemountBoundaryEnv,
        full_virtual_window: bool,
    ) -> RemountOutcome {
        self.remount_virtuals_pass(text, boundary_env, full_virtual_window, false, false)
    }

    #[doc(hidden)] pub fn remount_virtuals_pass(
        mut self,
        text: &mut TextSystem,
        boundary_env: RemountBoundaryEnv,
        full_virtual_window: bool,
        allow_retry_preserve: bool,
        is_retry: bool,
    ) -> RemountOutcome {
        if !self.tree.topo_is_synced() {
            self.tree.sync_topo();
        }
        self.virtual_culled.clear();
        self.key_diagnostics.begin_commit();

        let mut plan_scratch = take_remount_plan_scratch();
        let mut ordered_count = 0usize;
        let mut skipped = SkippedVirtuals::default();
        for (path, v) in self.virtuals.iter() {
            if eligibility::virtual_list_blocker(
                &*self.tree, self.virtual_items, self.retained, path, v,
            ).is_none() {
                let idx = self.tree.node_index.get(&self.tree.path_ids[path.as_str()]).expect("node not indexed");
                push_ordered_path(&mut plan_scratch.ordered_virtuals, &mut ordered_count, idx, path);
            } else {
                self.record_skipped_list(path.as_str(), &mut skipped);
            }
        }
        // Plan outer lists before nested ones, matching `window_tree` pre-order.
        if ordered_count > 1 {
            let tree = &*self.tree;
            rune_core::sort::small_sort_unstable_by(
                &mut plan_scratch.ordered_virtuals[..ordered_count],
                |a, b| cmp_preorder(tree, a.0, b.0) == Ordering::Less,
            );
        }
        let mut had_eligible = ordered_count > 0;
        let mut plans: Vec<Plan> = Vec::with_capacity(ordered_count + self.virtual_items.keys().count());
        for (old_list_idx, path) in &plan_scratch.ordered_virtuals[..ordered_count] {
            let (old_list_idx, path) = (*old_list_idx, path.as_str());
            let Some(v) = self.virtuals.get_mut(path) else { continue };
            let scroll_id = self.tree.path_ids[v.scroll_path.as_str()];
            let scroll_idx = self.tree.node_index.get(&scroll_id).expect("node not indexed");

            let horizontal = v.horizontal;
            let scroll_node = self.tree.node(scroll_idx);
            let sticky = scroll_node.scroll.unwrap().stick_bottom;
            let overscroll = scroll_node.scroll_edges.overscroll(horizontal);
            let old_scroll = self.scrolls.get(&scroll_id);
            let held = !horizontal && sticky && old_scroll.is_none_or(|s| s.pinned());
            let raw_offset = if horizontal { old_scroll.map_or(0.0, |s| s.x.offset) } else { old_scroll.map_or(0.0, |s| s.offset) };
            let sg = self.tree.prev_geom(self.layout);
            v.viewport = if horizontal { sg.w(scroll_node) } else { sg.h(scroll_node) };
            let (mut offset, pinned) = virtual_list::enclosing_growth::locate_in_tree_state(
                &*self.tree, sg, old_list_idx, scroll_idx, self.motion, v, raw_offset, held,
                virtual_list::enclosing_growth::TreeGrowthMode::Applied,
            );
            let can_anchor = crate::runtime::commit::measure::virtuals::nested_anchor::list_may_own_anchor(self.virtuals, path, true, raw_offset);
            let v = self.virtuals.get_mut(path).expect("virtual list");
            v.anchor = if held || pinned || v.passed() || !v.anchors_at(offset) || !can_anchor { None } else { v.first_visible(offset, |_| true) };
            if held || !can_anchor {
                v.anchor_offset = None;
            }
            let owned = self.scroll_requests.owns_anchor(&v.scroll_path);
            let delta = if held || owned { 0.0 } else { v.anchor_delta() };
            offset = (offset + delta).max(0.0);
            if !held && !owned {
                scroll_offset::shift_scroll_anchor(self.scrolls, self.touch_scroll, scroll_id, horizontal, delta, overscroll);
            }
            if v.has_unhydrated_prefix() {
                hydrate_remount_prefix(v, path, pinned, offset, self.app.states_ref(), self.key_diagnostics);
            }
            let shown = std::mem::take(&mut v.shown);
            let instant_pose = v.take_instant_pose_fill();
            let budget = if full_virtual_window || v.fill_mode() == crate::el::VirtualFill::Eager {
                crate::el::virtual_list::SelectBudget::None
            } else if instant_pose && v.fits_instant_pose_overscan(offset, pinned) {
                crate::el::virtual_list::SelectBudget::InstantPose(&shown)
            } else if pinned {
                if v.has_deferred_overscan_fill() {
                    crate::el::virtual_list::SelectBudget::PinnedFill(&shown)
                } else {
                    crate::el::virtual_list::SelectBudget::None
                }
            } else {
                crate::el::virtual_list::SelectBudget::Scroll(&shown)
            };
            v.select_with(offset, pinned, budget, true);
            let v = if v.grid_cols > 1 && v.grid_col_window_ok {
                self.select_remount_grid_cols(path, old_list_idx, scroll_idx);
                self.virtuals.get_mut(path).expect("virtual list")
            } else {
                v
            };
            // `CommitKind::Remount` already guarantees `!tx.commit.lands()`, and
            // `full_virtual_window` only lifts `SelectBudget` to `None` (still selecting
            // settled-height overscan), so retries (`relayout.rs`) still extend for active growth.
            if !self.reduced_motion {
                virtual_list::window::extend_for_active_growth_tree(
                    v, Some(old_list_idx), &*self.tree, &self.tree.node_index, self.motion, offset, pinned,
                );
            }
            if let Some(motion) = self.motion { motion.launches().mount_destinations(path, v); }
            if held || !can_anchor {
                v.anchor = None;
                v.anchor_offset = None;
            }
            for key in shown.iter().filter(|k| v.index_of(k).is_some_and(|i| !v.is_mounted(i))) {
                self.virtual_culled.insert(node_path(path, Some(key), 0));
            }
            v.shown = shown;

            let under = |f: &str| f.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'));
            let focused = v.focused_row.as_deref()
                .filter(|_| self.focused.is_some_and(under))
                .and_then(|key| v.index_of(key))
                .filter(|&i| !v.is_mounted(i));
            let pinned_rows = if v.selection.pins.rows().is_empty() {
                Vec::new()
            } else {
                collect_offscreen_pinned_rows(v)
            };

            let window_unchanged = v.mounted == Some(crate::el::virtual_list::Mounted::of(v));
            let unchanged = !is_retry
                && window_unchanged
                && focused.is_none()
                && pinned_rows.is_empty()
                && v.selection.pins.texts().is_empty()
                && list_children_match_mounted(&*self.tree, self.layout, old_list_idx, v);
            if unchanged {
                // Skip dirtying untouched sibling virtual lists so their entire subtree stays
                // intact in place and keeps its `flattened_lists` & row memos.
                skipped.indices.push(old_list_idx);
                skipped.lists.push(path.to_owned());
                continue;
            }

            let mut mounted_rows = HashMap::default();
            for cur in self.tree.children(old_list_idx).filter(|&c| self.tree.is_present(c)) {
                let node = self.tree.node(cur);
                debug_assert_eq!(node.parent(), Some(old_list_idx));
                if let Some(k) = node.key.as_deref() {
                    mounted_rows.insert(k.to_owned(), cur);
                }
            }

            let list_group = v.selection.scope.group_path.clone();
            let inert = v.selection.scope.inert;
            let selection_off = v.selection.scope.selection_off;
            let freeze_while_selected = v.selection.scope.freeze_while_selected;
            let in_secure = v.selection.scope.in_secure;
            // Cleared in place: a later plan that falls back keeps this list's buffers too.
            v.selection.pins.clear_texts();
            let rows = v.selection.pins.source().and_then(|s| s.rebuild())
                .expect("an index-built list keeps its row builder").clone();

            rows.retain_rows(|i| v.is_mounted(i) || focused == Some(i) || pinned_rows.contains(&i));

            let keep_flat = window_unchanged
                .then(|| self.memo_reuse.flattened_lists.get(&rows.id.get()))
                .flatten()
                .map(|f| (rows.id.get(), f.inherited, f.hover_within));
            let pinned_tops = v.pinned_headers.map(|&h| v.pad_top + (v.item_offset(h) - v.layout_origin) as f32);
            let grid_col_style = if v.is_grid() { remount_grid_col_style(v) } else { None };
            plans.push(Plan::List(ListPlan {
                path: path.to_owned(),
                old_list_idx,
                range: v.range.clone(),
                grid_cols: if v.is_col_windowed() { v.grid_cols } else { 0 },
                col_range: v.col_range.clone(),
                grid_col_style,
                pinned_headers: v.pinned_headers.clone(),
                pinned_tops,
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
        if !self.virtual_items.is_empty()
            && self.plan_virtual_items_remounts(&mut plan_scratch.eligible_items, &mut skipped, &mut plans, is_retry)
        {
            had_eligible = true;
        }
        drop(plan_scratch);
        if plans.is_empty() && !had_eligible {
            return self.remount_fallback();
        }
        if plans.len() > 1 {
            let tree = &*self.tree;
            rune_core::sort::small_sort_unstable_by(
                &mut plans,
                |a, b| cmp_preorder(tree, a.old_idx(), b.old_idx()) == Ordering::Less,
            );
        }

        // If an outer list unmounts a row containing a nested virtual list (planned or skipped),
        // fall back to a full rebuild so pruning and exits tear down the nested list cleanly.
        if (plans.len() > 1 || !skipped.indices.is_empty())
            && self.has_unmounted_nested_virtual(&plans, &skipped)
        {
            return self.remount_fallback();
        }

        // Scroll-only remount bypasses `relocate_portals`: fall back to a full rebuild whenever
        // any leaving or rebuilt row/item owns a portal, hosts an `OverlayTarget`, or is referenced
        // as the logical owner of a mounted portal root.
        let drops_portal = {
            let tree = &*self.tree;
            let mut portal_owners: Option<Vec<&str>> = None;
            let mut drops = false;
            'portal: for plan in &plans {
                match plan {
                    Plan::List(plan) => {
                        let keys = &self.virtuals[&plan.path].keys;
                        for (key, &rs) in &plan.mounted_rows {
                            let stays = plan.mounted_indices().any(|row_i| {
                                &keys[row_i] == key && plan.can_reuse_row(tree, self.layout, key, row_i)
                            });
                            if !stays && subtree_has_portal(tree, &mut portal_owners, rs) {
                                drops = true;
                                break 'portal;
                            }
                        }
                    }
                    Plan::Items(plan) => {
                        if items_plan_drops_portal(tree, self.layout, plan, &mut portal_owners) {
                            drops = true;
                            break 'portal;
                        }
                    }
                }
            }
            drops
        };
        if drops_portal {
            return self.remount_fallback();
        }

        // Staying keyed rows/items keep their exact slots, paths, and subtrees in place, so mounted
        // `RetainedRegion`s inside staying reused rows stay valid in `RetainedRegistry` even when
        // rows enter or leave above them. Fall back to a full rebuild whenever any mounted
        // `RetainedRegion` under a planned list or `virtual_items` container sits outside a staying
        // reused row/item (so leaving regions disconnect cleanly). Entering rows with a
        // `RetainedRegion` are caught below by `Measurement::may_have_retained_in` and
        // `replayed.retained_seen`.
        if !self.retained.path_to_id.is_empty()
            && let Some(blocked_path) = self.retained_remount_blocker(&plans)
        {
            return self.remount_fallback_blocked(blocked_path);
        }

        // Filter `virtual_inputs` after all untouched (ineligible or unchanged) lists and
        // `virtual_items` containers have been classified so their offscreen focused inputs stay
        // preserved while dirty lists rebuild theirs below.
        if skipped.lists.is_empty() && skipped.items.is_empty() {
            self.virtual_inputs.clear();
            *self.virtual_focus = None;
        } else {
            self.retain_skipped_virtual_focus(&skipped);
        }

        self.apply_remount_plan(text, boundary_env, plans, &skipped, allow_retry_preserve)
    }
}

#[derive(Default)]
struct RemountPlanScratch {
    ordered_virtuals: Vec<(usize, String)>,
    eligible_items: HashSet<String>,
}

impl ScratchBuf for RemountPlanScratch {
    #[inline]
    fn clear(&mut self) {
        clear_ordered_paths(&mut self.ordered_virtuals);
        self.eligible_items.clear();
    }
    fn cap(&mut self) {
        shrink_ordered_paths(&mut self.ordered_virtuals, 16, 128);
        clear_shrink_set(&mut self.eligible_items, 32);
    }
    fn trim(&mut self) {
        shrink_ordered_paths(&mut self.ordered_virtuals, 4, 64);
        clear_shrink_set(&mut self.eligible_items, 8);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        ordered_paths_bytes(&self.ordered_virtuals)
            .saturating_add(set_cap_bytes(&self.eligible_items))
    }
}

#[derive(Default)]
pub(super) struct RemountApplyScratch {
    pub(super) kept_rows: HashSet<u64>,
    pub(super) relayout_text: Vec<usize>,
    pub(super) protected_roles: Vec<u8>,
    pub(super) dirty_slots: Vec<SlotId>,
    pub(super) staying_slots: HashSet<usize>,
}

impl ScratchBuf for RemountApplyScratch {
    #[inline]
    fn clear(&mut self) {
        self.kept_rows.clear();
        self.relayout_text.clear();
        self.protected_roles.clear();
        self.dirty_slots.clear();
        self.staying_slots.clear();
    }
    fn cap(&mut self) {
        clear_shrink_set(&mut self.kept_rows, 256);
        shrink_clear(&mut self.relayout_text, 128);
        shrink_clear(&mut self.protected_roles, 4096);
        shrink_clear(&mut self.dirty_slots, 256);
        clear_shrink_set(&mut self.staying_slots, 256);
    }
    fn trim(&mut self) {
        clear_shrink_set(&mut self.kept_rows, 32);
        shrink_clear(&mut self.relayout_text, 16);
        shrink_clear(&mut self.protected_roles, 256);
        shrink_clear(&mut self.dirty_slots, 32);
        clear_shrink_set(&mut self.staying_slots, 32);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        set_cap_bytes(&self.kept_rows)
            .saturating_add(vec_cap_bytes(&self.relayout_text))
            .saturating_add(vec_cap_bytes(&self.protected_roles))
            .saturating_add(vec_cap_bytes(&self.dirty_slots))
            .saturating_add(set_cap_bytes(&self.staying_slots))
    }
}

rune_core::tls::thread_local! {
    static REMOUNT_PLAN_SCRATCH: RefCell<ScratchSlot<RemountPlanScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
    static REMOUNT_APPLY_SCRATCH: RefCell<ScratchSlot<RemountApplyScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_remount_plan_scratch() { rest_slot(&REMOUNT_PLAN_SCRATCH); }
fn trim_remount_plan_scratch() { trim_slot(&REMOUNT_PLAN_SCRATCH); }
fn rest_remount_apply_scratch() { rest_slot(&REMOUNT_APPLY_SCRATCH); }
fn trim_remount_apply_scratch() { trim_slot(&REMOUNT_APPLY_SCRATCH); }

#[inline]
fn take_remount_plan_scratch() -> ScratchGuard<RemountPlanScratch> {
    take_slot(&REMOUNT_PLAN_SCRATCH, rest_remount_plan_scratch, trim_remount_plan_scratch)
}

#[inline]
pub(super) fn take_remount_apply_scratch() -> ScratchGuard<RemountApplyScratch> {
    take_slot(&REMOUNT_APPLY_SCRATCH, rest_remount_apply_scratch, trim_remount_apply_scratch)
}

impl Measurement<'_> {
    #[cold]
    #[inline(never)]
    pub(super) fn remount_fallback(&mut self) -> RemountOutcome {
        self.virtual_items.clear_staged();
        self.recycle_all_scratch();
        RemountOutcome::Fallback
    }

    #[cold]
    #[inline(never)]
    pub(super) fn remount_fallback_blocked(&mut self, path: String) -> RemountOutcome {
        self.virtual_items.clear_staged();
        self.recycle_all_scratch();
        RemountOutcome::FallbackBlocked(path, eligibility::RemountBlocker::ContainsRetained)
    }
}

#[cfg(any(test, feature = "test-helpers"))]
impl<S: 'static> Runtime<S> {
    /// Runs one remount pass on its own and says whether it fell back, so a test can read what
    /// the fallback left in the lists before the full rebuild that follows it fills them again.
    #[doc(hidden)] pub fn remount_falls_back(&mut self) -> bool {
        let (core, app) = self.split_mut();
        let (m, text) = core.measurement(&app, true);
        matches!(
            m.remount_virtuals(text, RemountBoundaryEnv::default(), false),
            RemountOutcome::Fallback | RemountOutcome::FallbackBlocked(..)
        )
    }
}
