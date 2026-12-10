//! Virtual lists in a measurement: windowing each list before its element expands, building
//! its rows, and measuring them once laid out.
use super::*;

mod keeps;
pub(in crate::runtime) mod resize_proportion;

impl Measurement<'_> {
    /// Finishes all row measurements before scene/growth mutation. Newly measured estimates
    /// above the viewport adjust the scroll offset by exactly the same amount.
    pub(in crate::runtime) fn measure_virtuals(&mut self, nodes: &[Node], pin_bottom: bool, tx: Option<&Tx>) -> bool {
        let mut retry = false;
        let park_env = self.committing.then(|| keeps::park_env(self));
        for (path, v) in self.virtuals.iter_mut() {
            let Some(ci) = node_at(self.path_ids, self.node_index, nodes, path, |n| n.virtual_list()) else { continue };
            if nodes[ci].hidden { continue; }
            if v.is_grid() {
                let cols = v.grid_cols;
                let mut row_max: HashMap<usize, f32> = HashMap::default();
                for n in children(nodes, ci).map(|c| &nodes[c]) {
                    if let Some(key) = n.key.as_deref() {
                        if let Some(idx) = v.index_of(key) {
                            let r = idx / cols;
                            let entry = row_max.entry(r).or_insert(0.0);
                            *entry = entry.max(n.local.h);
                        }
                        v.set_no_anchor(key, n.scroll_edges.no_anchor);
                    }
                }
                for (r, h) in row_max {
                    v.set_row_height(r, h);
                }
                let actual_w = nodes[ci].local.w;
                let spec = crate::el::virtual_list::VirtualGridSpec {
                    cell_w: v.grid_cell_w,
                    cols: v.grid_fixed_cols,
                };
                let actual_cols = spec.cols_for_width(actual_w, v.pad_left, v.pad_right, v.grid_col_gap);
                if actual_cols != v.grid_cols {
                    v.grid_measured_width = Some(actual_w);
                    retry = true;
                } else {
                    v.grid_measured_width = None;
                }
            } else {
                for n in children(nodes, ci).map(|c| &nodes[c]) {
                    if let Some(key) = n.key.as_deref() {
                        v.set_height(key, if v.horizontal { n.local.w } else { n.local.h });
                        v.set_no_anchor(key, n.scroll_edges.no_anchor);
                    }
                }
            }
            if let Some(env) = park_env { v.note_measured_layout(if v.horizontal { nodes[ci].local.h } else { nodes[ci].local.w }, env); }
            let Some(si) = node_at(self.path_ids, self.node_index, nodes, &v.scroll_path, |_| true) else { continue };
            if nodes[si].hidden { continue; }
            let scroll = &nodes[si];
            let Some(scroll_spec) = scroll.scroll else { continue };
            let (vp_ext, c_pos, s_pos, c_ext) = if v.horizontal {
                (scroll.local.w, nodes[ci].target[0], scroll.target[0], nodes[ci].local.w)
            } else {
                (scroll.local.h, nodes[ci].target[1], scroll.target[1], nodes[ci].local.h)
            };
            v.viewport = vp_ext;
            v.top = (c_pos - s_pos).max(0.0);
            if v.nested {
                let end = children(nodes, si).map(|c| if v.horizontal { nodes[c].target[0] + nodes[c].local.w } else { nodes[c].target[1] + nodes[c].local.h }).fold(0.0f32, f32::max);
                v.tail = (end - c_pos - c_ext).max(0.0);
            }
            let sticky = !v.horizontal && scroll_spec.stick_bottom;
            let kept = self.scroll_requests.keeps().any(|k| k.viewport == v.scroll_path);
            let held = !v.horizontal && sticky && (pin_bottom || (!kept && self.scrolls.get(&scroll.id).map_or(true, |s| s.pinned())));
            let owned = self.scroll_requests.owns(&v.scroll_path);
            retry |= resize_proportion::finish_measured(
                self.resize_proportions, self.scrolls, self.touch_scroll, self.pass.forced(), v,
                resize_proportion::ConfirmInput { committing: self.committing, nodes, scroll_idx: si, list_path: path, held, owned, tx, touch_scroll: *self.touch_scroll },
            );
        }
        retry
    }

    /// The last commit's node at `path`.
    fn committed_node(&self, path: &str) -> Option<usize> {
        // The index can describe a retried pass's nodes rather than the last commit's: check.
        let id = *self.path_ids.get(path)?;
        let at = self.node_index.get(&id).copied().filter(|&i| self.nodes.get(i).is_some_and(|n| n.id == id));
        at.or_else(|| self.nodes.iter().position(|n| n.path == path))
    }

    /// `bounds_xy` is the most `el` can be `(wide, tall)` before layout; `scroll`
    /// is the scroll viewport `el` is the content of.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::commit) fn window_tree(&mut self, el: &mut El, parent: &str, index: usize, scroll: Option<ScrollCtx<'_>>, tx: &Tx, force_all: bool, bounds_xy: (f32, f32), inert: bool, disabled: bool, selection_off: bool, freeze_while_selected: bool, in_secure: bool, group: Option<&str>, parent_sx: bool, keep_windows: bool, in_region: bool) {
        self.window_tree_inner(el, parent, index, scroll, tx, force_all, bounds_xy, inert, disabled, selection_off, freeze_while_selected, in_secure, group, parent_sx, keep_windows, in_region, crate::el::Flow::Ltr);
    }

    #[allow(clippy::too_many_arguments)]
    fn window_tree_inner(&mut self, el: &mut El, parent: &str, index: usize, scroll: Option<ScrollCtx<'_>>, tx: &Tx, force_all: bool, bounds_xy: (f32, f32), inert: bool, disabled: bool, selection_off: bool, freeze_while_selected: bool, in_secure: bool, group: Option<&str>, parent_sx: bool, keep_windows: bool, in_region: bool, parent_flow: crate::el::Flow) {
        if !el.flags.has(ElFlags::HAS_VIRTUAL) {
            return;
        }
        let (flow, _) = crate::el::step_direction(parent_flow, crate::el::DirEvent::of(el));
        let path = node_path(parent, el.key.as_deref(), index);
        // A memo reused whole whose lists mount what the last commit did stays a placeholder,
        // so flattening reuses its nodes, rows included. Flattening skips memo reuse for a direct
        // child of a horizontal scroll viewport (`parent_sx`), so those must expand here.
        if keep_windows && !parent_sx && self.keeps_windows(el, &path, scroll, tx, force_all, bounds_xy, group, parent_flow) {
            return;
        }
        let memo_region = el
            .memo
            .as_ref()
            .or_else(|| el.cold.get().and_then(|c| c.expanded_memo.as_ref()))
            .map(|b| b.region);
        let had_memo = el.memo.is_some();
        let root_matches = el.memo_built().is_some_and(|b| memo_reuse::same_root_el(el, b, false));
        el.expand_memo();
        // Caller-applied modifiers on a memo root (e.g. `.opacity(..)` or `.py(..)` on a region
        // whose root is a `virtual_rows` list) must not be recorded as the memo's canonical slice.
        if had_memo && !root_matches && let Some(c) = el.cold.get_mut_if_some() {
            c.expanded_memo = None;
        }
        let in_region = memo_region.unwrap_or(in_region);
        let inert = inert || el.style.is_hidden() || el.flags.has(ElFlags::INERT);
        // A culled row can't see the disabled ancestors above its list, so carry that gate down
        // to it as `inert` for focus: `collect_virtual_inputs` must clear the request it holds.
        let disabled = disabled || el.cold.focus.disabled;
        let selection_off = crate::el::selection_off(el.cold.selection_enabled, selection_off);
        let in_secure = in_secure || el.cold.a11y.secure;
        let freeze_while_selected = !in_secure && crate::el::freeze_selected(el.cold.freeze_while_selected, freeze_while_selected);
        let bound_w = crate::el::virtual_list::width_bound(&el.style, bounds_xy.0);
        let bound = crate::el::virtual_list::height_bound(&el.style, bounds_xy.1);
        let is_virtual = el.cold.virtual_estimate.is_some();
        let is_virtual_items = el.cold.virtual_items.is_some();
        if let Some(estimate) = el.cold.virtual_estimate {
            assert!(!is_virtual_items, "element at {path:?} cannot combine `.virtual_items(..)` with `.virtualize(..)` / `.virtual_rows(..)`");
            let can_flat_list = !parent_sx && in_region && (!had_memo || root_matches);
            if keep_windows && can_flat_list && self.keeps_list_window(el, &path, estimate, scroll, bound_w, tx, force_all, group, flow) {
                return;
            }
            let record_list_id = (can_flat_list && crate::memo::el_flatten_reusable(el))
                .then(|| el.cold.virtual_rows.as_ref().map(|r| r.id))
                .flatten();
            let w = match self.windowed.remove(&path) {
                Some(w) => w,
                None => self.window(el, &path, estimate, scroll, bound_w, tx, force_all, flow),
            };
            let source = el.cold.get_mut_if_some().and_then(|c| c.virtual_rows.take());
            for (i, key) in w.renamed {
                el.children[i].key.set_text(key);
            }
            if let Some((cols, cell_w)) = w.grid_columns {
                let tracks = vec![(cell_w, 0.0); cols];
                el.style.set_grid_columns(&tracks);
            }
            if w.horizontal {
                el.style.set_pad_left(w.pad_start);
                el.style.set_pad_right(w.pad_end);
            } else {
                el.style.set_pad_top(w.pad_start);
                el.style.set_pad_bottom(w.pad_end);
            }
            self.populate_virtual_children(el, &path, source, inert, disabled, selection_off, freeze_while_selected, in_secure, group);
            if let Some(id) = record_list_id {
                el.cold_mut().virtual_flat = crate::el::VirtualFlat::Record(id);
            }
        } else if let Some(source) = el.cold.virtual_items.clone() {
            assert!(el.children.is_empty(), "`.virtual_items(..)` at {path:?} builds its own items; it takes no children");
            el.children = self.virtual_items.populate_rebuild(
                &path,
                source,
                force_all,
                self.focused,
                self.key_diagnostics,
                self.virtual_culled,
            );
        }
        let scrolls_y = el.cold.scroll.is_some() && el.cold.scroll_axes.y();
        let scrolls_x = el.cold.scroll.is_some() && el.cold.scroll_axes.x();
        let bounds_x = crate::el::virtual_list::child_bounds_x(&el.style, scrolls_x, bound_w, &el.children);
        let bounds = crate::el::virtual_list::child_bounds(&el.style, scrolls_y, bound, &el.children);
        // A virtual stack windows against the nearest scroll viewport around it, its rows' lists
        // included: a list in a row windows against the same viewport (`VirtualList::nested`).
        let scroll_allows_sole = el.cold.scroll.is_some()
            && el.cold.growth.is_none()
            && scrolls_y
            && !matches!(
                el.style.flex_direction(),
                taffy::style::FlexDirection::ColumnReverse
                    | taffy::style::FlexDirection::Row
                    | taffy::style::FlexDirection::RowReverse
            );
        let sole_in_flow_idx = scroll_allows_sole.then(|| sole_in_flow_child_index(&el.children)).flatten();
        let scroll = match el.cold.scroll {
            Some(s) => Some(ScrollCtx::from_el(path.as_str(), s.stick_bottom, el, bound_w, bound, flow)),
            None => scroll.map(|sc| ScrollCtx { nested: sc.nested || is_virtual, sole_child: false, rtl: sc.rtl || flow == crate::el::Flow::Rtl, ..sc }),
        };
        let child_sx = el.cold.scroll.is_some() && el.cold.scroll_axes.x();
        let child_group = if el.flags.has(ElFlags::SELECTION_GROUP) { Some(path.as_str()) } else { group };
        for (i, child) in el.children.iter_mut().enumerate() {
            if !child.flags.has(ElFlags::HAS_VIRTUAL) { continue; }
            let child_scroll = scroll.map(|sc| ScrollCtx {
                sole_child: sc.sole_child && sole_in_flow_idx == Some(i),
                ..sc
            });
            let cb = (bounds_x.of(child), bounds.of(child));
            self.window_tree_inner(child, &path, i, child_scroll, tx, force_all, cb, inert, disabled, selection_off, freeze_while_selected, in_secure, child_group, child_sx, keep_windows, in_region, flow);
        }
    }

    /// Picks the rows virtual list `el` at `path` mounts, updating its `VirtualList`, the scroll
    /// offset its anchor keeps and the rows it culls. Reads `el` only: the caller applies the
    /// padding, the renamed keys and the rows.
    #[allow(clippy::too_many_arguments)]
    fn window(&mut self, el: &El, path: &str, estimate: f32, scroll: Option<ScrollCtx<'_>>, el_bound_w: f32, tx: &Tx, force_all: bool, flow: crate::el::Flow) -> Window {
        let grid_spec = el.cold.virtual_grid.filter(|g| g.is_active());
        let horizontal = crate::el::virtual_list::resolve_horizontal(el, scroll.map(|s| s.axes));
        if !horizontal && grid_spec.is_none() {
            assert!(el.cold.growth.is_some(), "`.virtualize(..)` at {path:?} needs `.growth(GrowthSpec)` on the same element");
        }
        let has_scroll = scroll.is_some();
        let scroll_ctx = scroll.unwrap_or_else(|| {
            warn_virtual_once(
                &mut self.key_diagnostics.warnings,
                format!("missing-scroll:{path}"),
                format!("virtual stack at {path:?} is not inside a scroll viewport; wrap it in `.scroll(..)` or set `scrollY = true`"),
            );
            ScrollCtx { path, sticky: false, axes: if horizontal { crate::el::ScrollAxes::X } else { crate::el::ScrollAxes::Y }, bound_w: self.viewport.0, bound: self.viewport.1, exact_w: None, exact_h: None, nested: false, sole_child: false, no_anchor: true, anchor: false, resize_proportion: false, rtl: false }
        });
        let ScrollCtx { path: scroll_path, sticky, axes: scroll_axes, bound_w: scroll_bound_w, bound: scroll_bound, nested, no_anchor: scroll_no_anchor, .. } = scroll_ctx;
        if has_scroll && horizontal && !scroll_axes.x() {
            warn_virtual_once(
                &mut self.key_diagnostics.warnings,
                format!("wrong-scroll-axis:{path}"),
                format!("horizontal virtual list at {path:?} is inside a vertical-only scroll viewport; wrap it in `.scroll_x()` or `.scroll_xy()`"),
            );
        }
        let old_scroll = self.path_ids.get(scroll_path).and_then(|id| self.scrolls.get(id));
        let kept = self.scroll_requests.keeps().any(|k| k.viewport == scroll_path);
        let pinned = if horizontal {
            false
        } else {
            sticky && (tx.commit.pins_bottom() || (!kept && old_scroll.map_or(true, |s| s.pinned())))
        };
        let has_old_scroll = old_scroll.is_some();
        let mut offset = if horizontal {
            old_scroll.map_or(0.0, |s| s.x.offset)
        } else {
            old_scroll.map_or(0.0, |s| s.offset)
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
        let prev_scroll_hidden = prev_scroll.is_some_and(|i| self.nodes[i].hidden);
        let extent = match prev_scroll {
            Some(i) if !self.nodes[i].hidden => {
                let (old, root_old) = if horizontal {
                    (self.nodes[i].local.w, self.nodes[0].local.w)
                } else {
                    (self.nodes[i].local.h, self.nodes[0].local.h)
                };
                // A viewport filling the old window follows its new bound on resize. Picking
                // rows for the old extent first can require running the entire view twice.
                if tx.relayout && old == root_old { first } else { old }
            }
            _ => first,
        };
        let padding_req = |p: LengthPercentage| match p.expand() {
            taffy::style::ExpandedLengthPercentage::Length(x) => x,
            _ => panic!("virtual stack padding must be in points"),
        };
        let padding_opt = |p: LengthPercentage| match p.expand() {
            taffy::style::ExpandedLengthPercentage::Length(x) => x,
            _ => 0.0,
        };
        let list = self.committed_node(path);
        let park_env = keeps::park_env(self);
        let restored = keeps::ensure_virtual(self, path, horizontal, park_env);
        let v = self.virtuals.get_mut(path).expect("inserted above");
        let whole_rows = !horizontal && grid_spec.is_none() && el.style.whole_rows_column();
        let estimate = if whole_rows { (estimate + 0.5).floor() } else { estimate };
        if v.scroll_path != scroll_path {
            v.scroll_path.clear();
            v.scroll_path.push_str(scroll_path);
        }
        // A retry keeps the viewport the last pass measured; `self.nodes` is the last commit's.
        // While hidden, preserve the last measured non-zero viewport instead of clamping to `0`.
        if self.pass.trusts_estimates() && !(prev_scroll_hidden && v.viewport > 0.0) { v.viewport = extent; }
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
        let target_grid_cols = if let Some(gs) = grid_spec {
            let (col_gap, row_gap) = crate::el::virtual_list::grid_gaps(&el.style);
            v.set_gap(row_gap);
            v.grid_cell_w = gs.cell_w;
            v.grid_col_gap = col_gap;
            v.grid_fixed_cols = gs.cols;
            let avail_w = if !self.pass.trusts_estimates() && let Some(w) = v.grid_measured_width {
                w
            } else if !tx.relayout && let Some(li) = list && !self.nodes[li].hidden && self.nodes[li].local.w > 0.0 {
                self.nodes[li].local.w
            } else if el_bound_w.is_finite() {
                el_bound_w
            } else if scroll_bound_w.is_finite() {
                scroll_bound_w
            } else {
                self.viewport.0
            };
            let cols = gs.cols_for_width(avail_w, v.pad_left, v.pad_right, col_gap);
            if v.keys.is_empty() {
                v.grid_cols = cols;
            }
            cols
        } else {
            v.set_gap(if horizontal {
                crate::el::virtual_list::gap_x(&el.style)
            } else {
                crate::el::virtual_list::gap_y(&el.style)
            });
            v.grid_cell_w = 0.0;
            v.grid_col_gap = 0.0;
            v.grid_fixed_cols = None;
            v.grid_measured_width = None;
            if v.keys.is_empty() {
                v.grid_cols = 0;
            }
            0
        };
        v.nested = nested;
        let next_sole = has_scroll && scroll_ctx.sole_child && el.cold.scroll.is_none();
        let sole_changed = v.sole_scroll_child != next_sole;
        v.sole_scroll_child = next_sole;
        v.no_anchor = el.cold.scroll_edges.no_anchor || scroll_no_anchor;
        v.selection.skip_eager_selection = el.cold.virtual_selection_skip_eager;
        let overscan_changed = v.set_overscan(el.cold.virtual_overscan);
        let sticky_changed = v.set_sticky_headers(el.cold.virtual_sticky_headers.clone());
        // The viewport's own pin moves its offset; the list windows where that leaves it.
        let held = pinned;
        let (list_offset, pinned) = v.locate(offset, held);
        offset = list_offset;
        let source = el.cold.virtual_rows.as_ref();
        let state = self.app.states_ref();
        if source.is_some() {
            assert!(el.children.is_empty(), "`.virtual_rows(..)` at {path:?} builds its own rows; it takes no children");
        }
        v.indexed = source.is_some();
        v.set_pos = el.cold.virtual_row_set_pos.clone();
        v.eager_set_items = (source.is_none() && v.set_pos.is_none())
            .then(|| crate::el::virtual_rows::EagerSetItems::from_children(&el.children));
        #[cfg(debug_assertions)]
        { v.append_source = el.cold.virtual_append_source; }
        let version = el.cold.virtual_rows_version.filter(|_| source.is_some());
        let prev_version = v.keys_version;
        let same = match source {
            Some(rows) => rows.count == v.keys.len()
                && ((!restored && self.state_unchanged) || (version.is_some() && version == prev_version) || (0..rows.count).all(|i| (rows.key)(state, i) == v.keys[i])),
            None => v.same_keys(el.children.iter().map(|c| c.key.as_deref())),
        };
        v.keys_version = version;
        let mut renamed_children = Vec::new();
        let prev_len = v.keys.len();
        let appended = source
            .filter(|_| el.cold.virtual_rows_append_only && version == prev_version)
            .and_then(|rows| v.try_append_rows(path, rows.count, self.commits, (!pinned && !v.passed()).then_some(offset), |i| (rows.key)(state, i)));
        let appended_from = appended.as_ref().map(|_| prev_len);
        let anchor = if same {
            if pinned || v.passed() || v.no_anchor || (restored && !has_old_scroll) { None } else { v.first_visible(offset, |_| true) }
        } else if let Some(anchor) = appended {
            anchor
        } else {
            let mut had_unkeyed = false;
            let keys: Vec<_> = match source {
                Some(rows) => (0..rows.count).map(|i| (rows.key)(state, i).into_owned()).collect(),
                None => el.children.iter().enumerate().map(|(i, c)| match c.key.as_deref() {
                    Some(k) => k.to_owned(),
                    None => {
                        had_unkeyed = true;
                        format!("__unkeyed_{i}")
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
            let anchor_offset = (!pinned && !v.passed()).then_some(offset);
            let slides = !tx.commit.snaps() && !tx.commit.lands() && !tx.relayout && !self.reduced_motion;
            let skip_anchor_on_reorder = anchor_offset.is_some() && keys.len() == v.keys.len()
                && (slides || list.is_some_and(|list| self.nodes.iter().any(|n| n.vis.offset != [0.0; 2] && n.parent() == Some(list))));
            // Deduplicate and index in one pass so unique lists pay no extra duplicate set.
            let (anchor, renamed) = v.set_keys_deduping(keys, self.commits, anchor_offset, skip_anchor_on_reorder);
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
                    renamed_children = renamed.iter().map(|(i, _)| (*i, v.keys[*i].clone())).collect();
                }
                self.key_diagnostics.record_duplicates(duplicates);
            }
            if had_unkeyed {
                renamed_children = el.children.iter().enumerate()
                    .filter(|(i, c)| c.key.as_deref() != Some(v.keys[*i].as_str()))
                    .map(|(i, _)| (i, v.keys[i].clone()))
                    .collect();
            }
            anchor
        };
        // Apply the new estimate, known heights and grid column count after finding the anchor
        // against the previous layout, so `anchor_delta` compensates the scroll offset for reflow.
        let grid_cols_changed = v.set_grid_cols(target_grid_cols);
        v.set_estimate(estimate);
        let committed_cross = list.map(|li| if horizontal { self.nodes[li].local.h } else { self.nodes[li].local.w });
        let heights_key = keeps::known_heights_key(park_env, el.cold.virtual_row_heights_version, whole_rows, horizontal, el_bound_w, scroll_bound_w, scroll_bound, committed_cross);
        let allow_skip = !restored && (self.state_unchanged || !self.pass.trusts_estimates());
        let is_rtl = flow == crate::el::Flow::Rtl
            || scroll_ctx.rtl
            || matches!(el.style.flex_direction(), taffy::style::FlexDirection::RowReverse | taffy::style::FlexDirection::ColumnReverse);
        let exact_need = exact_need_for_virtual(v, path, scroll_path, tx, self.scroll_requests);
        let (heights_changed, estimates_changed) = v.sync_extents_checked(
            el.cold.virtual_row_heights.as_ref(),
            heights_key,
            el.cold.virtual_row_estimates.as_ref(),
            crate::el::virtual_list::KnownHeightsKey { version: el.cold.virtual_row_estimates_version, ..heights_key },
            state,
            crate::el::virtual_list::SyncContext {
                offset,
                pinned,
                anchor_key: anchor.as_ref().map(|(k, _)| k.as_str()),
                same_keys: same,
                appended_from,
                allow_unchanged_skip: allow_skip,
                force_eager: v.grid_cols > 0 || is_rtl || scroll_ctx.resize_proportion || force_all,
                allow_offscreen_step: !self.hold_windows && self.pass.trusts_estimates(),
                exact_need,
            },
        );
        v.anchor = anchor;
        let owned = self.scroll_requests.owns(scroll_path);
        let rescaled = if !self.resize_proportions.is_empty() && let Some(&scroll_id) = self.path_ids.get(scroll_path)
            && let Some(new_scroll) = self.resize_proportions.predict(resize_proportion::PredictInput {
                committing: self.committing, hold_windows: self.hold_windows, trusts_estimates: self.pass.trusts_estimates(),
                viewport: self.viewport, root_old_size: self.nodes.first().map(|r| (r.local.w, r.local.h)),
                old_list_h: list.map(|li| self.nodes[li].local.h), scroll_id, scroll_ctx, list_path: path,
                heights_changed, held, owned, tx, touch_scroll: *self.touch_scroll, nodes: self.nodes,
            }, v, self.scrolls)
        {
            v.anchor = None;
            offset = v.locate(new_scroll, false).0;
            true
        } else {
            let delta = if held || owned { 0.0 } else { v.anchor_delta() };
            offset = (offset + delta).max(0.0);
            if !held && !owned && let Some(&scroll_id) = self.path_ids.get(scroll_path) {
                let before = self.scrolls.get(&scroll_id).map_or(0.0, |st| st.offset);
                scroll_offset::shift_scroll_anchor(self.scrolls, self.touch_scroll, scroll_id, horizontal, delta);
                if !horizontal && let Some(st) = self.scrolls.get(&scroll_id) {
                    self.resize_proportions.note_anchor_shift(scroll_id, st.offset - before);
                }
            }
            false
        };
        let shown = std::mem::take(&mut v.shown);
        let budget = crate::el::virtual_list::SelectBudget::for_window(v.indexed, self.pass.spreads_rows(), rescaled, pinned, tx.commit.lands(), self.committing, force_all, shown.is_empty() || restored || v.replaced_view(), v.has_deferred_pinned_fill(), &shown);
        // A live-only check's commit keeps the rows mounted now while they still cover the
        // viewport, as skipping the commit would: re-picking the overscan for a viewport that
        // changed since would build rows the handler had nothing to do with.
        if self.hold_windows && !restored && same && !sole_changed && !overscan_changed && !sticky_changed && !grid_cols_changed && !heights_changed && !estimates_changed && self.pass.spreads_rows() && !force_all && !v.needs_window(offset, pinned) {
            v.hold(offset, pinned);
        } else {
            v.select_with(offset, pinned, budget, self.committing);
        }
        if force_all { v.range = 0..v.keys.len(); v.before = 0.0; v.after = 0.0; v.before_f64 = 0.0; v.after_f64 = 0.0; v.layout_origin = 0.0; v.tail_omitted = 0.0; v.pinned_header = None; }
        // Keys are unique, so a key is mounted when its row's index is in the window or pinned header.
        for key in shown.iter().filter(|k| v.index_of(k).is_some_and(|i| !v.is_mounted(i))) {
            self.virtual_culled.insert(node_path(path, Some(key), 0));
        }
        v.shown = shown;
        Window {
            same: same && !sticky_changed && !grid_cols_changed && !heights_changed && !estimates_changed,
            renamed: renamed_children,
            pad_start: v.pad_start() + v.taffy_before(),
            pad_end: v.pad_end() + v.taffy_after(),
            horizontal,
            grid_columns: grid_spec.map(|gs| (v.grid_cols.max(1), gs.cell_w)),
        }
    }

    /// Whether memo placeholder `el` at `path` can stay one: a region's, flattened by the last
    /// commit, whose virtual lists are index-built and mount the rows, at the padding, that commit
    /// did (`VirtualList::mounted`), with what their rows read unchanged (`VirtualList::row_reads`)
    /// and no focused or selected row built off screen. Its lists are windowed either way, once:
    /// when it can't stay, `window_tree` applies these windows to the expanded subtree.
    #[allow(clippy::too_many_arguments)]
    fn keeps_windows(&mut self, el: &El, path: &str, scroll: Option<ScrollCtx<'_>>, tx: &Tx, force_all: bool, bounds_xy: (f32, f32), group: Option<&str>, parent_flow: crate::el::Flow) -> bool {
        let Some(built) = el.memo_built() else { return false };
        if !built.region || !built.reusable || built.has_retained || self.retained.has_under(path) || force_all || !matches!(self.pass, Pass::First) || !crate::memo::flattened(built.id) || !memo_reuse::same_root_el(el, built, false) {
            return false;
        }
        let mut lists = Vec::new();
        if !windowed_lists(el, path, scroll, bounds_xy, group, parent_flow, &mut lists) {
            return false;
        }
        // An outer memo that couldn't stay windowed these lists already: they apply as picked.
        if lists.iter().any(|(p, ..)| self.windowed.contains_key(p)) {
            return false;
        }
        let Some(nested_candidates) = keeps::collect_nested_for_memo(self, path, &lists, tx.relayout) else {
            return false;
        };
        let mut all_kept = true;
        let mut kept = Vec::with_capacity(lists.len());
        let mut outer_meta = Vec::with_capacity(if nested_candidates.is_empty() { 0 } else { lists.len() });
        for (list_path, list_el, list_scroll, list_bound_w, list_group, list_flow) in lists {
            let Some(estimate) = list_el.cold.virtual_estimate else { return false };
            let held = self.virtuals.get(&list_path).is_some_and(|v| {
                v.mounted.is_some() && v.selection.scope.group_path.as_deref() == list_group.as_deref() && v.row_reads.hold()
            });
            let w = self.window(list_el, &list_path, estimate, list_scroll.as_ref().map(OwnedScrollCtx::as_ref), list_bound_w, tx, force_all, list_flow);
            let v = self.virtuals.get_mut(&list_path).expect("windowed");
            all_kept &= keeps::keeps_mounted(v, &list_path, held, w.same, self.focused);
            self.windowed.insert(list_path.clone(), w);
            if !nested_candidates.is_empty() { outer_meta.push((list_path.clone(), list_scroll, list_group)); }
            kept.push(list_path);
        }
        if !all_kept {
            return false;
        }
        let meta_refs: Vec<_> = outer_meta.iter().map(|(p, s, g)| keeps::OuterKeepMeta { path: p, scroll: s.as_ref().map(OwnedScrollCtx::as_ref), group: g.as_deref() }).collect();
        let Some(kept_nested) = keeps::verify_nested_lists(self, &nested_candidates, &meta_refs, tx, force_all) else {
            return false;
        };
        keeps::commit_kept_memo(self, kept, kept_nested);
        true
    }

    /// Keeps a single `virtual_rows` list's mounted rows inside a kept `region` whose enclosing
    /// placeholder could not stay whole (e.g. a sibling `text_input` or another list that moved).
    #[allow(clippy::too_many_arguments)]
    fn keeps_list_window(&mut self, el: &mut El, path: &str, estimate: f32, scroll: Option<ScrollCtx<'_>>, el_bound_w: f32, tx: &Tx, force_all: bool, group: Option<&str>, flow: crate::el::Flow) -> bool {
        let Some(rows_id) = el.cold.virtual_rows.as_ref().map(|r| r.id) else { return false };
        if self.retained.has_under(path) || force_all || !matches!(self.pass, Pass::First) || !crate::memo::flattened_list(rows_id.get()) || !crate::memo::el_flatten_reusable(el) {
            return false;
        }
        let Some(nested_candidates) = keeps::collect_nested_for_list(self, path, tx.relayout) else {
            return false;
        };
        let list_group = if el.flags.has(ElFlags::SELECTION_GROUP) { Some(path) } else { group };
        let held = self.virtuals.get(path).is_some_and(|v| {
            v.mounted.is_some() && v.selection.scope.group_path.as_deref() == list_group && v.row_reads.hold()
        });
        let w = match self.windowed.remove(path) {
            Some(w) => w,
            None => self.window(el, path, estimate, scroll, el_bound_w, tx, force_all, flow),
        };
        let v = self.virtuals.get_mut(path).expect("windowed");
        if !keeps::keeps_mounted(v, path, held, w.same, self.focused) {
            self.windowed.insert(path.to_owned(), w);
            return false;
        }
        let meta = [keeps::OuterKeepMeta { path, scroll, group: list_group }];
        let Some(kept_nested) = keeps::verify_nested_lists(self, &nested_candidates, &meta, tx, force_all) else {
            self.windowed.insert(path.to_owned(), w);
            return false;
        };
        keeps::commit_kept_single(self, path, kept_nested);
        el.cold_mut().virtual_flat = crate::el::VirtualFlat::Reuse(rows_id);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn populate_virtual_children(
        &mut self,
        el: &mut El,
        path: &str,
        source: Option<Rc<crate::el::virtual_rows::RowSource>>,
        inert: bool,
        disabled: bool,
        selection_off: bool,
        freeze_while_selected: bool,
        in_secure: bool,
        group: Option<&str>,
    ) {
        let state = self.app.states_ref();
        let frozen_texts = self.frozen_texts;
        let v = self.virtuals.get_mut(path).unwrap();
        let list_group = if el.flags.has(ElFlags::SELECTION_GROUP) { Some(path.to_owned()) } else { group.map(str::to_owned) };
        v.selection.scope = selectable::virtual_selection::Scope { group_path: list_group.clone(), inert, selection_off, freeze_while_selected, in_secure };
        // Refill the kept rows' texts in place, so the vectors' allocations carry over and a
        // builder that panics partway leaves what it already collected.
        v.selection.pins.clear_texts();
        // Dev's order: the rows kept from the last commit go before any builder runs, so a row
        // holding a resource doesn't keep it through building its replacement.
        v.selection.stored.clear();
        if let Some(rows) = source {
            if el.cold.focus.reveal_selected {
                crate::el::virtual_rows::note_selected_row(v, el, path, self.pass.reveals());
            }
            // What the rows read, so a memo holding the list can keep them while it holds.
            let ((), reads) = rows.record(|| {
                #[cfg(debug_assertions)]
                if v.append_only_fast {
                    for i in v.mounted_indices() { v.check_append_row_key(path, i, self.commits, |i| (rows.key)(state, i)); }
                }
                let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, self.commits)).collect();
                let pinned_header = v.pinned_header;
                let pinned_top = pinned_header.map(|h| v.pad_top + (v.prefix(h) - v.layout_origin) as f32);
                let (pad_left, pad_right) = (v.pad_left, v.pad_right);
                let sticky_headers = v.sticky_headers.clone();
                let key_diagnostics = &mut *self.key_diagnostics;
                let keys = &v.keys;
                let mut build = |i: usize| {
                    let key = &keys[i];
                    let tag = crate::memo::virtual_row_tag(path, key);
                    let mut row = crate::memo::in_virtual_row(tag, || rows.build_row(state, i));
                    // Memo rows already carry their key. Keep that allocation when it agrees
                    // with the source; the source still wins over any different builder key.
                    if row.key.as_deref() != Some(key) { row.set_key(key.clone()); }
                    // The view's key repair ran before these rows existed.
                    if crate::input::key_diagnostics::clean(&row) { return row; }
                    let duplicates = crate::input::key_diagnostics::repair_at(&mut row, &format!("{path}/{key}"));
                    key_diagnostics.record_duplicates(duplicates);
                    row
                };
                // A focused field's row and a selection's pinned end rows are built unmounted.
                let under = |f: &str| f.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'));
                let focused = v.focused_row.as_deref().filter(|_| self.focused.is_some_and(under))
                    .and_then(|key| v.index_of(key)).filter(|&i| !v.is_mounted(i));
                let pinned: Vec<usize> = v.selection.pins.rows().iter()
                    .filter_map(|key| v.index_of(key))
                    .filter(|&i| !v.is_mounted(i))
                    .collect();
                if let Some(i) = focused {
                    let row = build(i);
                    collect_virtual_inputs(&row, path, i, inert || disabled, self.virtual_inputs);
                    if pinned.contains(&i) {
                        let before = v.selection.pins.texts().len();
                        selectable::virtual_selection::collect_row_into_pins(
                            &mut v.selection.pins, &row, path, &v.keys[i], i, list_group.as_deref(), inert, selection_off,
                        );
                        if let Some(fm) = frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
                            selectable::freeze::apply_frozen_offscreen(&row, path, &v.keys[i], freeze_while_selected, in_secure, fm, &mut texts[before..]);
                        }
                    }
                }
                for i in pinned {
                    if Some(i) == focused { continue; }
                    let row = build(i);
                    let before = v.selection.pins.texts().len();
                    selectable::virtual_selection::collect_row_into_pins(
                        &mut v.selection.pins, &row, path, &v.keys[i], i, list_group.as_deref(), inert, selection_off,
                    );
                    if let Some(fm) = frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
                        selectable::freeze::apply_frozen_offscreen(&row, path, &v.keys[i], freeze_while_selected, in_secure, fm, &mut texts[before..]);
                    }
                }
                el.children = v.mounted_indices().zip(quiet).map(|(i, quiet)| {
                    let mut row = build(i);
                    if pinned_header == Some(i) {
                        crate::el::virtual_rows::prepare_sticky_row(&mut row, Some((pinned_top.unwrap(), pad_left, pad_right)));
                    } else if sticky_headers.as_deref().is_some_and(|hs| hs.binary_search(&i).is_ok()) {
                        crate::el::virtual_rows::prepare_sticky_row(&mut row, None);
                    }
                    row.flags.set(ElFlags::VIRTUAL_MOUNT, quiet);
                    row
                }).collect();
            });
            for (i, row) in v.mounted_indices().zip(&el.children) {
                v.set_row_no_anchor(i, row.cold.scroll_edges.no_anchor);
            }
            v.reanchor_if_excluded();
            v.row_reads = reads;
            // Rows a pass that doesn't commit built aren't the nodes a memo would keep.
            if !self.committing { v.mounted = None; }
            v.selection.pins.set_source(selectable::virtual_selection::Source::Rebuild(rows));
        } else {
            if self.pass.reveals() && el.cold.focus.reveal_selected {
                let selected = el.children.iter().find(|c| c.cold.focus.selected).and_then(|c| c.key.to_string_opt());
                if selected != v.selected_row {
                    v.reveal_selected = selected.clone();
                    v.selected_row = selected;
                }
            }
            #[cfg(debug_assertions)]
            crate::tooling::perf_warn::overbuilt(path, el.cold.virtual_source, el.children.len(), v.range.len());
            let pinned: Vec<usize> = v.selection.pins.rows().iter()
                .filter_map(|key| v.index_of(key))
                .filter(|&i| !v.is_mounted(i))
                .collect();
            for (i, child) in el.children.iter().enumerate() {
                v.set_row_no_anchor(i, child.cold.scroll_edges.no_anchor);
            }
            v.reanchor_if_excluded();
            let pinned_header = v.pinned_header;
            let pinned_top = pinned_header.map(|h| v.pad_top + (v.prefix(h) - v.layout_origin) as f32);
            let (pad_left, pad_right) = (v.pad_left, v.pad_right);
            // Dev installs the stored source before the children loop, releasing the old indexed
            // builder before the kept rows and copied texts it would overlap with.
            v.selection.pins.set_source(selectable::virtual_selection::Source::Stored);
            el.children = std::mem::take(&mut el.children).into_iter().enumerate().filter_map(|(i, mut child)| {
                if !v.is_mounted(i) {
                    collect_virtual_inputs(&child, path, i, inert || disabled, self.virtual_inputs);
                    if pinned.contains(&i) {
                        let before = v.selection.pins.texts().len();
                        selectable::virtual_selection::collect_row_into_pins(
                            &mut v.selection.pins, &child, path, &v.keys[i], i, list_group.as_deref(), inert, selection_off,
                        );
                        if let Some(fm) = frozen_texts && let Some((texts, _)) = v.selection.pins.text_buffers() {
                            selectable::freeze::apply_frozen_offscreen(&child, path, &v.keys[i], freeze_while_selected, in_secure, fm, &mut texts[before..]);
                        }
                    }
                    v.selection.stored.insert(i, child);
                    return None;
                }
                if pinned_header == Some(i) {
                    crate::el::virtual_rows::prepare_sticky_row(&mut child, Some((pinned_top.unwrap(), pad_left, pad_right)));
                } else if v.is_sticky_header(i) {
                    crate::el::virtual_rows::prepare_sticky_row(&mut child, None);
                }
                child.flags.set(ElFlags::VIRTUAL_MOUNT, v.mounts_quietly(i, self.commits));
                Some(child)
            }).collect();
        }
    }
}

/// The first of `nodes` at `path` that `keep` takes, as a scan finds it, but through `path_ids`
/// and `index` when they name a node at `path`: once `place` has run they index `nodes`.
fn node_at(path_ids: &HashMap<types::NodePath, NodeId>, index: &NodeIndex, nodes: &[Node], path: &str, keep: impl Fn(&Node) -> bool) -> Option<usize> {
    let scan = || nodes.iter().position(|n| n.path == path && keep(n));
    let found = path_ids.get(path).and_then(|id| index.get(id)).copied()
        .filter(|&i| nodes.get(i).is_some_and(|n| n.path == path && keep(n)))
        .or_else(scan);
    #[cfg(test)]
    assert_eq!(found, scan(), "finding {path:?} through its id differs from a scan");
    found
}

/// The direct children of `nodes[p]`, in order, found inside its subtree: the nodes after it
/// whose parent is it or comes after it. A measured tree is in tree order, exits not yet added.
fn children(nodes: &[Node], p: usize) -> impl Iterator<Item = usize> + '_ {
    let found = (p + 1..nodes.len()).take_while(move |&j| nodes[j].parent() >= Some(p)).filter(move |&j| nodes[j].parent() == Some(p));
    #[cfg(test)]
    assert!(found.clone().eq((0..nodes.len()).filter(|&j| nodes[j].parent() == Some(p))), "node {p}'s children lie outside its subtree");
    found
}

/// The `virtual_rows` lists in memo placeholder `el`'s shared subtree at `path`, with the scroll
/// viewport each windows against, as `window_tree` would find them. False when one can't be
/// windowed without expanding: a list built from children, or a memo given extra children.
#[derive(Clone, Copy)]
pub(in crate::runtime::commit) struct ScrollCtx<'a> {
    pub(super) path: &'a str, pub(super) sticky: bool, axes: crate::el::ScrollAxes,
    pub(super) bound_w: f32, pub(super) bound: f32, pub(super) exact_w: Option<f32>, pub(super) exact_h: Option<f32>,
    nested: bool, sole_child: bool, no_anchor: bool, pub(super) anchor: bool, pub(super) resize_proportion: bool,
    rtl: bool,
}

impl<'a> ScrollCtx<'a> {
    fn from_el(path: &'a str, sticky: bool, el: &El, bound_w: f32, bound: f32, flow: crate::el::Flow) -> Self {
        let (exact_w, exact_h) = resize_proportion::exact_size(&el.style);
        let e = el.cold.scroll_edges;
        Self { path, sticky, axes: el.cold.scroll_axes, bound_w, bound, exact_w, exact_h, nested: false, sole_child: true, no_anchor: e.no_anchor, anchor: e.anchor, resize_proportion: e.resize_proportion, rtl: flow == crate::el::Flow::Rtl }
    }
}

/// Returns `Some(idx)` when `children[idx]` is the unique in-flow child (neither `Display::None`
/// nor `Position::Absolute`), or `None` when zero or multiple in-flow siblings exist.
#[inline]
fn sole_in_flow_child_index(children: &[El]) -> Option<usize> {
    let mut found = None;
    for (i, c) in children.iter().enumerate() {
        let in_flow = c.style.display() != taffy::style::Display::None
            && c.style.position() != taffy::style::Position::Absolute;
        if in_flow {
            if found.is_some() { return None; }
            found = Some(i);
        }
    }
    found
}

struct OwnedScrollCtx {
    path: String, sticky: bool, axes: crate::el::ScrollAxes, bound_w: f32, bound: f32,
    exact_w: Option<f32>, exact_h: Option<f32>, nested: bool, sole_child: bool, no_anchor: bool, anchor: bool, resize_proportion: bool, rtl: bool,
}

impl OwnedScrollCtx {
    fn from_ctx(c: ScrollCtx<'_>) -> Self {
        Self { path: c.path.to_owned(), sticky: c.sticky, axes: c.axes, bound_w: c.bound_w, bound: c.bound, exact_w: c.exact_w, exact_h: c.exact_h, nested: c.nested, sole_child: c.sole_child, no_anchor: c.no_anchor, anchor: c.anchor, resize_proportion: c.resize_proportion, rtl: c.rtl }
    }
    fn as_ref(&self) -> ScrollCtx<'_> {
        ScrollCtx { path: self.path.as_str(), sticky: self.sticky, axes: self.axes, bound_w: self.bound_w, bound: self.bound, exact_w: self.exact_w, exact_h: self.exact_h, nested: self.nested, sole_child: self.sole_child, no_anchor: self.no_anchor, anchor: self.anchor, resize_proportion: self.resize_proportion, rtl: self.rtl }
    }
}

fn exact_need_for_virtual(
    v: &crate::el::virtual_list::VirtualList,
    list_path: &str,
    scroll_path: &str,
    tx: &Tx,
    requests: &scroll::requests::Requests,
) -> crate::el::virtual_list::ExactNeed {
    use crate::el::virtual_list::ExactNeed;
    let mut need = ExactNeed::None;
    for r in requests.reveals() {
        if r.viewport == scroll_path {
            if r.at_end { return ExactNeed::All; }
            if let Some(row) = v.resolve_selector_row(list_path, &r.key) {
                need = need.merge(ExactNeed::PrefixThrough(row));
            }
        }
    }
    let Some(cold) = tx.cold().filter(|c| c.scrolls()) else { return need };
    if cold.scroll_bottom.iter().any(|(k, _)| crate::el::virtual_list::VirtualList::path_matches_selector(scroll_path, k) || crate::el::virtual_list::VirtualList::path_matches_selector(list_path, k))
        || cold.scroll_pages.iter().any(|(k, ..)| crate::el::virtual_list::VirtualList::path_matches_selector(scroll_path, k) || crate::el::virtual_list::VirtualList::path_matches_selector(list_path, k))
    {
        return ExactNeed::All;
    }
    for r in &cold.scroll_to {
        if element_path::in_scope(list_path, r.scope.as_deref())
            && let Some(row) = v.resolve_selector_row(list_path, &r.key)
        {
            need = need.merge(ExactNeed::PrefixThrough(row));
        }
    }
    for r in &cold.scroll_offsets {
        if r.anchor != ScrollKeyAnchor::None {
            if let Some(row) = v.resolve_selector_row(list_path, &r.key) {
                need = need.merge(ExactNeed::PrefixThrough(row));
            }
        } else if (if v.horizontal { r.x.is_some() } else { r.y.is_some() })
            && (crate::el::virtual_list::VirtualList::path_matches_selector(scroll_path, &r.key) || crate::el::virtual_list::VirtualList::path_matches_selector(list_path, &r.key))
        {
            return ExactNeed::All;
        }
    }
    need
}

type WindowedList<'e> = (String, &'e El, Option<OwnedScrollCtx>, f32, Option<String>, crate::el::Flow);

fn windowed_lists<'e>(el: &'e El, path: &str, scroll: Option<ScrollCtx<'_>>, bounds_xy: (f32, f32), group: Option<&str>, parent_flow: crate::el::Flow, out: &mut Vec<WindowedList<'e>>) -> bool {
    if !el.flags.has(ElFlags::HAS_VIRTUAL) {
        return true;
    }
    let (flow, _) = crate::el::step_direction(parent_flow, crate::el::DirEvent::of(el));
    let kids: &[El] = match el.memo_children() {
        Some(m) if el.children.is_empty() && !el.flags.has(ElFlags::MEMO_EXTENDED) => &m.children,
        Some(_) => return false,
        None => &el.children,
    };
    let bound_w = crate::el::virtual_list::width_bound(&el.style, bounds_xy.0);
    let bound = crate::el::virtual_list::height_bound(&el.style, bounds_xy.1);
    if el.cold.virtual_items.is_some() {
        return false;
    }
    let is_virtual = el.cold.virtual_estimate.is_some();
    let child_group = if el.flags.has(ElFlags::SELECTION_GROUP) { Some(path) } else { group };
    if is_virtual {
        if el.cold.virtual_rows.is_none() {
            return false;
        }
        out.push((path.to_owned(), el, scroll.map(OwnedScrollCtx::from_ctx), bound_w, child_group.map(str::to_owned), flow));
    }
    let scrolls_y = el.cold.scroll.is_some() && el.cold.scroll_axes.y();
    let scrolls_x = el.cold.scroll.is_some() && el.cold.scroll_axes.x();
    let bounds_x = crate::el::virtual_list::child_bounds_x(&el.style, scrolls_x, bound_w, kids);
    let bounds = crate::el::virtual_list::child_bounds(&el.style, scrolls_y, bound, kids);
    let scroll_allows_sole = el.cold.scroll.is_some()
        && el.cold.growth.is_none()
        && scrolls_y
        && !matches!(
            el.style.flex_direction(),
            taffy::style::FlexDirection::ColumnReverse
                | taffy::style::FlexDirection::Row
                | taffy::style::FlexDirection::RowReverse
        );
    let sole_in_flow_idx = scroll_allows_sole.then(|| sole_in_flow_child_index(kids)).flatten();
    let scroll = match el.cold.scroll {
        Some(s) => Some(ScrollCtx::from_el(path, s.stick_bottom, el, bound_w, bound, flow)),
        None => scroll.map(|sc| ScrollCtx { nested: sc.nested || is_virtual, sole_child: false, rtl: sc.rtl || flow == crate::el::Flow::Rtl, ..sc }),
    };
    kids.iter().enumerate().filter(|(_, c)| c.flags.has(ElFlags::HAS_VIRTUAL)).all(|(i, child)| {
        let child_scroll = scroll.map(|sc| ScrollCtx {
            sole_child: sc.sole_child && sole_in_flow_idx == Some(i),
            ..sc
        });
        windowed_lists(child, &node_path(path, child.key.as_deref(), i), child_scroll, (bounds_x.of(child), bounds.of(child)), child_group, flow, out)
    })
}

fn warn_virtual_once(key_warnings: &mut Option<Vec<String>>, site: String, message: String) {
    match key_warnings.as_mut() {
        Some(out) => {
            if !out.contains(&message) {
                out.push(message);
            }
        }
        None => {
            thread_local! {
                static WARNED: std::cell::RefCell<HashSet<String>> = Default::default();
            }
            if WARNED.with_borrow_mut(|warned| warned.insert(site)) {
                eprintln!("rune: {message}");
            }
        }
    }
}
