//! Selects the virtual row window and applies the scroll adjustment that keeps its anchor.

mod cold;
mod prefix;

use super::scroll_ctx::exact_need_for_virtual;
use super::*;

struct ExtendPrefixInput<'a> {
    rows: &'a crate::el::virtual_rows::RowSource,
    keys_trusted: bool,
    prefix_target: Option<usize>,
    frame0_prefix_cap: Option<usize>,
    restored: bool,
    force_all: bool,
    has_version: bool,
    target_grid_cols: usize,
    target_full_rows: &'a Option<std::rc::Rc<[crate::el::virtual_list::GridFullRow]>>,
    probed_prefix: Option<usize>,
    anchor_offset: Option<f64>,
}

struct SpliceKeysInput<'a> {
    el: &'a El,
    rows: &'a crate::el::virtual_rows::RowSource,
    tx: &'a Tx,
    list: Option<usize>,
    anchor_offset: Option<f64>,
    prefix_invariant: bool,
    probed_prefix: Option<usize>,
}

#[cold] #[inline(never)]
fn force_all_window(v: &mut crate::el::virtual_list::VirtualList) {
    v.range = 0..v.keys.len(); v.before = 0.0; v.after = 0.0; v.before_f64 = 0.0; v.after_f64 = 0.0;
    v.layout_origin = 0.0; v.tail_omitted = 0.0; v.pinned_headers.clear(); v.reset_col_window();
}

#[cold] #[inline(never)]
fn skip_anchor_on_reorder(
    tree: &types::TreeState, list: Option<usize>, tx: &Tx, reduced_motion: bool, anchor_offset: Option<f64>, same_len: bool,
) -> bool {
    let slides = !tx.commit.snaps() && !tx.commit.lands() && !tx.relayout && !reduced_motion;
    anchor_offset.is_some() && same_len
        && (slides || list.is_some_and(|li| tree.children(li).any(|c| tree.is_present(c) && tree.node(c).vis.offset != [0.0; 2])))
}

impl Measurement<'_> {
    /// The last commit's node at `path`.
    #[doc(hidden)] pub fn committed_node(&self, path: &str) -> Option<usize> {
        // The index can describe a retried pass's nodes rather than the last commit's: check.
        let id = *self.tree.path_ids.get(path)?;
        let at = self.tree.node_index.get(&id).filter(|&i| self.tree.get_node(i).is_some_and(|n| n.id == id));
        at.or_else(|| self.tree.find_slot(|n| n.path == path))
    }

    #[cold]
    #[inline(never)]
    fn try_extend_window_prefix(
        &mut self,
        path: &str,
        input: ExtendPrefixInput<'_>,
    ) -> Option<Option<(crate::el::virtual_list::RowKey, f64)>> {
        let state = self.app.states_ref();
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let target = if input.keys_trusted {
            input.prefix_target.filter(|&t| t > v.keys.len())?
        } else if let Some(t) = input.prefix_target.filter(|&t| t > v.keys.len())
            && input.frame0_prefix_cap.is_none()
            && !input.restored
            && !input.force_all
            && input.has_version
            && v.grid_cols == input.target_grid_cols
            && v.grid_full_rows == *input.target_full_rows
        {
            let matched = input.probed_prefix.unwrap_or_else(|| input.rows.common_prefix_len(state, &v.keys));
            if matched != v.keys.len() { return None; }
            t
        } else if input.frame0_prefix_cap.is_none()
            && !input.restored
            && !input.force_all
            && !self.state_unchanged
            && !input.has_version
            && v.keys.len() < input.rows.count
            && v.grid_cols == input.target_grid_cols
            && v.grid_full_rows == *input.target_full_rows
        {
            let matched = input.probed_prefix.unwrap_or_else(|| input.rows.common_prefix_len(state, &v.keys));
            if matched != v.keys.len() { return None; }
            input.rows.count
        } else {
            return None;
        };
        if let Some(undo) = self.splice_undo.as_mut() { undo.promote_full(path, v); }
        let anchor = prefix::prefix_anchor(v, input.anchor_offset);
        let renamed = v.extend_prefix_to_with_source(target, input.rows, state);
        if !input.keys_trusted { v.keys_gen = v.keys_gen.wrapping_add(1); }
        self.key_diagnostics.record_virtual_duplicates(path, v.keys.len(), &renamed);
        Some(anchor)
    }

    #[cold]
    #[inline(never)]
    fn try_splice_window_keys(
        &mut self,
        path: &str,
        input: SpliceKeysInput<'_>,
    ) -> (Option<Option<(crate::el::virtual_list::RowKey, f64)>>, Option<crate::el::virtual_list::RowKey>, usize) {
        let state = self.app.states_ref();
        let v = self.virtuals.get_mut(path).expect("inserted above");
        // When `virtual_rows_append_only` bumps `version` without an invariant prefix version,
        // probe the tail key first so non-suffix-preserving edits fail closed to full collection
        // without re-reading the tail key, while prepends still take the bounded splice path.
        if input.el.cold.virtual_rows_append_only && !input.prefix_invariant {
            if input.rows.count <= v.keys.len() {
                return (None, None, 0);
            }
            if let Some(last) = input.rows.key_mismatch(state, input.rows.count - 1, v.keys[v.keys.len() - 1].as_str()) {
                return (None, Some(crate::el::virtual_list::RowKey::from(last)), 0);
            }
        }
        let prefix = input.probed_prefix.unwrap_or_else(|| input.rows.common_prefix_len(state, &v.keys));
        let suffix = input.rows.common_suffix_len(state, &v.keys, prefix);
        let old_hi = v.keys.len() - suffix;
        let new_hi = input.rows.count - suffix;
        let old_mid = old_hi - prefix;
        let new_mid = new_hi - prefix;
        let max_len = v.keys.len().max(input.rows.count);
        if (prefix == 0 && suffix == 0) || old_mid.saturating_add(new_mid) > (max_len / 4).max(64) {
            return (None, None, 0);
        }
        let skip_anchor_on_reorder = skip_anchor_on_reorder(
            &self.tree, input.list, input.tx, self.reduced_motion, input.anchor_offset,
            input.rows.count == v.keys.len(),
        );
        if let Some(undo) = self.splice_undo.as_mut() { undo.promote_full(path, v); }
        let mut mid_keys = v.take_splice_mid_keys();
        input.rows.collect_keys_range_into(state, prefix..new_hi, &mut mid_keys);
        let (recent_virtuals, committing) = (&mut *self.recent_virtuals, self.committing);
        let res = v.try_splice_rekey_with_buf(
            prefix..old_hi, &mut mid_keys, self.commits, input.anchor_offset, skip_anchor_on_reorder,
            |dropped_key| {
                if committing {
                    recent_virtuals.note_dropped_row(path, dropped_key);
                }
            },
        );
        v.return_splice_mid_keys(mid_keys);
        let prepended = if res.is_some() && prefix == 0 && old_hi == 0 && new_mid > 0 { new_mid } else { 0 };
        (res, None, prepended)
    }

    /// Picks the rows virtual list `el` at `path` mounts, updating its `VirtualList`, the scroll
    /// offset its anchor keeps and the rows it culls. Reads `el` only: the caller applies the
    /// padding, the renamed keys and the rows.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn window(&mut self, el: &El, path: &str, estimate: f32, scroll: AxisScrollCtx<'_>, el_bound_w: f32, tx: &Tx, force_all: bool, flow: crate::el::Flow) -> Window {
        let grid_spec = el.cold.virtual_grid.filter(|g| g.is_active());
        let horizontal = crate::el::virtual_list::resolve_horizontal(el, scroll.effective_axes());
        let (has_scroll, scroll_ctx) = scroll.resolve_for_window(path, horizontal, self.viewport, &mut self.key_diagnostics.warnings);
        let ScrollCtx { path: scroll_path, sticky, bound_w: scroll_bound_w, bound: scroll_bound, nested, no_anchor: scroll_no_anchor, anchor_off_top: scroll_anchor_off_top, enclosing_growth, .. } = scroll_ctx;
        let old_scroll = self.tree.path_ids.get(scroll_path).and_then(|id| self.scrolls.get(id));
        let kept = self.scroll_requests.keeps().any(|k| k.viewport == scroll_path);
        let pinned = !horizontal
            && sticky && (tx.commit.pins_bottom() || (!kept && old_scroll.is_none_or(|s| s.pinned())));
        let has_old_scroll = old_scroll.is_some();
        let raw_scroll_offset = if horizontal {
            old_scroll.map_or(0.0, |s| s.x.offset)
        } else {
            old_scroll.map_or(0.0, |s| s.offset)
        };
        let scroll_vel = if self.pass.trusts_estimates() {
            virtual_list::window::scroll_axis_velocity(old_scroll, horizontal)
        } else {
            0.0
        };
        // A new viewport has no size yet: its bound from the tree, else the window's.
        let first = if horizontal {
            if scroll_bound_w.is_finite() { scroll_bound_w } else { self.viewport.0 }
        } else if scroll_bound.is_finite() {
            scroll_bound
        } else {
            self.viewport.1
        };
        let prev_scroll = has_scroll.then(|| self.committed_node(scroll_path)).flatten();
        let prev_scroll_hidden = prev_scroll.is_some_and(|i| self.tree.node(i).hidden());
        let extent = match prev_scroll {
            Some(i) if !self.tree.node(i).hidden() => {
                let g = self.prev_geom(self.layout);
                let (old, root_old) = if horizontal {
                    (g.w(self.tree.node(i)), self.tree.root_slot().map(|r| g.w(self.tree.node(r))))
                } else {
                    (g.h(self.tree.node(i)), self.tree.root_slot().map(|r| g.h(self.tree.node(r))))
                };
                // A viewport filling the old window follows its new bound on resize. Picking
                // rows for the old extent first can require running the entire view twice.
                if tx.relayout && root_old == Some(old) { first } else { old }
            }
            _ => first,
        };
        let list = self.committed_node(path);
        let is_rtl = flow == crate::el::Flow::Rtl
            || scroll_ctx.rtl
            || matches!(el.style.flex_direction(), FlexDirection::RowReverse | FlexDirection::ColumnReverse);
        let grid_x_pre = if grid_spec.is_some() {
            cold::resolve_grid_x(self, el, cold::GridXInput {
                horizontal, has_scroll, is_rtl, scroll_ctx, scroll_x: scroll.x, relayout: tx.relayout,
            })
        } else {
            cold::DISABLED_GRID_X
        };
        let park_env = keeps::park_env(self);
        let restored = keeps::ensure_virtual(self, path, horizontal, park_env);
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let prev_col_range = v.col_range.clone();
        let prev_col_pad = (v.pad_left_grid.to_bits(), v.pad_right_grid.to_bits());
        let prev_grid = grid_spec.is_some().then(|| cold::GridColSnapshot::capture(v));
        let mut col_sx_changed = false;
        let exact_extent = if horizontal { scroll_ctx.exact_w } else { scroll_ctx.exact_h };
        let restored_viewport = if prev_scroll.is_none() {
            cold::restored_viewport(v, horizontal, exact_extent, park_env, first, self.viewport)
        } else {
            None
        };
        let inherited_whole_rows = scroll.in_whole_rows
            && el.cold.growth.is_some() && !el.style.no_whole_rows()
            && el.cold.above.is_none() && el.cold.scroll.is_none()
            && el.style.display() == Display::Flex
            && el.style.flex_direction() == FlexDirection::Column
            && el.style.flex_wrap() == FlexWrap::NoWrap;
        let whole_rows = !horizontal && grid_spec.is_none() && (el.style.whole_rows_column() || inherited_whole_rows);
        let estimate = if whole_rows { (estimate + 0.5).floor() } else { estimate };
        if v.scroll_path != scroll_path {
            v.scroll_path.clear();
            v.scroll_path.push_str(scroll_path);
        }
        // A retry keeps the viewport the last pass measured; `self.tree` is the last commit's.
        // While hidden, preserve the last measured non-zero viewport instead of clamping to `0`.
        if self.pass.trusts_estimates() && !(prev_scroll_hidden && v.viewport > 0.0) {
            v.viewport = restored_viewport.unwrap_or(extent);
        }
        v.horizontal = horizontal;
        let el_pad = el.style.padding();
        if horizontal {
            cold::apply_horizontal_padding(v, el_pad);
        } else {
            v.pad_top = el_pad.top.resolve_to_option(None).expect("virtual stack padding must be in points");
            v.pad_bottom = el_pad.bottom.resolve_to_option(None).expect("virtual stack padding must be in points");
            v.pad_left = el_pad.left.resolve_to_option(None).unwrap_or(0.0);
            v.pad_right = el_pad.right.resolve_to_option(None).unwrap_or(0.0);
        }
        let prev_full_row_w = v.grid_full_row_width();
        let (target_grid_cols, target_full_rows, v) = if let Some(gs) = grid_spec {
            let out = self.configure_grid(path, el, cold::GridSetupInput {
                gs, list, el_bound_w, scroll_bound_w, relayout: tx.relayout, grid_x_pre,
            });
            col_sx_changed = out.col_sx_changed;
            (out.cols, out.full_rows, self.virtuals.get_mut(path).expect("inserted above"))
        } else {
            let next_gap = if horizontal {
                crate::el::virtual_list::gap_x(&el.style)
            } else {
                crate::el::virtual_list::gap_y(&el.style)
            };
            if let Some(undo) = self.splice_undo.as_mut() && v.gap_val() != next_gap {
                undo.promote_full(path, v);
            }
            v.set_gap(next_gap);
            v.grid_cell_w = 0.0; v.grid_col_gap = 0.0; v.grid_fixed_cols = None;
            v.grid_measured_width = None; v.grid_avail_w = 0.0; v.grid_col_window_ok = false;
            v.set_grid_scroll_x_path(None); v.grid_viewport_w = 0.0; v.grid_left = 0.0;
            if v.keys.is_empty() {
                v.grid_cols = 0; v.grid_full_rows = None; v.col_range = 0..0;
                v.pad_left_grid = 0.0; v.pad_right_grid = 0.0;
            }
            (0, None, v)
        };
        v.nested = nested;
        let next_sole = has_scroll && scroll_ctx.sole_child && el.cold.scroll.is_none();
        let sole_changed = v.sole_scroll_child != next_sole;
        v.sole_scroll_child = next_sole;
        v.no_anchor = el.cold.scroll_edges.no_anchor || scroll_no_anchor;
        v.anchor_off_top = !v.no_anchor && (el.cold.scroll_edges.anchor_off_top() || scroll_anchor_off_top);
        v.selection.skip_eager_selection = el.cold.virtual_selection_skip_eager;
        v.reveal_selected_enabled = el.cold.focus.reveal_selected;
        let overscan_changed = v.set_overscan(el.cold.virtual_overscan);
        if self.pass.trusts_estimates() {
            v.set_scroll_vel(scroll_vel);
        }
        let keep_changed = v.set_keep_mounted_up_to(el.cold.virtual_keep_mounted_up_to);
        v.initial_quiet_prefix = el.cold.virtual_initial_quiet_prefix;
        let fill_changed = v.set_fill_mode(el.cold.virtual_fill);
        let sticky_changed = v.set_sticky_headers(el.cold.virtual_sticky_headers.clone());
        v.set_visible_inset(el.cold.virtual_visible_inset);
        // The viewport's own pin moves its offset; the list windows where that leaves it.
        let held = pinned;
        let prior_list_extent = v.extent();
        let (mut offset, mut pinned) = virtual_list::enclosing_growth::locate_prelayout(
            enclosing_growth, path, list, prev_scroll, prior_list_extent, self.pass.trusts_estimates(),
            &self.tree, self.tree.prev_geom(self.layout), self.motion, self.virtuals,
            raw_scroll_offset, held, tx, self.commits == 0, self.reduced_motion, self.viewport,
        );
        let top_known = list.is_some() || !self.pass.trusts_estimates();
        let can_anchor = nested_anchor::list_may_own_anchor(self.virtuals, path, top_known, raw_scroll_offset);
        let has_pending_scroll_request = prefix::has_pending_scroll_request(self, scroll_path, tx);
        let app = self.app;
        let state = app.states_ref();
        let mut v = self.virtuals.get_mut(path).expect("inserted above");
        let source = el.cold.virtual_rows.as_deref();
        if source.is_some() {
            assert!(el.children.is_empty(), "`.virtual_rows(..)` at {path:?} builds its own rows; it takes no children");
        }
        v.indexed = source.is_some();
        v.set_pos = el.cold.virtual_row_set_pos.clone();
        v.row_labels = el.cold.virtual_row_labels.clone();
        v.eager_set_items = (source.is_none() && v.set_pos.is_none())
            .then(|| crate::el::virtual_rows::EagerSetItems::from_children(&el.children));
        #[cfg(debug_assertions)]
        { v.append_source = el.cold.virtual_append_source; }
        let version = el.cold.virtual_rows_version.filter(|_| source.is_some());
        let prev_version = v.keys_version;
        let prefix_version = el.cold.virtual_rows_prefix_version.filter(|_| source.is_some());
        let prev_prefix_version = v.keys_prefix_version;
        let evicted = source.and_then(|r| r.evicted);
        let prev_evicted = v.keys_evicted;
        let evicted_unchanged = evicted == prev_evicted;
        let evicted_delta = match (evicted, prev_evicted) {
            (Some((s, c)), Some((ps, pc))) if s == ps && c > pc => usize::try_from(c - pc).ok(),
            _ => None,
        };
        let full_virtual_window = tx.cold.as_deref().is_some_and(|c| c.full_virtual_window);
        let eager_fill = full_virtual_window || v.fill_mode() == crate::el::VirtualFill::Eager;
        let prev_prefix_total = v.prefix_bootstrap.as_ref().map(|p| p.total_items);
        let prev_append_probes = v.prefix_bootstrap.as_ref().and_then(|p| p.append_probes.clone());
        let selected_row = el.cold.focus.selected_row.as_ref().and_then(|s| s.as_deref());
        let (frame0_prefix_cap, keep_prefix_target) = match source {
            Some(rows) => {
                let ctx = prefix::PrefixContext {
                    commits: self.commits, committing: self.committing, state_unchanged: self.state_unchanged,
                    hold_windows: self.hold_windows,
                    pass: self.pass, focused: self.focused, path, el, v, rows, estimate, offset,
                    raw_scroll_offset, target_grid_cols, has_target_full_rows: target_full_rows.is_some(),
                    restored, pinned, held, force_all, eager_fill, is_rtl,
                    resize_proportion: scroll_ctx.resize_proportion, has_pending_scroll_request,
                    prev_prefix_total, version, prev_version, selected_row,
                };
                let f0 = prefix::frame0_prefix_cap(&ctx);
                let keep = evicted_unchanged.then(|| prefix::keep_prefix_target(&ctx, f0.is_some())).flatten();
                (f0, keep)
            }
            None => (None, None),
        };
        let prefix_target = frame0_prefix_cap.or(keep_prefix_target);
        let keys_trusted = evicted_unchanged
            && ((!restored
                && (self.state_unchanged
                    || (frame0_prefix_cap.is_some() && !self.pass.trusts_estimates())))
                || (version.is_some() && version == prev_version));
        let can_evict_append = evicted_delta.is_some() && frame0_prefix_cap.is_none()
            && el.cold.virtual_rows_append_only && v.grid_cols == 0 && !v.keys.is_empty();
        let mut probed_prefix: Option<usize> = None;
        let same = match source {
            Some(rows) => {
                let target_count = prefix_target.unwrap_or(rows.count);
                let logical_matches = prev_prefix_total.is_none_or(|total| total == rows.count);
                if target_count != v.keys.len() || !logical_matches || can_evict_append {
                    false
                } else if keys_trusted {
                    true
                } else {
                    let prefix = rows.common_prefix_len(state, &v.keys).min(target_count);
                    if prefix == target_count { true } else { probed_prefix = Some(prefix); false }
                }
            }
            None => v.same_keys(el.children.iter().map(|c| c.key.as_deref())),
        };
        v.keys_version = version;
        v.keys_prefix_version = prefix_version;
        v.keys_evicted = evicted;
        let prev_len = v.logical_item_count();
        let anchor_offset = (!held && !pinned && !v.passed() && can_anchor).then_some(offset);
        let prefix_extended = if !same
            && evicted_unchanged
            && !v.keys.is_empty()
            && v.has_unhydrated_prefix()
            && let Some(rows) = source
            && prev_prefix_total == Some(rows.count)
        {
            let res = self.try_extend_window_prefix(path, ExtendPrefixInput {
                rows, keys_trusted, prefix_target, frame0_prefix_cap, restored, force_all,
                has_version: version.is_some(), target_grid_cols, target_full_rows: &target_full_rows,
                probed_prefix, anchor_offset,
            });
            v = self.virtuals.get_mut(path).expect("inserted above");
            res
        } else {
            None
        };
        let had_prefix_extended = prefix_extended.is_some();
        let prefix_invariant = evicted_unchanged
            && (version == prev_version
                || (prefix_version.is_some() && prefix_version == prev_prefix_version));
        let appended = source
            .filter(|_| {
                frame0_prefix_cap.is_none()
                    && prefix_extended.is_none()
                    && el.cold.virtual_rows_append_only
                    && prefix_invariant
            })
            .and_then(|rows| {
                if (v.grid_cols > 0 || v.has_unhydrated_prefix())
                    && let Some(undo) = self.splice_undo.as_mut()
                {
                    undo.promote_full(path, v);
                }
                v.try_append_rows(path, rows, state, self.commits, anchor_offset)
            });
        let evicted_appended = source
            .filter(|_| can_evict_append && prefix_extended.is_none() && appended.is_none())
            .and_then(|rows| prefix::try_evict_append(
                v, path, el, rows, state, evicted_delta?, self.commits, self.committing,
                anchor_offset, &mut self.splice_undo, &mut *self.recent_virtuals,
            ));
        let appended_from = appended.as_ref().map(|_| prev_len);
        let (spliced, prefetched_last, prepended) = if !same
            && frame0_prefix_cap.is_none()
            && prefix_extended.is_none()
            && appended.is_none()
            && evicted_appended.is_none()
            && !can_evict_append
            && !v.has_unhydrated_prefix()
            && v.grid_cols == 0
            && !v.keys.is_empty()
            && let Some(rows) = source
        {
            let res = self.try_splice_window_keys(path, SpliceKeysInput {
                el, rows, tx, list, anchor_offset, prefix_invariant, probed_prefix,
            });
            v = self.virtuals.get_mut(path).expect("inserted above");
            res
        } else {
            (None, None, 0)
        };
        let mut renamed_children = Vec::new();
        let anchor = if same {
            if held || pinned || v.passed() || !v.anchors_at(offset) || !can_anchor || (restored && !has_old_scroll) {
                None
            } else {
                v.first_visible(offset, |_| true)
            }
        } else if let Some(anchor) = prefix_extended.or(appended).or(evicted_appended).or(spliced) {
            anchor
        } else {
            let (anchor, renamed) = self.rebuild_window_keys(path, el, cold::RebuildKeysInput {
                source, frame0_prefix_cap, prefetched_last, list, anchor_offset, tx,
            });
            renamed_children = renamed;
            v = self.virtuals.get_mut(path).expect("inserted above");
            anchor
        };
        // Apply the new estimate, known heights and grid column count after finding the anchor
        // against the previous layout, so `anchor_delta` compensates the scroll offset for reflow.
        if let Some(undo) = self.splice_undo.as_mut()
            && (v.grid_cols != target_grid_cols || v.grid_full_rows != target_full_rows)
        {
            undo.promote_full(path, v);
        }
        let grid_cols_changed = v.set_grid_layout(target_grid_cols, target_full_rows)
            || crate::el::virtual_list::norm_f32_bits(v.grid_full_row_width())
                != crate::el::virtual_list::norm_f32_bits(prev_full_row_w);
        if let Some(undo) = self.splice_undo.as_mut() && v.estimate_val() != estimate {
            undo.promote_full(path, v);
        }
        v.set_estimate(estimate);
        let committed_cross = list.map(|li| {
            let g = self.tree.prev_geom(self.layout);
            if horizontal { g.h(self.tree.node(li)) } else { g.w(self.tree.node(li)) }
        });
        let heights_key = keeps::known_heights_key(park_env, el.cold.virtual_row_heights_version, whole_rows, horizontal, el_bound_w, scroll_bound_w, scroll_bound, committed_cross);
        let allow_skip = !restored && (self.state_unchanged || !self.pass.trusts_estimates());
        let exact_need = exact_need_for_virtual(v, path, scroll_path, tx, self.scroll_requests);
        let estimates_key = crate::el::virtual_list::KnownHeightsKey { version: el.cold.virtual_row_estimates_version, ..heights_key };
        if let Some(undo) = self.splice_undo.as_mut()
            && v.will_sync_touch_prefix(
                el.cold.virtual_row_heights.as_ref(), heights_key,
                el.cold.virtual_row_estimates.as_ref(), estimates_key,
                same, appended_from, allow_skip,
            )
        {
            undo.promote_full(path, v);
        }
        let (heights_changed, estimates_changed) = v.sync_extents_checked(
            el.cold.virtual_row_heights.as_ref(), heights_key,
            el.cold.virtual_row_estimates.as_ref(), estimates_key,
            state,
            crate::el::virtual_list::SyncContext {
                offset, pinned, anchor_key: anchor.as_ref().map(|(k, _)| k.as_str()),
                same_keys: same, appended_from, prepended, allow_unchanged_skip: allow_skip,
                force_eager: v.grid_cols > 0 || is_rtl || scroll_ctx.resize_proportion || force_all,
                allow_offscreen_step: !self.hold_windows && self.pass.trusts_estimates(),
                exact_need,
            },
        );
        let prefix_bootstrapped = (frame0_prefix_cap.is_some()
            || (keep_prefix_target.is_some() && (same || had_prefix_extended)))
            && !force_all
            && source.is_some_and(|rows| v.keys.len() < rows.count);
        v.prefix_bootstrap = if prefix_bootstrapped && let Some(rows) = source {
            Some(prefix::build_prefix_bootstrap(
                v, rows, state, estimate, el.cold.virtual_rows_append_only, prev_prefix_total, prev_append_probes.filter(|_| version == prev_version),
            ))
        } else {
            None
        };
        let (post_offset, post_pinned) = virtual_list::enclosing_growth::locate_prelayout(
            enclosing_growth, path, list, prev_scroll, prior_list_extent, self.pass.trusts_estimates(),
            &self.tree, self.tree.prev_geom(self.layout), self.motion, self.virtuals,
            raw_scroll_offset, held, tx, self.commits == 0, self.reduced_motion, self.viewport,
        );
        let mut v = self.virtuals.get_mut(path).expect("inserted above");
        offset = post_offset;
        pinned = post_pinned;
        if held || !can_anchor {
            v.anchor = None;
            v.anchor_offset = None;
        } else {
            v.anchor = anchor;
        }
        let owned = self.scroll_requests.owns(scroll_path);
        let anchor_owned = self.scroll_requests.owns_anchor(scroll_path);
        let rescaled = if !self.resize_proportions.is_empty() {
            let ok = self.predict_resize_proportion(path, &mut offset, cold::ResizePredictInput {
                scroll_path, scroll_ctx, list, heights_changed, held, owned, tx,
            });
            v = self.virtuals.get_mut(path).expect("inserted above");
            ok
        } else {
            false
        };
        if !rescaled {
            let delta = if held || anchor_owned { 0.0 } else { v.anchor_delta() };
            offset = (offset + delta).max(0.0);
            if !held && !anchor_owned && let Some(&scroll_id) = self.tree.path_ids.get(scroll_path) {
                let before = self.scrolls.get(&scroll_id).map_or(0.0, |st| st.offset);
                scroll_offset::shift_scroll_anchor(self.scrolls, self.touch_scroll, scroll_id, horizontal, delta, scroll_ctx.overscroll(horizontal));
                if !horizontal && let Some(st) = self.scrolls.get(&scroll_id) {
                    self.resize_proportions.note_anchor_shift(scroll_id, st.offset - before);
                }
            }
        }
        let shown = std::mem::take(&mut v.shown);
        // Keep early retries on fresh windows viewport-first so viewport-height discovery or modest
        // row-height overestimates do not dump full overscan on Frame 1; later retries widen before Forced.
        let self_covered_retry = matches!(self.pass, Pass::Retry { .. })
            && !v.range.is_empty()
            && !v.viewport_uncovered(offset, pinned);
        let spreads = (self.pass.spreads_rows() || self_covered_retry) && !eager_fill;
        let budgets_fresh_retry = (matches!(self.pass, Pass::Retry { n: ..=4 }) || self_covered_retry) && !eager_fill;
        let fresh_window = (shown.is_empty() || restored || v.replaced_view())
            && (!pinned || v.fill_mode() == crate::el::VirtualFill::Lazy || tx.commit.lands() || self.commits > 0);
        let settle_resized_retry = matches!(self.pass, Pass::Retry { .. })
            && !fresh_window
            && !v.has_deferred_overscan_fill();
        let budget = if held
            && self.commits == 0
            && !tx.commit.lands()
            && !eager_fill
            && v.fill_mode() != crate::el::VirtualFill::Lazy
            && !v.has_deferred_overscan_fill()
        {
            crate::el::virtual_list::SelectBudget::None
        } else {
            crate::el::virtual_list::SelectBudget::for_window(v.indexed, spreads, budgets_fresh_retry, rescaled, tx.relayout || settle_resized_retry, pinned, v.no_anchor || held, tx.commit.lands(), self.committing, force_all, fresh_window, v.has_deferred_overscan_fill(), v.fill_mode(), &shown)
        };
        // A live-only check's commit keeps the rows mounted now while they still cover the
        // viewport, as skipping the commit would: re-picking the overscan for a viewport that
        // changed since would build rows the handler had nothing to do with.
        let (col_geom_changed, grid_local_x, grid_needs_col) = match prev_grid {
            Some(snap) => cold::grid_col_needs(v, snap, &grid_x_pre, col_sx_changed),
            None => (false, 0.0, false),
        };
        let held_window = self.hold_windows && !restored && (same || had_prefix_extended) && !sole_changed && !overscan_changed && !keep_changed && !fill_changed && !sticky_changed && !grid_cols_changed && !col_geom_changed && !grid_needs_col && !heights_changed && !estimates_changed && self.pass.spreads_rows() && !force_all && !v.needs_mounted_window(offset, pinned);
        if held_window {
            v.hold(offset, pinned);
        } else {
            v.select_with(offset, pinned, budget, self.committing);
            if !force_all && !tx.commit.lands() && !self.reduced_motion {
                virtual_list::window::extend_for_active_growth_tree(
                    v, list, &self.tree, &self.tree.node_index, self.motion, offset, pinned,
                );
            }
        }
        if v.grid_cols > 0 {
            cold::update_grid_col_window(v, force_all, held_window, grid_local_x);
        } else {
            v.reset_col_window();
        }
        if held || !can_anchor {
            v.anchor = None;
            v.anchor_offset = None;
        }
        if force_all { force_all_window(v); }
        if let Some(motion) = self.motion { motion.launches().mount_destinations(path, v); }
        // Keys are unique, including any out-of-flow rows.
        for key in shown.iter().filter(|k| v.index_of(k).is_some_and(|i| !v.is_mounted(i))) {
            self.virtual_culled.insert(node_path(path, Some(key), 0));
        }
        v.shown = shown;
        let col_range_changed = v.col_range != prev_col_range
            || v.pad_left_grid.to_bits() != prev_col_pad.0
            || v.pad_right_grid.to_bits() != prev_col_pad.1;
        Window {
            same: same && !sticky_changed && !grid_cols_changed && !col_range_changed && !heights_changed && !estimates_changed,
            renamed: renamed_children,
            pad_start: v.pad_start() + v.taffy_before(),
            pad_end: v.pad_end() + v.taffy_after(),
            horizontal,
            grid_columns: grid_spec.map(|gs| (v.mounted_grid_cols(), gs.cell_w)),
        }
    }
}
