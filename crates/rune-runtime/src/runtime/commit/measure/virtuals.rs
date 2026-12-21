//! Virtual lists in a measurement: windowing each list before its element expands, building
//! its rows, and measuring them once laid out.
use super::*;

#[doc(hidden)] pub mod keeps;
#[doc(hidden)] pub mod nested_anchor;
#[doc(hidden)] pub mod resize_proportion;
#[doc(hidden)] pub mod scroll_ctx;
#[doc(hidden)] pub mod window;

#[doc(hidden)] pub use scroll_ctx::ScrollCtx;
#[doc(hidden)] pub use scroll_ctx::{collect_virtual_focus, collect_virtual_inputs, fixed_uniform_cell_height};
use scroll_ctx::{AxisScrollCtx, HintedIter, OwnedAxisScrollCtx, WindowedList, windowed_lists};

rune_core::tls::thread_local! {
    /// Per-pass uniform definite cell height `(grid_node_id, commits, height_bits)` recorded by
    /// `populate_virtual_children` and consumed once by `measure_virtuals_matching`.
    static UNIFORM_GRID_CELL_H: std::cell::Cell<Option<(NodeId, u64, u32)>> = const { std::cell::Cell::new(None) };
}

#[inline]
#[doc(hidden)] pub fn set_uniform_grid_cell_h(hint: Option<(NodeId, u64, u32)>) { UNIFORM_GRID_CELL_H.set(hint); }
impl Measurement<'_> {
    /// Finishes all row measurements before scene/growth mutation. Newly measured estimates
    /// above the viewport adjust the scroll offset by exactly the same amount.
    #[doc(hidden)] pub fn measure_virtuals_impl(&mut self, nodes: &[Node], taffy: &LayoutEngine, pin_bottom: bool, tx: Option<&Tx>) -> bool {
        self.measure_virtuals_matching(nodes, taffy, pin_bottom, tx, |_| true)
    }

    #[doc(hidden)] pub fn measure_virtuals_matching(&mut self, nodes: &[Node], taffy: &LayoutEngine, pin_bottom: bool, tx: Option<&Tx>, mut include: impl FnMut(&str) -> bool) -> bool {
        let uniform_grid_hint = UNIFORM_GRID_CELL_H.take();
        if self.virtuals.is_empty() { return false; }
        let mut vscratch = nested_anchor::take_virtual_measure_scratch();
        let nested_anchor::VirtualMeasureScratch { scrollport_ends, ordered } = &mut *vscratch;
        let park_env = self.committing.then(|| keeps::park_env(self));
        let virtuals = &mut *self.virtuals;
        let mut ctx = MeasureVirtualCtx {
            nodes, geom: types::NodeGeom::with_overrides(taffy, &self.next_overrides).with_origins(&self.next_origins), pin_bottom, tx, park_env, path_ids: self.path_ids, node_index: self.node_index,
            splice_undo: &mut self.splice_undo, scroll_requests: self.scroll_requests, scrolls: self.scrolls,
            resize_proportions: self.resize_proportions, touch_scroll: self.touch_scroll, pass: self.pass,
            committing: self.committing, motion: self.motion, commits: self.commits, reduced_motion: self.reduced_motion,
            viewport: self.viewport, scrollport_ends, uniform_grid_hint,
            windowed_pass: self.windowed_pass, hold_windows: self.hold_windows,
            parked_scroll_seed: self.parked_scroll_seed.as_deref(),
        };
        if virtuals.len() == 1 {
            let Some(path) = virtuals.keys().next() else { return false };
            if !include(path.as_str()) { return false; }
            let Some(ci) = node_at(ctx.path_ids, ctx.node_index, nodes, path.as_str(), |n| n.virtual_list()) else { return false };
            if nodes[ci].hidden() { return false; }
            let mut count = 0usize; super::scratch::push_ordered_path(ordered, &mut count, ci, path.as_str());
            return measure_one_virtual(&mut ctx, virtuals, ordered[0].1.as_str(), ci);
        }
        let mut retry = false;
        // Measure outer lists before inner ones in ascending `ci` pre-order so an outer list
        // shifts `scrolls[scroll_id].offset` before nested lists run `v.locate`.
        let mut count = 0usize;
        for p in virtuals.keys() {
            if include(p) && let Some(ci) = node_at(ctx.path_ids, ctx.node_index, nodes, p, |n| n.virtual_list()) && !nodes[ci].hidden() {
                super::scratch::push_ordered_path(ordered, &mut count, ci, p.as_str());
            }
        }
        if count > 1 { rune_core::sort::small_sort_unstable_by(&mut ordered[..count], |a, b| a.0 < b.0); }
        for (ci, path) in &ordered[..count] { retry |= measure_one_virtual(&mut ctx, virtuals, path.as_str(), *ci); }
        retry
    }

    /// `bounds_xy` is the most `el` can be `(wide, tall)` before layout; `scroll`
    /// is the scroll viewport `el` is the content of.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn window_tree_impl(&mut self, el: &mut El, parent: &str, index: usize, scroll: Option<ScrollCtx<'_>>, tx: &Tx, force_all: bool, bounds_xy: (f32, f32), inert: bool, disabled: bool, selection_off: bool, freeze_while_selected: bool, in_secure: bool, group: Option<&str>, parent_sx: bool, keep_windows: bool, in_region: bool) {
        self.node_index.clear_same_grid();
        UNIFORM_GRID_CELL_H.set(None);
        let mut ctx = AxisScrollCtx::from_single(scroll);
        ctx.in_whole_rows = !parent.is_empty() && self.committed_node(parent).is_some_and(|p| self.nodes[p].in_whole_rows());
        self.window_tree_axis(el, parent, index, ctx, tx, force_all, bounds_xy, inert, disabled, selection_off, freeze_while_selected, in_secure, group, parent_sx, keep_windows, in_region, crate::el::Flow::Ltr);
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn window_tree_inner_impl(&mut self, el: &mut El, parent: &str, index: usize, scroll: Option<ScrollCtx<'_>>, tx: &Tx, force_all: bool, bounds_xy: (f32, f32), inert: bool, disabled: bool, selection_off: bool, freeze_while_selected: bool, in_secure: bool, group: Option<&str>, parent_sx: bool, keep_windows: bool, in_region: bool, parent_flow: crate::el::Flow) {
        self.node_index.clear_same_grid();
        UNIFORM_GRID_CELL_H.set(None);
        let mut ctx = AxisScrollCtx::from_single(scroll);
        ctx.in_whole_rows = !parent.is_empty() && self.committed_node(parent).is_some_and(|p| self.nodes[p].in_whole_rows());
        self.window_tree_axis(el, parent, index, ctx, tx, force_all, bounds_xy, inert, disabled, selection_off, freeze_while_selected, in_secure, group, parent_sx, keep_windows, in_region, parent_flow);
    }

    #[allow(clippy::too_many_arguments)]
    fn window_tree_axis(&mut self, el: &mut El, parent: &str, index: usize, scroll: AxisScrollCtx<'_>, tx: &Tx, force_all: bool, bounds_xy: (f32, f32), inert: bool, disabled: bool, selection_off: bool, freeze_while_selected: bool, in_secure: bool, group: Option<&str>, parent_sx: bool, keep_windows: bool, in_region: bool, parent_flow: crate::el::Flow) {
        if !el.flags.has(ElFlags::HAS_VIRTUAL) {
            return;
        }
        self.windowed_pass = true;
        let (flow, _) = crate::el::step_direction(parent_flow, crate::el::DirEvent::of(el));
        let path = node_path(parent, el.key.as_deref(), index);
        let el_instant = scroll.el_instant(el);
        let growth_link = scroll.pending_link(el, path.as_str());
        let scroll = scroll.enter_el(el, growth_link.as_ref(), el_instant);
        // A memo reused whole (live or warm-parked) whose lists mount what the last commit did
        // stays a placeholder, so flattening reuses or warm-splices its nodes, rows included.
        let _ = parent_sx;
        if keep_windows && self.keeps_windows(el, &path, scroll, tx, force_all, bounds_xy, group, parent_flow, in_secure) {
            return;
        }
        let memo_region = el
            .cold
            .memo_ref()
            .or_else(|| el.cold.get().and_then(|c| c.expanded_memo.as_deref()))
            .map(|b| b.region);
        let had_memo = el.cold.has_memo();
        let root_matches = el.memo_built().is_some_and(|b| memo_reuse::same_root_el(el, b, false));
        el.expand_memo();
        // Caller-applied modifiers on a memo root (e.g. `.opacity(..)` or `.py(..)` on a region
        // whose root is a `virtual_rows` list) must not be recorded as the memo's canonical slice.
        if had_memo && !root_matches && let Some(r) = el.cold.rare_get_mut_if_some() {
            r.expanded_memo = None;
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
            let can_flat_list = in_region && (!had_memo || root_matches);
            if keep_windows && can_flat_list && self.keeps_list_window(el, &path, estimate, scroll, bound_w, tx, force_all, group, flow, in_secure) {
                return;
            }
            let record_list_id = (can_flat_list && crate::memo::el_flatten_reusable(el))
                .then(|| el.cold.virtual_rows.as_ref().map(|r| r.id))
                .flatten();
            let w = match self.windowed.remove(&path) {
                Some(w) => w,
                None => self.window(el, &path, estimate, scroll, bound_w, tx, force_all, flow),
            };
            let source = el.cold.rare_get_mut_if_some().and_then(|r| r.virtual_rows.take());
            for (i, key) in w.renamed {
                el.children[i].key.set_text(key);
            }
            if (cfg!(feature = "hot") || crate::el::used::virtual_grid_used()) && let Some((cols, cell_w)) = w.grid_columns {
                let v = self.virtuals.get_mut(&path).expect("windowed");
                v.apply_grid_style(&mut el.style, cols, cell_w, w.pad_start, w.pad_end);
                let same_grid = (w.same && !v.keys.is_empty() && !v.shown.is_empty())
                    .then(|| self.path_ids.get(path.as_str()).copied())
                    .flatten();
                self.node_index.record_same_grid(same_grid);
            } else if w.horizontal {
                el.style.set_pad_left(w.pad_start);
                el.style.set_pad_right(w.pad_end);
            } else {
                el.style.set_pad_top(w.pad_start);
                el.style.set_pad_bottom(w.pad_end);
            }
            self.populate_virtual_children(el, &path, source, inert, disabled, selection_off, freeze_while_selected, in_secure, group, flow);
            if let Some(id) = record_list_id {
                el.cold_mut().virtual_flat = crate::el::VirtualFlat::Record(id);
            }
        } else if let Some(source) = el.cold.virtual_items.clone() {
            assert!(el.children.is_empty(), "`.virtual_items(..)` at {path:?} builds its own items; it takes no children");
            let enclosing = self.retained.enclosing_id(&path);
            let build = |this: &mut Self| {
                this.virtual_items.populate_rebuild(
                    &path,
                    source,
                    force_all,
                    this.focused,
                    this.key_diagnostics,
                    this.virtual_culled,
                )
            };
            el.children = match enclosing {
                Some(region_id) => crate::memo::in_retained_region(region_id, || build(self)),
                None => build(self),
            };
            for c in &el.children {
                el.flags.propagate_from(c.flags);
            }
        }
        let scrolls_y = el.cold.scroll.is_some() && el.cold.scroll_axes.y();
        let scrolls_x = el.cold.scroll.is_some() && el.cold.scroll_axes.x();
        let bounds_x = crate::el::virtual_list::child_bounds_x(&el.style, scrolls_x, bound_w, &el.children);
        let bounds = crate::el::virtual_list::child_bounds(&el.style, scrolls_y, bound, &el.children);
        // A virtual stack windows against the nearest scroll viewport around it, its rows' lists
        // included: a list in a row windows against the same viewport (`VirtualList::nested`).
        let (scroll, sole_in_flow_idx) = scroll.step_for_children(path.as_str(), el, &el.children, scrolls_y, is_virtual, bound_w, bound, flow);
        let child_sx = el.cold.scroll.is_some() && el.cold.scroll_axes.x();
        let child_group = if el.flags.has(ElFlags::SELECTION_GROUP) { Some(path.as_str()) } else { group };
        let mut child_flags = ElFlags::default();
        for (i, child) in el.children.iter_mut().enumerate() {
            if !child.flags.has(ElFlags::HAS_VIRTUAL) { continue; }
            let child_scroll = scroll.for_child(sole_in_flow_idx == Some(i));
            let cb = (bounds_x.of(child), bounds.of(child));
            self.window_tree_axis(child, &path, i, child_scroll, tx, force_all, cb, inert, disabled, selection_off, freeze_while_selected, in_secure, child_group, child_sx, keep_windows, in_region, flow);
            child_flags.propagate_from(child.flags);
        }
        el.flags.propagate_from(child_flags);
    }

    #[inline]
    fn can_keep_at(&self, path: &str, force_all: bool) -> bool {
        !force_all && matches!(self.pass, Pass::First) && !self.retained.has_under(path)
    }

    #[allow(clippy::too_many_arguments)]
    fn window_and_check_kept(
        &mut self, el: &El, path: &str, estimate: f32, scroll: AxisScrollCtx<'_>,
        el_bound_w: f32, list_group: Option<&str>, tx: &Tx, force_all: bool, flow: crate::el::Flow,
    ) -> (bool, Window) {
        let held = self.virtuals.get(path).is_some_and(|v| {
            v.mounted.is_some() && v.selection.scope.group_path.as_deref() == list_group && v.row_reads.hold()
        });
        let w = match self.windowed.remove(path) {
            Some(w) => w,
            None => self.window(el, path, estimate, scroll, el_bound_w, tx, force_all, flow),
        };
        let v = self.virtuals.get_mut(path).expect("windowed");
        (keeps::keeps_mounted(v, path, held, w.same, self.focused), w)
    }

    /// Whether memo placeholder `el` at `path` can stay one: a region's, flattened by the last
    /// commit, whose virtual lists are index-built and mount the rows, at the padding, that commit
    /// did (`VirtualList::mounted`), with what their rows read unchanged (`VirtualList::row_reads`)
    /// and no focused or selected row built off screen. Its lists are windowed either way, once:
    /// when it can't stay, `window_tree` applies these windows to the expanded subtree.
    #[allow(clippy::too_many_arguments)]
    fn keeps_windows(&mut self, el: &El, path: &str, scroll: AxisScrollCtx<'_>, tx: &Tx, force_all: bool, bounds_xy: (f32, f32), group: Option<&str>, parent_flow: crate::el::Flow, in_secure: bool) -> bool {
        let Some(built) = el.memo_built() else { return false };
        if !built.region || !built.reusable || built.has_retained || !self.can_keep_at(path, force_all) || !memo_reuse::same_root_el(el, built, false) {
            return false;
        }
        if !self.memo_reuse.flattened.contains_key(&built.id) || crate::memo::is_dead_built_id(built.id) {
            return keeps::keeps_parked_windows(self, el, built, path, scroll, tx, force_all, bounds_xy, group, parent_flow, in_secure);
        }
        let mut lists = Vec::new();
        // An outer memo that couldn't stay windowed these lists already: they apply as picked.
        if !windowed_lists(el, path, scroll, bounds_xy, group, parent_flow, &mut lists)
            || lists.iter().any(|(p, ..)| self.windowed.contains_key(p))
        {
            return false;
        }
        let Some(nested_candidates) = keeps::collect_nested_for_memo(self, path, &lists, tx.relayout) else {
            return false;
        };
        let mut all_kept = true;
        let mut kept = Vec::with_capacity(lists.len());
        let mut outer_meta: Vec<(String, OwnedAxisScrollCtx, Option<String>)> =
            Vec::with_capacity(if nested_candidates.is_empty() { 0 } else { lists.len() });
        for (list_path, list_el, list_scroll, list_bound_w, list_group, list_flow) in lists {
            let Some(estimate) = list_el.cold.virtual_estimate else { return false };
            let (ok, w) = self.window_and_check_kept(list_el, &list_path, estimate, list_scroll.as_ref(), list_bound_w, list_group.as_deref(), tx, force_all, list_flow);
            all_kept &= ok;
            self.windowed.insert(list_path.clone(), w);
            if !nested_candidates.is_empty() { outer_meta.push((list_path.clone(), list_scroll, list_group)); }
            kept.push(list_path);
        }
        if !all_kept {
            return false;
        }
        let meta_refs: Vec<_> = outer_meta.iter().map(|(p, s, g)| keeps::OuterKeepMeta { path: p, scroll: s.as_ref(), group: g.as_deref() }).collect();
        let Some(kept_nested) = keeps::verify_nested_lists(self, &nested_candidates, &meta_refs, tx, force_all) else {
            return false;
        };
        keeps::commit_kept_memo(self, kept, kept_nested);
        UNIFORM_GRID_CELL_H.set(None);
        true
    }

    /// Keeps a single `virtual_rows` list's mounted rows inside a kept `region` whose enclosing
    /// placeholder could not stay whole (e.g. a sibling `text_input` or another list that moved).
    #[allow(clippy::too_many_arguments)]
    fn keeps_list_window(&mut self, el: &mut El, path: &str, estimate: f32, scroll: AxisScrollCtx<'_>, el_bound_w: f32, tx: &Tx, force_all: bool, group: Option<&str>, flow: crate::el::Flow, in_secure: bool) -> bool {
        let Some(rows_id) = el.cold.virtual_rows.as_ref().map(|r| r.id) else { return false };
        if !self.can_keep_at(path, force_all) || !crate::memo::el_flatten_reusable(el) {
            return false;
        }
        if !self.memo_reuse.flattened_lists.contains_key(&rows_id.get()) {
            return keeps::keeps_parked_list_window(self, el, rows_id, path, estimate, scroll, el_bound_w, tx, force_all, group, flow, in_secure);
        }
        let Some(nested_candidates) = keeps::collect_nested_for_list(self, path, tx.relayout) else {
            return false;
        };
        let list_group = if el.flags.has(ElFlags::SELECTION_GROUP) { Some(path) } else { group };
        let (ok, w) = self.window_and_check_kept(el, path, estimate, scroll, el_bound_w, list_group, tx, force_all, flow);
        let meta = [keeps::OuterKeepMeta { path, scroll, group: list_group }];
        let Some(kept_nested) = ok.then(|| keeps::verify_nested_lists(self, &nested_candidates, &meta, tx, force_all)).flatten() else {
            self.windowed.insert(path.to_owned(), w);
            return false;
        };
        keeps::commit_kept_single(self, path, kept_nested);
        el.cold_mut().virtual_flat = crate::el::VirtualFlat::Reuse(rows_id);
        UNIFORM_GRID_CELL_H.set(None);
        true
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn populate_virtual_children(&mut self, el: &mut El, path: &str, source: Option<Rc<crate::el::virtual_rows::RowSource>>, inert: bool, disabled: bool, selection_off: bool, freeze_while_selected: bool, in_secure: bool, group: Option<&str>, flow: crate::el::Flow) {
        let state = self.app.states_ref();
        let frozen_texts = self.frozen_texts;
        let enclosing_region = self.retained.enclosing_id(path);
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
            let same_grid_id = (v.is_grid() && !el.style.is_hidden() && !el.style.whole_rows_column())
                .then(|| self.path_ids.get(path).copied().filter(|&gid| self.node_index.is_same_grid(gid)))
                .flatten();
            let mut uniform_h: Option<u32> = None;
            let mut uniform_ok = same_grid_id.is_some()
                && v.pinned_headers.is_empty()
                && v.sticky_headers.is_none()
                && v.grid_full_rows.is_none();
            // What the rows read, so a memo holding the list can keep them while it holds.
            let ((), reads) = rows.record(|| {
                let mut run_body = || {
                    #[cfg(debug_assertions)]
                    if v.append_only_fast {
                        for i in v.mounted_indices() { v.check_append_row_key(path, i, self.commits, &rows, state); }
                    }
                    let pinned_geoms = pinned_headers_geom(v);
                    let sticky_headers = v.sticky_headers.clone();
                    let full_rows = v.grid_full_rows.clone();
                    let full_row_w = v.grid_full_row_width();
                    let key_diagnostics = &mut *self.key_diagnostics;
                    let splice_undo = &mut self.splice_undo;
                    let mut repair_path = String::new();
                    let list_seed = crate::memo::virtual_list_seed(path);
                    let mut build = |i: usize, rk: &crate::el::virtual_list::RowKey| {
                        let key_bytes = rk.as_bytes();
                        let mut row = crate::memo::in_virtual_row_lazy_bytes(list_seed, key_bytes, || rows.build_row(state, i));
                        // Memo rows already carry their key. Keep that allocation when it agrees
                        // with the source; the source still wins over any different builder key.
                        if row.key.as_bytes() != Some(key_bytes) { row.key.set_from_row_key(rk); }
                        // The view's key repair ran before these rows existed.
                        let plain_clean = !row.cold.has_memo() && match row.children.as_slice() {
                            [] => true,
                            [only] => only.children.is_empty() && !only.cold.has_memo(),
                            kids => kids.iter().all(|c| c.key.as_bytes().is_none() && c.children.is_empty() && !c.cold.has_memo()),
                        };
                        if plain_clean || crate::input::key_diagnostics::clean(&row) { return row; }
                        let key = rk.as_str();
                        repair_path.clear();
                        repair_path.reserve(path.len() + 1 + key.len());
                        repair_path.push_str(path);
                        repair_path.push('/');
                        repair_path.push_str(key);
                        key_diagnostics.record_duplicates(crate::input::key_diagnostics::repair_at(&mut row, &repair_path));
                        row
                    };
                    // A focused field's row and a selection's pinned end rows are built unmounted.
                    let under = |f: &str| f.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'));
                    let focused = v.focused_row.as_deref().filter(|_| self.focused.is_some_and(under))
                        .and_then(|key| v.index_of(key)).filter(|&i| !v.is_mounted(i));
                    let pinned = unmounted_pinned_indices(v);
                    if let Some(i) = focused {
                        let row = build(i, &v.keys[i]);
                        collect_virtual_inputs(&row, path, i, inert || disabled, in_secure, self.virtual_inputs);
                        if let Some(fp) = self.focused {
                            let ctx = crate::runtime::input::focus::virtual_focus::CollectVirtualFocusCtx { list_path: path, row_index: i, focused_path: fp, inert, disabled, in_secure, flow };
                            collect_virtual_focus(&row, &v.keys[i], &ctx, self.virtual_focus);
                        }
                        if pinned.contains(&i) {
                            collect_offscreen_pin(&mut v.selection.pins, &row, path, &v.keys[i], i, list_group.as_deref(), inert, selection_off, freeze_while_selected, in_secure, frozen_texts, state);
                        }
                    }
                    for i in pinned {
                        if Some(i) == focused { continue; }
                        let row = build(i, &v.keys[i]);
                        collect_offscreen_pin(&mut v.selection.pins, &row, path, &v.keys[i], i, list_group.as_deref(), inert, selection_off, freeze_while_selected, in_secure, frozen_texts, state);
                    }
                    let commits = self.commits;
                    let mut row_flags = ElFlags::default();
                    let old_children = std::mem::take(&mut el.children);
                    if old_children.capacity() > 0 { crate::el::pool::recycle_children(old_children); }
                    let has_special_rows = !pinned_geoms.is_empty() || sticky_headers.is_some() || full_rows.is_some();
                    let mounted = v.mounted_indices();
                    crate::el::pool::extend_children(&mut el.children, mounted.map(|i| {
                        let quiet = v.mounts_quietly(i, commits);
                        let mut row = build(i, &v.keys[i]);
                        row_flags.propagate_from(row.flags);
                        if has_special_rows {
                            let sticky_depth = sticky_headers.as_deref().and_then(|hs| hs.binary_search_by_key(&i, |&(h, _)| h).ok().map(|p| hs[p].1));
                            let is_full_row = full_rows.as_deref().is_some_and(|fr| fr.binary_search_by_key(&i, |e| e.item).is_ok());
                            finish_mounted_row(&mut row, i, pinned_geoms.as_slice(), sticky_depth, is_full_row.then_some(full_row_w), quiet);
                        } else {
                            row.flags.set(ElFlags::VIRTUAL_MOUNT, quiet);
                        }
                        if uniform_ok {
                            match fixed_uniform_cell_height(&row) {
                                Some(h) if uniform_h.is_none() || uniform_h == Some(h.to_bits()) => uniform_h = Some(h.to_bits()),
                                _ => uniform_ok = false,
                            }
                        }
                        let no_anchor = row.cold.get().is_some_and(|c| c.scroll_edges.no_anchor);
                        if let Some(undo) = splice_undo.as_mut() { undo.record_no_anchor(path, v, i, no_anchor); }
                        v.set_row_no_anchor(i, no_anchor);
                        row
                    }));
                    el.flags.propagate_from(row_flags);
                };
                match enclosing_region {
                    Some(region_id) => crate::memo::in_retained_region(region_id, run_body),
                    None => run_body(),
                }
            });
            if let Some(gid) = same_grid_id {
                UNIFORM_GRID_CELL_H.set(uniform_ok.then_some(uniform_h).flatten().map(|hb| (gid, self.commits, hb)));
            } else if v.is_grid() {
                UNIFORM_GRID_CELL_H.set(None);
            }
            v.reanchor_if_excluded();
            v.row_reads = reads;
            // Rows a pass that doesn't commit built aren't the nodes a memo would keep.
            if !self.committing { v.mounted = None; }
            v.selection.pins.set_source(selectable::virtual_selection::Source::Rebuild(rows));
        } else {
            if self.pass.reveals() && el.cold.focus.reveal_selected {
                let selected = el.children.iter().find(|c| c.cold.focus.selected).and_then(|c| c.key.as_deref().map(crate::el::virtual_list::RowKey::from));
                if selected != v.selected_row {
                    v.reveal_selected = selected.clone();
                    v.selected_row = selected;
                }
            }
            #[cfg(debug_assertions)]
            crate::runtime::tooling_hooks::overbuilt(path, el.cold.virtual_source, el.children.len(), v.range.len());
            let pinned = unmounted_pinned_indices(v);
            for (i, child) in el.children.iter().enumerate() {
                if let Some(undo) = self.splice_undo.as_mut() {
                    undo.record_no_anchor(path, v, i, child.cold.scroll_edges.no_anchor);
                }
                v.set_row_no_anchor(i, child.cold.scroll_edges.no_anchor);
            }
            v.reanchor_if_excluded();
            let pinned_geoms = pinned_headers_geom(v);
            let full_row_w = v.grid_full_row_width();
            // Dev installs the stored source before the children loop, releasing the old indexed
            // builder before the kept rows and copied texts it would overlap with.
            v.selection.pins.set_source(selectable::virtual_selection::Source::Stored);
            let mut prev_children = std::mem::take(&mut el.children);
            let prev_len = prev_children.len();
            let mounted_count = if v.is_col_windowed() {
                v.mounted_indices().filter(|&i| i < prev_len).count()
            } else {
                v.range.end.min(prev_len).saturating_sub(v.range.start.min(prev_len))
                    + v.pinned_headers.as_slice().iter().filter(|&&h| h < prev_len && !v.range.contains(&h)).count()
            };
            let focused_in_list = self.focused.filter(|f| f.strip_prefix(path).is_some_and(|r| r.starts_with('/')));
            let mut row_flags = ElFlags::default();
            crate::el::pool::extend_children(
                &mut el.children,
                HintedIter {
                    remaining: mounted_count,
                    iter: prev_children.drain(..).enumerate().filter_map(|(i, mut child)| {
                        if !v.is_mounted(i) {
                            collect_virtual_inputs(&child, path, i, inert || disabled, in_secure, self.virtual_inputs);
                            if let Some(fp) = focused_in_list && self.virtual_focus.is_none() && v.focused_row.as_deref().is_none_or(|fk| v.keys[i].as_str() == fk) {
                                let ctx = crate::runtime::input::focus::virtual_focus::CollectVirtualFocusCtx { list_path: path, row_index: i, focused_path: fp, inert, disabled, in_secure, flow };
                                collect_virtual_focus(&child, &v.keys[i], &ctx, self.virtual_focus);
                            }
                            if pinned.contains(&i) {
                                collect_offscreen_pin(&mut v.selection.pins, &child, path, &v.keys[i], i, list_group.as_deref(), inert, selection_off, freeze_while_selected, in_secure, frozen_texts, state);
                            }
                            v.selection.stored.insert(i, child);
                            return None;
                        }
                        row_flags.propagate_from(child.flags);
                        let sticky_depth = v.sticky_header_depth(i);
                        let full_row = v.is_grid_full_row(i).then_some(full_row_w);
                        let quiet = v.mounts_quietly(i, self.commits);
                        finish_mounted_row(&mut child, i, pinned_geoms.as_slice(), sticky_depth, full_row, quiet);
                        Some(child)
                    }),
                },
            );
            crate::el::pool::recycle_children(prev_children);
            el.flags.propagate_from(row_flags);
        }
    }
}

struct MeasureVirtualCtx<'a, 'b> {
    #[doc(hidden)] pub nodes: &'b [Node],
    geom: types::NodeGeom<'a>,
    pin_bottom: bool,
    #[doc(hidden)] pub tx: Option<&'b Tx>,
    park_env: Option<crate::el::virtual_list::VirtualParkEnv>,
    #[doc(hidden)] pub path_ids: &'a HashMap<types::NodePath, NodeId>,
    node_index: &'a NodeIndex,
    splice_undo: &'a mut Option<retained::VirtualSpliceCheckpoint>,
    scroll_requests: &'a scroll::requests::Requests,
    #[doc(hidden)] pub scrolls: &'a mut HashMap<NodeId, ScrollState>,
    #[doc(hidden)] pub resize_proportions: &'a mut measure::ResizeProportions,
    touch_scroll: &'a mut Option<scroll_touch::TouchScroll>,
    pass: measure::Pass,
    committing: bool,
    motion: Option<&'a tracks::MotionState>,
    #[doc(hidden)] pub commits: u64,
    reduced_motion: bool,
    #[doc(hidden)] pub viewport: (f32, f32),
    scrollport_ends: &'a mut HashMap<(usize, bool), f64>,
    uniform_grid_hint: Option<(NodeId, u64, u32)>,
    windowed_pass: bool,
    hold_windows: bool,
    parked_scroll_seed: Option<&'a ParkedScrollSeed>,
}

fn measure_one_virtual(
    ctx: &mut MeasureVirtualCtx<'_, '_>,
    virtuals: &mut HashMap<String, crate::el::virtual_list::VirtualList>,
    path: &str,
    ci: usize,
) -> bool {
    let nodes = ctx.nodes;
    let mut retry = false;
    let unsettled = if !ctx.pass.forced() && virtuals.len() > 1 {
        nested_anchor::unsettled_nested_rows(nodes, ctx.geom, virtuals, path, ci, ctx.path_ids, ctx.node_index, ctx.scrolls, ctx.scroll_requests, ctx.pin_bottom, ctx.motion, virtual_list::enclosing_growth::TreeGrowthMode::PreApply { tx: ctx.tx, first: ctx.commits == 0, reduced_motion: ctx.reduced_motion, viewport: ctx.viewport, geom: ctx.geom })
    } else { Vec::new() };
    let (horizontal, sole_scroll_child, nested, si) = {
        let Some(v) = virtuals.get_mut(path) else { return false };
    if v.is_grid() {
        let same_grid = ctx.splice_undo.is_none() && !v.keys.is_empty() && ctx.node_index.is_same_grid(nodes[ci].id);
        let skip_grid_measure = same_grid && ctx.node_index.last_solve_taffy_visits() == Some(0);
        let uniform_h = (!skip_grid_measure && ctx.splice_undo.is_none() && !v.keys.is_empty() && !v.has_grid_full_rows() && v.pinned_headers.is_empty() && !nodes[ci].in_whole_rows())
            .then_some(ctx.uniform_grid_hint).flatten()
            .filter(|&(gid, commits, hb)| gid == nodes[ci].id && commits == ctx.commits && nodes.get(ci + 1).is_none_or(|c| c.parent() != Some(ci) || ctx.geom.h(c).to_bits() == hb))
            .map(|(_, _, hb)| f32::from_bits(hb));
        if let Some(h) = uniform_h {
            for r in v.mounted_row_range() { v.set_row_height(r, h); }
        } else if !skip_grid_measure {
            let items = children(nodes, ci).map(|c| &nodes[c]).map(|n| (n.key.as_deref(), ctx.geom.h(n), n.scroll_edges.no_anchor));
            let splice_undo = &mut *ctx.splice_undo;
            measure_grid_children(v, items, |v, ev| if let Some(undo) = splice_undo.as_mut() {
                match ev { GridMeasureUndo::Row(r) => undo.record_measured_row(path, v, r), GridMeasureUndo::NoAnchor(idx, na) => undo.record_no_anchor(path, v, idx, na) }
            });
        }
        let actual_w = ctx.geom.w(&nodes[ci]);
        let spec = crate::el::virtual_list::VirtualGridSpec {
            cell_w: v.grid_cell_w,
            cols: v.grid_fixed_cols,
        };
        let actual_cols =
            spec.cols_for_width(actual_w, v.pad_left, v.pad_right, v.grid_col_gap);
        let full_row_w_mismatch = v.has_grid_full_rows()
            && actual_w.is_finite()
            && actual_w > 0.0
            && (actual_w - v.grid_avail_w).abs() > 0.5;
        if actual_cols != v.grid_cols || full_row_w_mismatch {
            v.grid_measured_width = Some(actual_w);
            retry = !ctx.pass.forced();
        } else {
            v.grid_measured_width = None;
        }
        if v.grid_col_window_ok {
            let sxi = node_at(ctx.path_ids, ctx.node_index, nodes, v.grid_scroll_x_path(), |_| true);
            if let Some(sxi) = sxi
                && scroll_ctx::update_grid_x_measured(nodes, ctx.geom, ci, sxi, ctx.scrolls, v)
            {
                retry = !ctx.pass.forced();
            }
        }
    } else {
        let mut expected = v.mounted_indices();
        let mut in_lockstep = true;
        for (c, n) in children(nodes, ci).map(|c| (c, &nodes[c])) {
            let Some(key) = n.key.as_deref() else { continue };
            let idx = if in_lockstep
                && let Some(cand) = expected.next()
                && v.keys.get(cand).is_some_and(|k| k.as_str() == key)
            {
                Some(cand)
            } else {
                in_lockstep = false;
                v.index_of(key)
            };
            if let Some(idx) = idx {
                let skip = !unsettled.is_empty() && unsettled.contains(&c);
                if let Some(undo) = ctx.splice_undo.as_mut() {
                    if !skip { undo.record_measured_row(path, v, idx); }
                    undo.record_no_anchor(path, v, idx, n.scroll_edges.no_anchor);
                }
                if !skip { v.set_row_height(idx, if v.horizontal { ctx.geom.w(n) } else { ctx.geom.h(n) }); }
                v.set_row_no_anchor(idx, n.scroll_edges.no_anchor);
            }
        }
    }
        if let Some(env) = ctx.park_env {
            v.note_measured_layout(if v.horizontal { ctx.geom.h(&nodes[ci]) } else { ctx.geom.w(&nodes[ci]) }, env);
        }
        let Some(si) = node_at(ctx.path_ids, ctx.node_index, nodes, &v.scroll_path, |_| true) else { return retry };
        if nodes[si].hidden() { return retry; }
        (v.horizontal, v.sole_scroll_child, v.nested, si)
    };
    let scroll = &nodes[si];
    let Some(scroll_spec) = scroll.scroll else { return retry };
    let (vp_ext, c_pos, s_pos, c_ext) = if horizontal {
        (ctx.geom.w(scroll), ctx.geom.origin(ci)[0], ctx.geom.origin(si)[0], ctx.geom.w(&nodes[ci]))
    } else {
        (ctx.geom.h(scroll), ctx.geom.origin(ci)[1], ctx.geom.origin(si)[1], ctx.geom.h(&nodes[ci]))
    };
    let origin_above = if horizontal { 0.0 } else { virtual_layout_origin_between_in(nodes, virtuals, ci, Some(si)) };
    let top = (f64::from(c_pos - s_pos) + origin_above).max(0.0);
    let tail = if !sole_scroll_child {
        let end = nested_anchor::scrollport_logical_end(ctx.scrollport_ends, nodes, ctx.geom, virtuals, si, horizontal);
        let self_omitted = if horizontal { 0.0 } else { virtual_omitted_under_in(nodes, virtuals, ci, &scroll.path) };
        (end - (f64::from(c_pos) + origin_above + f64::from(c_ext) + self_omitted)).max(0.0)
    } else { 0.0 };
    let seeded = (!horizontal && !nested && ctx.pass.trusts_estimates() && ctx.scrolls.get(&scroll.id).is_none())
        .then_some(ctx.parked_scroll_seed).flatten()
        .filter(|s| s.list_path.as_ref() == path && s.scroll_path.as_ref() == scroll.path.as_str());
    let fallback_offset = seeded.map_or(0.0, |s| s.raw_to);
    let raw_off = ctx.scrolls.get(&scroll.id).map_or(fallback_offset, |s| if horizontal { s.x.offset } else { s.offset });
    let can_anchor = !nested || nested_anchor::may_own_anchor(virtuals, path, true, &scroll.path, horizontal, top, true, raw_off);
    let scroll_ins = ctx.geom.inset(scroll);
    let vp_end_inset = if horizontal {
        match scroll.flow() { crate::el::Flow::Ltr => scroll_ins[2], crate::el::Flow::Rtl => scroll_ins[0] }
    } else {
        scroll_ins[3]
    }.max(0.0);
    let v = virtuals.get_mut(path).expect("virtual list");
    let prev_geom = resize_proportion::PreMeasureScrollGeom {
        viewport: v.viewport,
        end_inset: v.viewport_end_inset,
        top: seeded.map_or(v.top, |s| s.top),
        tail: if v.nested || !v.sole_scroll_child { v.tail } else { 0.0 },
    };
    v.viewport = vp_ext;
    v.viewport_end_inset = vp_end_inset;
    v.top = top;
    v.tail = tail;
    if !can_anchor { v.anchor = None; v.anchor_offset = None; }
    let sticky = !v.horizontal && scroll_spec.stick_bottom;
    let kept = ctx.scroll_requests.keeps().any(|k| k.viewport == v.scroll_path);
    let held = !v.horizontal && sticky
        && (ctx.pin_bottom || (!kept && seeded.is_none() && ctx.scrolls.get(&scroll.id).is_none_or(|s| s.pinned())));
    let owned = ctx.scroll_requests.owns(&v.scroll_path);
    let anchor_owned = ctx.scroll_requests.owns_anchor(&v.scroll_path);
    retry | resize_proportion::finish_measured(
        ctx.resize_proportions, ctx.scrolls, ctx.touch_scroll, ctx.pass, v,
        resize_proportion::ConfirmInput {
            committing: ctx.committing, nodes, geom: ctx.geom, list_idx: ci, scroll_idx: si, list_path: path,
            held, owned, anchor_owned, tx: ctx.tx, touch_scroll: *ctx.touch_scroll,
            motion: ctx.motion, first: ctx.commits == 0, reduced_motion: ctx.reduced_motion, viewport: ctx.viewport,
            windowed_pass: ctx.windowed_pass, hold_windows: ctx.hold_windows, prev_geom, fallback_offset,
        },
    )
}

fn unmounted_pinned_indices(v: &crate::el::virtual_list::VirtualList) -> Vec<usize> {
    v.selection.pins.rows().iter().filter_map(|key| v.index_of(key)).filter(|&i| !v.is_mounted(i)).collect()
}

fn pinned_headers_geom(v: &crate::el::virtual_list::VirtualList) -> crate::el::virtual_list::PinnedSlot<(usize, (f32, f32, f32))> {
    v.pinned_headers.map(|&h| (h, (v.pad_top + (v.item_offset(h) - v.layout_origin) as f32, v.pad_left, v.pad_right)))
}

fn finish_mounted_row(row: &mut El, i: usize, pinned: &[(usize, (f32, f32, f32))], sticky_depth: Option<u8>, full_row_w: Option<f32>, quiet: bool) {
    if let Some(&(_, geom)) = pinned.iter().find(|&&(h, _)| h == i) {
        crate::el::virtual_rows::prepare_pinned_row(row, sticky_depth, Some(geom));
    } else {
        if let Some(w) = full_row_w {
            crate::el::virtual_rows::prepare_grid_full_row(row, w);
        }
        if let Some(depth) = sticky_depth {
            crate::el::virtual_rows::prepare_pinned_row(row, Some(depth), None);
        }
    }
    row.flags.set(ElFlags::VIRTUAL_MOUNT, quiet);
}

#[allow(clippy::too_many_arguments)]
fn collect_offscreen_pin(
    pins: &mut selectable::virtual_selection::Pins, row: &El, path: &str, key: &str, index: usize,
    list_group: Option<&str>, inert: bool, selection_off: bool, freeze_while_selected: bool,
    in_secure: bool, frozen_texts: Option<&selectable::freeze::FrozenMap>,
    state: crate::states::StatesRef<'_>,
) {
    let before = pins.texts().len();
    selectable::virtual_selection::collect_row_into_pins_with_state(pins, row, path, key, index, list_group, inert, selection_off, in_secure, state);
    if let Some(fm) = frozen_texts && let Some((texts, _)) = pins.text_buffers() {
        crate::runtime::hooks::apply_frozen_offscreen(row, path, key, freeze_while_selected, in_secure, fm, &mut texts[before..]);
    }
}

/// The first of `nodes` at `path` that `keep` takes, as a scan finds it, but through `path_ids`
/// and `index` when they name a node at `path`: once `place` has run they index `nodes`.
fn node_at(path_ids: &HashMap<types::NodePath, NodeId>, index: &NodeIndex, nodes: &[Node], path: &str, keep: impl Fn(&Node) -> bool) -> Option<usize> {
    let scan = || nodes.iter().position(|n| n.path == path && keep(n));
    let found = path_ids.get(path).and_then(|id| index.get(id)).copied()
        .filter(|&i| nodes.get(i).is_some_and(|n| n.path == path && keep(n)))
        .or_else(scan);
    #[cfg(any(test, feature = "test-helpers"))]
    assert_eq!(found, scan(), "finding {path:?} through its id differs from a scan");
    found
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum GridMeasureUndo {
    Row(usize),
    NoAnchor(usize, bool),
}

/// Measures laid-out grid children in lockstep with `v.mounted_indices()`, folding monotonic
/// `v.row_of_item(idx)` heights with a scalar accumulator and updating `no_anchor` directly by
/// index without hashing or allocating a `row_max` map. Falls back to a `HashMap` sweep only if
/// child order diverges into non-monotonic rows.
#[doc(hidden)] pub fn measure_grid_children<'a>(
    v: &mut crate::el::virtual_list::VirtualList,
    items: impl Iterator<Item = (Option<&'a str>, f32, bool)> + Clone,
    mut on_undo: impl FnMut(&crate::el::virtual_list::VirtualList, GridMeasureUndo),
) {
    let mut expected = v.mounted_indices();
    let mut in_lockstep = true;
    let mut cur_row: Option<(usize, f32)> = None;
    for (key, h, no_anchor) in items.clone() {
        let Some(key) = key else { continue };
        let idx = if in_lockstep
            && let Some(cand) = expected.next()
            && v.keys.get(cand).is_some_and(|k| k.as_str() == key)
        {
            Some(cand)
        } else {
            in_lockstep = false;
            v.index_of(key)
        };
        let Some(idx) = idx else { continue };
        let r = v.row_of_item(idx);
        match cur_row {
            Some((cr, ref mut max_h)) if cr == r => {
                *max_h = max_h.max(h);
            }
            Some((cr, max_h)) if r > cr => {
                on_undo(v, GridMeasureUndo::Row(cr));
                v.set_row_height(cr, max_h);
                cur_row = Some((r, 0.0f32.max(h)));
            }
            Some(_) => {
                measure_grid_children_fallback(v, items, on_undo);
                return;
            }
            None => {
                cur_row = Some((r, 0.0f32.max(h)));
            }
        }
        on_undo(v, GridMeasureUndo::NoAnchor(idx, no_anchor));
        v.set_row_no_anchor(idx, no_anchor);
    }
    if let Some((cr, max_h)) = cur_row {
        on_undo(v, GridMeasureUndo::Row(cr));
        v.set_row_height(cr, max_h);
    }
}

#[cold]
#[inline(never)]
fn measure_grid_children_fallback<'a>(
    v: &mut crate::el::virtual_list::VirtualList,
    items: impl Iterator<Item = (Option<&'a str>, f32, bool)>,
    mut on_undo: impl FnMut(&crate::el::virtual_list::VirtualList, GridMeasureUndo),
) {
    let mut row_max: HashMap<usize, f32> = HashMap::default();
    for (key, h, no_anchor) in items {
        let Some(key) = key else { continue };
        if let Some(idx) = v.index_of(key) {
            let r = v.row_of_item(idx);
            let entry = row_max.entry(r).or_insert(0.0);
            *entry = entry.max(h);
            on_undo(v, GridMeasureUndo::NoAnchor(idx, no_anchor));
            v.set_row_no_anchor(idx, no_anchor);
        }
    }
    for (r, h) in row_max {
        on_undo(v, GridMeasureUndo::Row(r));
        v.set_row_height(r, h);
    }
}

/// The direct children of `nodes[p]`, in order, found inside its subtree: the nodes after it
/// whose parent is it or comes after it. A measured tree is in tree order, exits not yet added.
#[doc(hidden)] pub fn children(nodes: &[Node], p: usize) -> impl Iterator<Item = usize> + Clone + '_ {
    let found = (p + 1..nodes.len()).take_while(move |&j| nodes[j].parent() >= Some(p)).filter(move |&j| nodes[j].parent() == Some(p));
    #[cfg(any(test, feature = "test-helpers"))]
    assert!(found.clone().eq((0..nodes.len()).filter(|&j| nodes[j].parent() == Some(p))), "node {p}'s children lie outside its subtree");
    found
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use rune_layout::prelude::{Dimension, Size};

    use super::super::Pass;
    use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el};

    fn oscillating_grid_view(calls: &Cell<usize>, _: &mut Cx<Cell<usize>>) -> El {
        let n = calls.get();
        calls.set(n + 1);
        let pct = if n % 2 == 0 { 0.5 } else { 1.0 };
        let mut grid = col().key("grid").virtual_grid(
            4,
            (100.0, 40.0),
            |_: &Cell<usize>, i| format!("t{i}").into(),
            |_: &Cell<usize>, _| el().size(100.0, 40.0),
        );
        grid.style.set_size(Size {
            width: Dimension::percent(pct),
            height: grid.style.size().height,
        });
        col()
            .key("vp")
            .size(200.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(grid)
    }

    #[test]
    fn forced_pass_terminates_oscillating_virtual_grid_retry() {
        assert_eq!(Pass::of(8), Pass::Retry { n: 8 });
        assert_eq!(Pass::of(9), Pass::Forced);
        let mut rt =
            Runtime::new(Cell::new(0), oscillating_grid_view, (200.0, 160.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.state.get(), 9);
        assert_eq!(rt.core().commit.view_commits(), 1);
        let grid = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("grid")).unwrap();
        assert_eq!(grid.rect[2], 100.0);
        assert_eq!(rt.core().commit.virtuals.values().next().unwrap().grid_measured_width, Some(100.0));
    }
}
