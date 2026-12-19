//! Selects the virtual row window and applies the scroll adjustment that keeps its anchor.

use super::scroll_ctx::{exact_need_for_virtual, warn_virtual_once};
use super::*;

impl Measurement<'_> {
    /// The last commit's node at `path`.
    #[doc(hidden)] pub fn committed_node(&self, path: &str) -> Option<usize> {
        // The index can describe a retried pass's nodes rather than the last commit's: check.
        let id = *self.path_ids.get(path)?;
        let at = self.node_index.get(&id).copied().filter(|&i| self.nodes.get(i).is_some_and(|n| n.id == id));
        at.or_else(|| self.nodes.iter().position(|n| n.path == path))
    }

    /// Picks the rows virtual list `el` at `path` mounts, updating its `VirtualList`, the scroll
    /// offset its anchor keeps and the rows it culls. Reads `el` only: the caller applies the
    /// padding, the renamed keys and the rows.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn window(&mut self, el: &El, path: &str, estimate: f32, scroll: AxisScrollCtx<'_>, el_bound_w: f32, tx: &Tx, force_all: bool, flow: crate::el::Flow) -> Window {
        let grid_spec = el.cold.virtual_grid.filter(|g| g.is_active());
        let horizontal = crate::el::virtual_list::resolve_horizontal(el, scroll.effective_axes());
        if !horizontal && grid_spec.is_none() {
            assert!(el.cold.growth.is_some(), "`.virtualize(..)` at {path:?} needs `.growth(GrowthSpec)` on the same element");
        }
        let (has_scroll, scroll_ctx) = scroll.resolve_for_window(path, horizontal, self.viewport, &mut self.key_diagnostics.warnings);
        let ScrollCtx { path: scroll_path, sticky, bound_w: scroll_bound_w, bound: scroll_bound, nested, no_anchor: scroll_no_anchor, anchor_off_top: scroll_anchor_off_top, enclosing_growth, .. } = scroll_ctx;
        let old_scroll = self.path_ids.get(scroll_path).and_then(|id| self.scrolls.get(id));
        let kept = self.scroll_requests.keeps().any(|k| k.viewport == scroll_path);
        let pinned = if horizontal {
            false
        } else {
            sticky && (tx.commit.pins_bottom() || (!kept && old_scroll.is_none_or(|s| s.pinned())))
        };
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
        let prev_scroll_hidden = prev_scroll.is_some_and(|i| self.nodes[i].hidden());
        let extent = match prev_scroll {
            Some(i) if !self.nodes[i].hidden() => {
                let g = types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes);
                let (old, root_old) = if horizontal {
                    (g.w(&self.nodes[i]), g.w(&self.nodes[0]))
                } else {
                    (g.h(&self.nodes[i]), g.h(&self.nodes[0]))
                };
                // A viewport filling the old window follows its new bound on resize. Picking
                // rows for the old extent first can require running the entire view twice.
                if tx.relayout && old == root_old { first } else { old }
            }
            _ => first,
        };
        let padding_req = |p: LengthPercentage| {
            p.resolve_to_option(None)
                .expect("virtual stack padding must be in points")
        };
        let padding_opt = |p: LengthPercentage| p.resolve_to_option(None).unwrap_or(0.0);
        let list = self.committed_node(path);
        let is_rtl = flow == crate::el::Flow::Rtl
            || scroll_ctx.rtl
            || matches!(
                el.style.flex_direction(),
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            );
        let grid_x_pre = scroll_ctx::resolve_grid_x_prelayout(
            self,
            el,
            grid_spec.is_some(),
            horizontal,
            has_scroll,
            is_rtl,
            scroll_ctx,
            scroll.x,
            tx.relayout,
        );
        let park_env = keeps::park_env(self);
        let restored = keeps::ensure_virtual(self, path, horizontal, park_env);
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let (prev_pad_l, prev_pad_r) = (v.pad_left, v.pad_right);
        let (prev_cell_w, prev_col_gap) = (v.grid_cell_w, v.grid_col_gap);
        let prev_col_range = v.col_range.clone();
        let prev_col_pad = (v.pad_left_grid.to_bits(), v.pad_right_grid.to_bits());
        let (prev_col_vp_w, prev_col_left, prev_col_ok) =
            (v.grid_viewport_w, v.grid_left, v.grid_col_window_ok);
        let mut col_sx_changed = false;
        let exact_extent = if horizontal { scroll_ctx.exact_w } else { scroll_ctx.exact_h };
        let restored_viewport = (prev_scroll.is_none()
            && exact_extent.is_none()
            && v.horizontal == horizontal
            && v.last_measured_viewport.is_finite()
            && v.last_measured_viewport > 0.0
            && v.measured_env() == Some(park_env))
            .then(|| {
                let win_extent = if horizontal { self.viewport.0 } else { self.viewport.1 };
                v.last_measured_viewport.min(first.min(win_extent))
            });
        let inherited_whole_rows = scroll.in_whole_rows
            && el.cold.growth.is_some()
            && el.cold.above.is_none()
            && el.cold.scroll.is_none()
            && el.style.display() == Display::Flex
            && el.style.flex_direction() == FlexDirection::Column
            && el.style.flex_wrap() == FlexWrap::NoWrap;
        let whole_rows = !horizontal
            && grid_spec.is_none()
            && (el.style.whole_rows_column() || inherited_whole_rows);
        let estimate = if whole_rows { (estimate + 0.5).floor() } else { estimate };
        if v.scroll_path != scroll_path {
            v.scroll_path.clear();
            v.scroll_path.push_str(scroll_path);
        }
        // A retry keeps the viewport the last pass measured; `self.nodes` is the last commit's.
        // While hidden, preserve the last measured non-zero viewport instead of clamping to `0`.
        if self.pass.trusts_estimates() && !(prev_scroll_hidden && v.viewport > 0.0) {
            v.viewport = restored_viewport.unwrap_or(extent);
        }
        v.horizontal = horizontal;
        let el_pad = el.style.padding();
        if horizontal {
            v.pad_top = padding_opt(el_pad.top);
            v.pad_bottom = padding_opt(el_pad.bottom);
            v.pad_left = padding_req(el_pad.left);
            v.pad_right = padding_req(el_pad.right);
        } else {
            v.pad_top = padding_req(el_pad.top);
            v.pad_bottom = padding_req(el_pad.bottom);
            v.pad_left = padding_opt(el_pad.left);
            v.pad_right = padding_opt(el_pad.right);
        }
        let prev_full_row_w = v.grid_full_row_width();
        let (target_grid_cols, target_full_rows) = if let Some(gs) = grid_spec {
            let (col_gap, row_gap) = crate::el::virtual_list::grid_gaps(&el.style);
            if let Some(undo) = self.splice_undo.as_mut()
                && v.gap_val() != row_gap
            {
                undo.promote_full(path, v);
            }
            v.set_gap(row_gap);
            v.grid_cell_w = gs.cell_w;
            v.grid_col_gap = col_gap;
            v.grid_fixed_cols = gs.cols;
            let avail_w = if !self.pass.trusts_estimates() && let Some(w) = v.grid_measured_width {
                w
            } else if !tx.relayout && let Some(li) = list && !self.nodes[li].hidden() && types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes).w(&self.nodes[li]) > 0.0 {
                types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes).w(&self.nodes[li])
            } else if el_bound_w.is_finite() {
                el_bound_w
            } else if scroll_bound_w.is_finite() {
                scroll_bound_w
            } else {
                self.viewport.0
            };
            v.grid_avail_w = avail_w;
            let cols = gs.cols_for_width(avail_w, v.pad_left, v.pad_right, col_gap);
            let full_rows = el.cold.virtual_grid_full_rows.clone();
            if v.keys.is_empty() {
                v.grid_cols = cols;
                v.grid_full_rows = full_rows.clone();
                v.col_range = 0..cols;
                v.pad_left_grid = 0.0;
                v.pad_right_grid = 0.0;
            }
            if grid_x_pre.ok {
                v.grid_col_window_ok = true;
                col_sx_changed = v.set_grid_scroll_x_path(grid_x_pre.ext_path);
                if self.pass.trusts_estimates() && !(grid_x_pre.prev_sx_hidden && v.grid_viewport_w > 0.0) {
                    v.grid_viewport_w = grid_x_pre.meas_w;
                }
                if self.pass.trusts_estimates() {
                    if let (Some(li), Some(sxi)) = (list, grid_x_pre.prev_sx)
                        && !self.nodes[li].hidden()
                        && !self.nodes[sxi].hidden()
                    {
                        v.grid_left = f64::from(self.nodes[li].target[0] - self.nodes[sxi].target[0]).max(0.0);
                    } else if list.is_none() {
                        v.grid_left = 0.0;
                    }
                }
            } else {
                v.grid_col_window_ok = false;
                col_sx_changed = v.set_grid_scroll_x_path(None);
                v.grid_viewport_w = 0.0;
                v.grid_left = 0.0;
            }
            (cols, full_rows)
        } else {
            let next_gap = if horizontal {
                crate::el::virtual_list::gap_x(&el.style)
            } else {
                crate::el::virtual_list::gap_y(&el.style)
            };
            if let Some(undo) = self.splice_undo.as_mut()
                && v.gap_val() != next_gap
            {
                undo.promote_full(path, v);
            }
            v.set_gap(next_gap);
            v.grid_cell_w = 0.0;
            v.grid_col_gap = 0.0;
            v.grid_fixed_cols = None;
            v.grid_measured_width = None;
            v.grid_avail_w = 0.0;
            v.grid_col_window_ok = false;
            v.set_grid_scroll_x_path(None);
            v.grid_viewport_w = 0.0;
            v.grid_left = 0.0;
            if v.keys.is_empty() {
                v.grid_cols = 0;
                v.grid_full_rows = None;
                v.col_range = 0..0;
                v.pad_left_grid = 0.0;
                v.pad_right_grid = 0.0;
            }
            (0, None)
        };
        v.nested = nested;
        let next_sole = has_scroll && scroll_ctx.sole_child && el.cold.scroll.is_none();
        let sole_changed = v.sole_scroll_child != next_sole;
        v.sole_scroll_child = next_sole;
        v.no_anchor = el.cold.scroll_edges.no_anchor || scroll_no_anchor;
        v.anchor_off_top = !v.no_anchor && (el.cold.scroll_edges.anchor_off_top() || scroll_anchor_off_top);
        v.selection.skip_eager_selection = el.cold.virtual_selection_skip_eager;
        let overscan_changed = v.set_overscan(el.cold.virtual_overscan);
        if self.pass.trusts_estimates() && v.overscan_override.is_none() {
            v.set_scroll_vel(scroll_vel);
        }
        let keep_changed = v.set_keep_mounted_up_to(el.cold.virtual_keep_mounted_up_to);
        let fill_changed = v.set_fill_mode(el.cold.virtual_fill);
        let sticky_changed = v.set_sticky_headers(el.cold.virtual_sticky_headers.clone());
        v.set_visible_inset(el.cold.virtual_visible_inset);
        // The viewport's own pin moves its offset; the list windows where that leaves it.
        let held = pinned;
        let prior_list_extent = v.extent();
        let (mut offset, mut pinned) = virtual_list::enclosing_growth::locate_prelayout(
            enclosing_growth, path, list, prev_scroll, prior_list_extent, self.pass.trusts_estimates(),
            self.nodes, self.path_ids, self.node_index, self.motion, self.virtuals, raw_scroll_offset, held,
            tx, self.commits == 0, self.reduced_motion, self.viewport,
        );
        let top_known = list.is_some() || !self.pass.trusts_estimates();
        let can_anchor = nested_anchor::list_may_own_anchor(self.virtuals, path, top_known, raw_scroll_offset);
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let source = el.cold.virtual_rows.as_ref();
        let state = self.app.states_ref();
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
        let full_virtual_window = tx.cold.as_deref().is_some_and(|c| c.full_virtual_window);
        let eager_fill = full_virtual_window || v.fill_mode() == crate::el::VirtualFill::Eager;
        let has_pending_scroll_request = self.scroll_requests.owns(scroll_path)
            || self.scroll_requests.reveals().any(|r| r.viewport == scroll_path)
            || tx.cold().is_some_and(|c| c.scrolls());
        let prev_prefix_total = v.prefix_bootstrap.as_ref().map(|p| p.total_items);
        let prev_append_probes = v.prefix_bootstrap.as_ref().and_then(|p| p.append_probes.clone());
        let frame0_prefix_cap = source.and_then(|rows| {
            let allow_pass = self.pass.spreads_rows()
                || (matches!(self.pass, Pass::Retry { n: ..=4 })
                    && !v.keys.is_empty()
                    && v.keys.len() < rows.count
                    && v.grid_cols == target_grid_cols
                    && !v.viewport_uncovered(offset, pinned));
            let eligible = self.commits == 0
                && self.committing
                && allow_pass
                && !restored
                && v.shown.is_empty()
                && !pinned
                && !held
                && offset == 0.0
                && raw_scroll_offset == 0.0
                && !force_all
                && !eager_fill
                && (v.keep_mounted_up_to == 0 || !v.keeps_all_mounted_for(rows.count))
                && !is_rtl
                && !scroll_ctx.resize_proportion
                && !has_pending_scroll_request
                && (!v.no_anchor || v.fill_mode() == crate::el::VirtualFill::Lazy)
                && el.cold.virtual_row_heights.is_none()
                && el.cold.virtual_row_estimates.is_none()
                && v.sticky_headers.is_none()
                && target_full_rows.is_none()
                && self.focused.is_none()
                && v.selection.pins.rows().is_empty()
                && el.cold.focus.selected_row.is_none();
            if !eligible {
                return None;
            }
            let cap = crate::el::virtual_rows::frame0_prefix_cap(
                rows.count,
                v.viewport,
                v.overscan_vp(),
                estimate,
                v.gap_val(),
                target_grid_cols,
            )?;
            if !self.pass.spreads_rows() {
                return (cap <= v.keys.len()).then_some(v.keys.len());
            }
            Some(cap)
        });
        let versioned_prefix_target = source.and_then(|rows| {
            let total = prev_prefix_total?;
            let keep_eligible = frame0_prefix_cap.is_none()
                && !self.state_unchanged
                && !restored
                && version.is_some()
                && version == prev_version
                && total == rows.count
                && !v.keys.is_empty()
                && v.keys.len() < rows.count
                && v.grid_cols == target_grid_cols
                && !pinned
                && !held
                && !force_all
                && !eager_fill
                && (v.keep_mounted_up_to == 0 || !v.keeps_all_mounted_for(rows.count))
                && !is_rtl
                && !scroll_ctx.resize_proportion
                && !has_pending_scroll_request
                && (!v.no_anchor || v.fill_mode() == crate::el::VirtualFill::Lazy)
                && el.cold.virtual_row_heights.is_none()
                && el.cold.virtual_row_estimates.is_none()
                && v.sticky_headers.is_none()
                && target_full_rows.is_none()
                && self.focused.is_none()
                && v.selection.pins.rows().is_empty()
                && el.cold.focus.selected_row.is_none();
            if !keep_eligible {
                return None;
            }
            let stride = (f64::from(estimate) + f64::from(v.gap_val())).max(1.0);
            let covered = f64::from(v.pad_start()) + v.prefix(v.row_count());
            let want_end = offset.max(0.0)
                + f64::from(v.viewport) * (1.0 + f64::from(v.overscan_vp().max(0.0)));
            let extra_rows = if want_end > covered {
                ((want_end - covered) / stride).ceil() as usize + 2
            } else {
                0
            };
            let cols = target_grid_cols.max(1);
            let needed = v.row_count().saturating_add(extra_rows).saturating_mul(cols);
            let target = v.keys.len().max(needed);
            (target < rows.count).then_some(target)
        });
        let mut probed_prefix: Option<usize> = None;
        let same = match source {
            Some(rows) => {
                let target_count = frame0_prefix_cap.or(versioned_prefix_target).unwrap_or(rows.count);
                let logical_matches = prev_prefix_total.is_none_or(|total| total == rows.count);
                if target_count != v.keys.len() || !logical_matches {
                    false
                } else if (!restored && self.state_unchanged)
                    || (version.is_some() && version == prev_version)
                {
                    true
                } else {
                    let prefix = rows.common_prefix_len(state, &v.keys).min(target_count);
                    if prefix == target_count {
                        true
                    } else {
                        probed_prefix = Some(prefix);
                        false
                    }
                }
            }
            None => v.same_keys(el.children.iter().map(|c| c.key.as_deref())),
        };
        v.keys_version = version;
        v.keys_prefix_version = prefix_version;
        let mut renamed_children = Vec::new();
        let prev_len = v.logical_item_count();
        let anchor_offset = (!held && !pinned && !v.passed() && can_anchor).then_some(offset);
        let prefix_extended = source
            .filter(|_| !same && frame0_prefix_cap.is_none())
            .and_then(|rows| {
                let target = versioned_prefix_target?;
                if target <= v.keys.len() {
                    return None;
                }
                if let Some(undo) = self.splice_undo.as_mut() {
                    undo.promote_full(path, v);
                }
                let extra = rows.collect_keys_range(state, v.keys.len()..target);
                let anchor = v.extend_prefix_keys(extra, self.commits, anchor_offset)?;
                let grid_cols = v.grid_cols;
                let row_count = v.row_count();
                let gap_val = v.gap_val();
                if let Some(pb) = v.prefix_bootstrap.as_mut() {
                    let full_rows = if grid_cols > 0 {
                        pb.total_items.div_ceil(grid_cols)
                    } else {
                        pb.total_items
                    };
                    let tail_rows = full_rows.saturating_sub(row_count);
                    pb.tail_extent =
                        (tail_rows as f64) * (f64::from(estimate) + f64::from(gap_val));
                }
                Some(anchor)
            });
        let had_prefix_extended = prefix_extended.is_some();
        let prefix_invariant = version == prev_version
            || (prefix_version.is_some() && prefix_version == prev_prefix_version);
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
        let appended_from = appended.as_ref().map(|_| prev_len);
        let mut prefetched_last: Option<crate::el::virtual_list::RowKey> = None;
        let mut prepended = 0usize;
        let spliced = if !same
            && frame0_prefix_cap.is_none()
            && prefix_extended.is_none()
            && appended.is_none()
            && !v.has_unhydrated_prefix()
            && v.grid_cols == 0
            && !v.keys.is_empty()
            && let Some(rows) = source
        {
            // When `virtual_rows_append_only` bumps `version` without an invariant prefix version,
            // probe the tail key first so non-suffix-preserving edits (full replacements or tail
            // appends with mid-list mutations) fail closed to full collection without re-reading
            // the tail key, while prepends still take the bounded splice path.
            let allow_splice = if !el.cold.virtual_rows_append_only || prefix_invariant {
                true
            } else if rows.count > v.keys.len() {
                match rows.key_mismatch(state, rows.count - 1, v.keys[v.keys.len() - 1].as_str()) {
                    Some(last) => {
                        prefetched_last = Some(crate::el::virtual_list::RowKey::from(last));
                        false
                    }
                    None => true,
                }
            } else {
                false
            };
            if allow_splice {
                let prefix = probed_prefix.unwrap_or_else(|| rows.common_prefix_len(state, &v.keys));
                let suffix = rows.common_suffix_len(state, &v.keys, prefix);
                let old_hi = v.keys.len() - suffix;
                let new_hi = rows.count - suffix;
                let old_mid = old_hi - prefix;
                let new_mid = new_hi - prefix;
                let max_len = v.keys.len().max(rows.count);
                if (prefix > 0 || suffix > 0) && old_mid.saturating_add(new_mid) <= (max_len / 4).max(64) {
                    let slides = !tx.commit.snaps() && !tx.commit.lands() && !tx.relayout && !self.reduced_motion;
                    let skip_anchor_on_reorder = anchor_offset.is_some()
                        && rows.count == v.keys.len()
                        && (slides || list.is_some_and(|list| self.nodes.iter().any(|n| n.vis.offset != [0.0; 2] && n.parent() == Some(list))));
                    if let Some(undo) = self.splice_undo.as_mut() {
                        undo.promote_full(path, v);
                    }
                    let mut mid_keys = v.take_splice_mid_keys();
                    rows.collect_keys_range_into(state, prefix..new_hi, &mut mid_keys);
                    let memo = &mut *self.memo;
                    let committing = self.committing;
                    let res = v.try_splice_rekey_with_buf(
                        prefix..old_hi,
                        &mut mid_keys,
                        self.commits,
                        anchor_offset,
                        skip_anchor_on_reorder,
                        |dropped_key| {
                            if committing {
                                crate::memo::note_dropped_virtual_row_active(
                                    memo,
                                    crate::memo::virtual_row_tag(path, dropped_key),
                                );
                            }
                        },
                    );
                    v.return_splice_mid_keys(mid_keys);
                    if res.is_some() && prefix == 0 && old_hi == 0 && new_mid > 0 {
                        prepended = new_mid;
                    }
                    res
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let anchor = if same {
            if held || pinned || v.passed() || !v.anchors_at(offset) || !can_anchor || (restored && !has_old_scroll) { None } else { v.first_visible(offset, |_| true) }
        } else if let Some(anchor) = prefix_extended {
            anchor
        } else if let Some(anchor) = appended {
            anchor
        } else if let Some(anchor) = spliced {
            anchor
        } else {
            let mut had_unkeyed = false;
            let keys: Vec<crate::el::virtual_list::RowKey> = match source {
                Some(rows) => match frame0_prefix_cap {
                    Some(cap) => rows.collect_keys_range(state, 0..cap),
                    None => match prefetched_last {
                        Some(last) => {
                            let mut out = Vec::with_capacity(rows.count);
                            rows.collect_keys_range_into(state, 0..rows.count - 1, &mut out);
                            out.push(last);
                            out
                        }
                        None => rows.collect_keys(state),
                    },
                },
                None => el.children.iter().enumerate().map(|(i, c)| match c.key.as_deref() {
                    Some(k) => crate::el::virtual_list::RowKey::from(k),
                    None => {
                        had_unkeyed = true;
                        crate::el::virtual_list::RowKey::from(format!("__unkeyed_{i}"))
                    }
                }).collect(),
            };
            if had_unkeyed {
                warn_virtual_once(
                    &mut self.key_diagnostics.warnings,
                    format!("unkeyed-virtual:{path}"),
                    format!("virtual stack at {path:?} has unkeyed row children; give virtual rows stable keys"),
                );
            }
            // A reorder keeps each row where it was drawn, by its offset or by sliding it
            // (`row_reorder.rs`). Anchoring to the formerly first row as it changes slots
            // would scroll the entire list a second time. Inserts/removals still preserve
            // the reader's anchor, and so does a reorder that lands at once.
            let slides = !tx.commit.snaps() && !tx.commit.lands() && !tx.relayout && !self.reduced_motion;
            let skip_anchor_on_reorder = anchor_offset.is_some() && keys.len() == v.keys.len()
                && (slides || list.is_some_and(|list| self.nodes.iter().any(|n| n.vis.offset != [0.0; 2] && n.parent() == Some(list))));
            // Deduplicate and index in one pass so unique lists pay no extra duplicate set.
            if let Some(undo) = self.splice_undo.as_mut() {
                undo.promote_full(path, v);
            }
            let memo = &mut *self.memo;
            let notify_dropped = self.committing && source.is_some();
            let (anchor, renamed) = v.set_keys_deduping_notifying(
                keys,
                self.commits,
                anchor_offset,
                skip_anchor_on_reorder,
                |dropped_key| {
                    if notify_dropped {
                        match dropped_key {
                            Some(key) => crate::memo::note_dropped_virtual_row_active(
                                memo,
                                crate::memo::virtual_row_tag(path, key),
                            ),
                            None => crate::memo::note_dropped_virtual_rows_overflow_active(memo),
                        }
                    }
                },
            );
            if !renamed.is_empty() {
                let sibling_count = v.keys.len();
                let duplicates: Vec<_> = renamed.iter().map(|(_, key)| {
                    let message = format!("duplicate virtual row key {key:?} under {path:?}; give rows unique keys");
                    crate::input::key_diagnostics::DuplicateKey {
                        key: key.clone(),
                        parent_path: path.to_owned(),
                        sibling_count,
                        message,
                    }
                }).collect();
                if source.is_none() && !had_unkeyed {
                    renamed_children = renamed.iter().map(|(i, _)| (*i, v.keys[*i].as_str().to_owned())).collect();
                }
                self.key_diagnostics.record_duplicates(duplicates);
            }
            if had_unkeyed {
                renamed_children = el.children.iter().enumerate()
                    .filter(|(i, c)| c.key.as_deref() != Some(v.keys[*i].as_str()))
                    .map(|(i, _)| (i, v.keys[i].as_str().to_owned()))
                    .collect();
            }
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
        if let Some(undo) = self.splice_undo.as_mut()
            && v.estimate_val() != estimate
        {
            undo.promote_full(path, v);
        }
        v.set_estimate(estimate);
        let committed_cross = list.map(|li| { let g = types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes); if horizontal { g.h(&self.nodes[li]) } else { g.w(&self.nodes[li]) } });
        let heights_key = keeps::known_heights_key(park_env, el.cold.virtual_row_heights_version, whole_rows, horizontal, el_bound_w, scroll_bound_w, scroll_bound, committed_cross);
        let allow_skip = !restored && (self.state_unchanged || !self.pass.trusts_estimates());
        let exact_need = exact_need_for_virtual(v, path, scroll_path, tx, self.scroll_requests);
        let estimates_key = crate::el::virtual_list::KnownHeightsKey { version: el.cold.virtual_row_estimates_version, ..heights_key };
        if let Some(undo) = self.splice_undo.as_mut()
            && v.will_sync_touch_prefix(
                el.cold.virtual_row_heights.as_ref(),
                heights_key,
                el.cold.virtual_row_estimates.as_ref(),
                estimates_key,
                same,
                appended_from,
                allow_skip,
            )
        {
            undo.promote_full(path, v);
        }
        let (heights_changed, estimates_changed) = v.sync_extents_checked(
            el.cold.virtual_row_heights.as_ref(),
            heights_key,
            el.cold.virtual_row_estimates.as_ref(),
            estimates_key,
            state,
            crate::el::virtual_list::SyncContext {
                offset,
                pinned,
                anchor_key: anchor.as_ref().map(|(k, _)| k.as_str()),
                same_keys: same,
                appended_from,
                prepended,
                allow_unchanged_skip: allow_skip,
                force_eager: v.grid_cols > 0 || is_rtl || scroll_ctx.resize_proportion || force_all,
                allow_offscreen_step: !self.hold_windows && self.pass.trusts_estimates(),
                exact_need,
            },
        );
        let prefix_bootstrapped = (frame0_prefix_cap.is_some()
            || (versioned_prefix_target.is_some() && (same || had_prefix_extended)))
            && source.is_some_and(|rows| v.keys.len() < rows.count);
        let (post_offset, post_pinned) = virtual_list::enclosing_growth::locate_prelayout(
            enclosing_growth, path, list, prev_scroll, prior_list_extent, self.pass.trusts_estimates(),
            self.nodes, self.path_ids, self.node_index, self.motion, self.virtuals, raw_scroll_offset, held,
            tx, self.commits == 0, self.reduced_motion, self.viewport,
        );
        let v = self.virtuals.get_mut(path).expect("inserted above");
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
        let rescaled = if !self.resize_proportions.is_empty() && let Some(&scroll_id) = self.path_ids.get(scroll_path)
            && let Some(new_scroll) = self.resize_proportions.predict(resize_proportion::PredictInput {
                committing: self.committing, hold_windows: self.hold_windows, trusts_estimates: self.pass.trusts_estimates(),
                viewport: self.viewport, root_old_size: self.nodes.first().map(|r| types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes).size(r)),
                old_list_h: list.map(|li| types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes).h(&self.nodes[li])), scroll_id, scroll_ctx, list_path: path,
                heights_changed, held, owned, tx, touch_scroll: *self.touch_scroll, nodes: self.nodes,
            }, v, self.scrolls)
        {
            v.anchor = None;
            offset = v.locate(new_scroll, false).0;
            true
        } else {
            let delta = if held || anchor_owned { 0.0 } else { v.anchor_delta() };
            offset = (offset + delta).max(0.0);
            if !held && !anchor_owned && let Some(&scroll_id) = self.path_ids.get(scroll_path) {
                let before = self.scrolls.get(&scroll_id).map_or(0.0, |st| st.offset);
                scroll_offset::shift_scroll_anchor(self.scrolls, self.touch_scroll, scroll_id, horizontal, delta, scroll_ctx.overscroll(horizontal));
                if !horizontal && let Some(st) = self.scrolls.get(&scroll_id) {
                    self.resize_proportions.note_anchor_shift(scroll_id, st.offset - before);
                }
            }
            false
        };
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
        // Preserve the true logical item count while `needs_window` / `select_with` evaluate
        // `keeps_all_mounted()` during prefix bootstrap, keeping `tail_extent == 0.0` until
        // `after_f64` accounting runs below so `camera_max_offset()` stays unchanged.
        v.prefix_bootstrap = if v.keep_mounted_up_to != 0 && prefix_bootstrapped && !force_all {
            source.map(|rows| crate::el::virtual_list::PrefixBootstrap {
                total_items: rows.count,
                tail_extent: 0.0,
                append_probes: None,
            })
        } else {
            None
        };
        let col_geom_changed = grid_spec.is_some()
            && (prev_col_ok != v.grid_col_window_ok
                || col_sx_changed
                || prev_cell_w.to_bits() != v.grid_cell_w.to_bits()
                || prev_col_gap.to_bits() != v.grid_col_gap.to_bits()
                || prev_pad_l.to_bits() != v.pad_left.to_bits()
                || prev_pad_r.to_bits() != v.pad_right.to_bits()
                || (v.grid_viewport_w - prev_col_vp_w).abs() > 1e-3
                || (v.grid_left - prev_col_left).abs() > 1e-3);
        let grid_local_x = grid_x_pre.raw_x - v.grid_left;
        let grid_needs_col =
            v.grid_col_window_ok && v.needs_col_window(grid_local_x, v.grid_viewport_w);
        let held_window = self.hold_windows && !restored && same && !sole_changed && !overscan_changed && !keep_changed && !fill_changed && !sticky_changed && !grid_cols_changed && !col_geom_changed && !grid_needs_col && !heights_changed && !estimates_changed && self.pass.spreads_rows() && !force_all && !v.needs_window(offset, pinned);
        if held_window {
            v.hold(offset, pinned);
        } else {
            v.select_with(offset, pinned, budget, self.committing);
            if !force_all && !tx.commit.lands() && !self.reduced_motion {
                virtual_list::window::extend_for_active_growth(
                    v,
                    list,
                    self.nodes,
                    self.node_index,
                    self.motion,
                    offset,
                    pinned,
                );
            }
        }
        if v.grid_cols > 0 {
            if force_all || !v.grid_col_window_ok {
                v.reset_col_window();
            } else if held_window && !v.col_range.is_empty() && v.col_range.end <= v.grid_cols {
                v.sync_grid_col_padding();
            } else {
                v.select_cols(grid_local_x, v.grid_viewport_w);
            }
        } else {
            v.reset_col_window();
        }
        if v.keep_mounted_up_to != 0 {
            v.prefix_bootstrap = None;
        }
        if prefix_bootstrapped && !force_all && let Some(rows) = source {
            let full_rows = if v.grid_cols > 0 {
                rows.count.div_ceil(v.grid_cols)
            } else {
                rows.count
            };
            let tail_rows = full_rows.saturating_sub(v.row_count());
            if tail_rows > 0 {
                let tail_extent =
                    (tail_rows as f64) * (f64::from(estimate) + f64::from(v.gap_val()));
                let append_probes = if el.cold.virtual_rows_append_only {
                    prev_append_probes
                        .filter(|_| prev_prefix_total == Some(rows.count))
                        .or_else(|| {
                            let mid = rows.count / 2;
                            let last = rows.count - 1;
                            let mid_key = v
                                .keys
                                .get(mid)
                                .cloned()
                                .or_else(|| rows.collect_keys_range(state, mid..mid + 1).pop())?;
                            let last_key = v
                                .keys
                                .get(last)
                                .cloned()
                                .or_else(|| rows.collect_keys_range(state, last..last + 1).pop())?;
                            Some(Box::new([(mid, mid_key), (last, last_key)]))
                        })
                } else {
                    None
                };
                v.prefix_bootstrap = Some(crate::el::virtual_list::PrefixBootstrap {
                    total_items: rows.count,
                    tail_extent,
                    append_probes,
                });
                v.after_f64 += tail_extent;
                v.after = v.after_f64 as f32;
                (v.layout_origin, v.tail_omitted) = v.rebase_omissions();
                if self.committing {
                    v.set_overscan_fill(crate::el::virtual_list::OverscanFill::Deferred {
                        pinned: false,
                    });
                }
            }
        }
        if held || !can_anchor {
            v.anchor = None;
            v.anchor_offset = None;
        }
        if force_all { v.range = 0..v.keys.len(); v.before = 0.0; v.after = 0.0; v.before_f64 = 0.0; v.after_f64 = 0.0; v.layout_origin = 0.0; v.tail_omitted = 0.0; v.pinned_headers.clear(); v.reset_col_window(); }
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
