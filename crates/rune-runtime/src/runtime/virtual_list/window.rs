//! Virtual lists between commits: whether a window wants moving, and which rows show.

use super::*;
use super::fill::{FillEffect, FillEvent};

/// Returns the active main-axis scroll velocity (`pt/s`; positive increases offset) for `st`,
/// or `0.0` once stationary.
#[inline]
#[doc(hidden)] pub fn scroll_axis_velocity(
    st: Option<&crate::runtime::types::ScrollState>,
    horizontal: bool,
) -> f32 {
    let Some(st) = st.filter(|s| s.moving()) else {
        return 0.0;
    };
    if horizontal {
        match st.x.motion {
            crate::runtime::types::XMotion::Momentum(v)
            | crate::runtime::types::XMotion::Glide { v, .. } => v,
            crate::runtime::types::XMotion::Wheel(curve) => curve.velocity() as f32,
            crate::runtime::types::XMotion::Rest => 0.0,
        }
    } else {
        match st.mode {
            crate::runtime::scroll::mode::ScrollMode::Momentum { v, .. }
            | crate::runtime::scroll::mode::ScrollMode::Glide { v, .. } => v,
            crate::runtime::scroll::mode::ScrollMode::Wheel { curve, .. } => curve.velocity() as f32,
            crate::runtime::scroll::mode::ScrollMode::Rest(_)
            | crate::runtime::scroll::mode::ScrollMode::Pinned(_) => 0.0,
        }
    }
}

/// Extends `v`'s trailing mounted window when actively expanding `.growth(...)` / `El::fold_glide`
/// rows inside `v.range` still leave following rows inside the presented viewport plus overscan,
/// even though settled target layout heights pushed them past `overscan(offset)`.
///
/// Returns immediately with zero allocations when pinned, non-growth (horizontal or grid), empty,
/// already mounted through `row_count()`, or when no growth stack is actively moving or growing.
#[inline]
#[doc(hidden)]
pub fn extend_for_active_growth(
    v: &mut crate::el::virtual_list::VirtualList,
    list: Option<usize>,
    nodes: &[Node],
    node_index: &NodeIndex,
    motion: Option<&tracks::MotionState>,
    offset: f64,
    pinned: bool,
) {
    extend_for_active_growth_with(
        v,
        list,
        |i| nodes.get(i),
        |id| nodes.iter().find(|n| n.id == *id),
        node_index,
        motion,
        offset,
        pinned,
    );
}

/// `TreeState` counterpart of [`extend_for_active_growth`].
#[inline]
#[doc(hidden)]
pub fn extend_for_active_growth_tree(
    v: &mut crate::el::virtual_list::VirtualList,
    list: Option<usize>,
    tree: &types::TreeState,
    node_index: &NodeIndex,
    motion: Option<&tracks::MotionState>,
    offset: f64,
    pinned: bool,
) {
    extend_for_active_growth_with(
        v,
        list,
        |i| tree.get_node(i),
        |id| tree.walk_nodes().find_map(|(_, n)| (n.id == *id).then_some(n)),
        node_index,
        motion,
        offset,
        pinned,
    );
}

#[allow(clippy::too_many_arguments)]
fn extend_for_active_growth_with<'a>(
    v: &mut crate::el::virtual_list::VirtualList,
    list: Option<usize>,
    get_node: impl Fn(usize) -> Option<&'a Node>,
    find_by_id: impl Fn(&NodeId) -> Option<&'a Node>,
    node_index: &NodeIndex,
    motion: Option<&tracks::MotionState>,
    offset: f64,
    pinned: bool,
) {
    let rows = v.row_count();
    let (start, end) = (v.range.start.min(rows), v.range.end.min(rows));
    if pinned
        || !v.uses_growth_rows()
        || !v.viewport.is_finite()
        || v.viewport <= 0.0
        || !offset.is_finite()
        || rows == 0
        || (start == 0 && end >= rows)
        || (v.keep_mounted_up_to != 0 && v.keeps_all_mounted())
    {
        return;
    }
    let Some(motion) = motion.filter(|m| !m.stacks.is_empty() && !m.grows.is_empty()) else {
        return;
    };
    let Some(stack) = list.and_then(|li| get_node(li)).and_then(|n| motion.stacks.get(&n.id)) else {
        return;
    };
    let stack_active = stack.moving || stack.growing || !stack.nested_deficits.is_empty();
    let check_trailing = stack_active && start < end && end < rows;
    // Shrinking rows above `start` can still fill the presented viewport (including when a nested
    // list's settled extent shrinks below `offset - overscan` and empties `v.range`, or on a
    // pre-`apply` retry before `stack.moving` flips).
    let check_leading = start > 0;
    if !check_trailing && !check_leading {
        return;
    }
    // `node_index` can describe a provisional retried pass after `recycle_pass()`, so fall back to
    // scanning committed nodes by `NodeId` when the indexed slot misses.
    let committed_node = |id: &NodeId| {
        node_index
            .get(id)
            .and_then(|ri| get_node(ri))
            .filter(|n| n.id == *id)
            .or_else(|| find_by_id(id))
    };
    let presented_h = |id: &NodeId| {
        let g = motion.grows.get(id)?;
        let nested = if stack.nested_deficits.is_empty() {
            0.0
        } else {
            stack.nested_deficits.get(id).copied().unwrap_or(0.0)
        };
        Some((f64::from(g.h) - nested).max(0.0))
    };
    let (mut deficit, mut surplus) = (0.0_f64, 0.0_f64);
    for id in &stack.order {
        if stack.closing.contains_key(id) {
            continue;
        }
        let Some(key) = committed_node(id).and_then(|n| n.key.as_deref()) else {
            continue;
        };
        let Some(idx) = v.index_of(key) else {
            continue;
        };
        if check_leading && idx < start && let Some(ph) = presented_h(id) {
            surplus += ph - v.item_extent_f64(idx);
        } else if check_trailing && idx >= start && idx < end && let Some(ph) = presented_h(id) {
            deficit += v.item_extent_f64(idx) - ph;
        }
    }
    let grow_leading = surplus > 0.5 && surplus.is_finite();
    let grow_trailing = deficit > 0.5 && deficit.is_finite();
    if !grow_leading && !grow_trailing {
        return;
    }
    let row_presented_h = |idx: usize| {
        v.keys
            .get(idx)
            .and_then(|key| {
                stack.order.iter().find_map(|id| {
                    if stack.closing.contains_key(id) {
                        return None;
                    }
                    let node = committed_node(id)?;
                    (node.key.as_deref() == Some(key.as_str())).then(|| presented_h(id)).flatten()
                })
            })
            .unwrap_or_else(|| v.item_extent_f64(idx))
    };
    let clamped = if v.nested && v.passed() {
        offset
    } else {
        offset.min(v.camera_max_offset())
    };
    let (lo_limit, _) = v.overscan_bounds(clamped);
    let hi_limit = clamped + f64::from(v.viewport) * (1.0 + f64::from(v.overscan_vp()));
    let (pad, gap) = (f64::from(v.pad_start()), f64::from(v.gap_val()));
    let (mut lo, mut hi) = (start, end);
    if grow_leading {
        let mut y_end = pad + v.row_end(start) + surplus;
        if lo_limit.is_finite() && y_end.is_finite() {
            while lo > 0 && y_end > lo_limit {
                lo -= 1;
                y_end -= row_presented_h(lo) + gap;
            }
        }
    }
    if grow_trailing {
        let mut y = pad + v.prefix(end) - deficit;
        if hi_limit.is_finite() && y.is_finite() {
            while hi < rows && y < hi_limit {
                y += row_presented_h(hi) + gap;
                hi += 1;
            }
        }
    }
    if lo < start || hi > end {
        v.place(lo..hi);
    }
}

impl types::TreeState {
    /// Notes each list's rows drawn inside its viewport on the last frame, so the next window
    /// keeps them mounted while they're still on screen.
    #[doc(hidden)] pub fn note_drawn_rows(
        &self,
        paint: &crate::runtime::paint::state::PaintState,
        scale: f32,
        virtuals: &mut HashMap<String, crate::el::virtual_list::VirtualList>,
    ) {
        if virtuals.is_empty() { return; }
        let drawn = &paint.drawn;
        // The last frame's rects describe these nodes only until a commit replaces them.
        let fresh = self.is_built() && drawn.len() == self.slot_cap();
        for (path, v) in virtuals.iter_mut() {
            if let Some(list) = self.index_of_path(path) && self.node(list).hidden() { continue; }
            if let Some(view) = self.index_of_path(&v.scroll_path) && self.node(view).hidden() { continue; }
            v.drawn.clear();
            let (true, Some(list), Some(view)) = (fresh, self.index_of_path(path), self.index_of_path(&v.scroll_path)) else { continue };
            let vr = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, view, drawn[view]);
            let (start, end) = if v.horizontal { (vr[0], vr[0] + vr[2]) } else { (vr[1], vr[1] + vr[3]) };
            let rows = self.children(list).filter(|&j| !self.is_exiting(j));
            for j in rows.filter(|&j| {
                let raw = drawn[j];
                let ext = if v.horizontal { raw[2] } else { raw[3] };
                if !(ext > 0.0) { return false; }
                let jr = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, j, raw);
                let pos = if v.horizontal { jr[0] } else { jr[1] };
                pos < end && pos + ext > start
            }) {
                v.drawn.extend(self.node(j).key.as_deref().map(crate::el::virtual_list::RowKey::new));
            }
        }
    }

    /// A list's scroll offset within its window, and whether that viewport is pinned to its end,
    /// projected through any unsettled enclosing `.growth(...)` stacks.
    #[inline]
    #[doc(hidden)] pub fn virtual_window_offset(
        &self,
        geom: types::NodeGeom<'_>,
        scrolls: &HashMap<NodeId, ScrollState>,
        motion: &tracks::MotionState,
        list_path: &str,
        v: &crate::el::virtual_list::VirtualList,
    ) -> (f64, bool) {
        let Some(si) = self.index_of_path(&v.scroll_path) else {
            return (0.0, false);
        };
        let Some(s) = scrolls.get(&self.node(si).id) else {
            return (0.0, false);
        };
        let (raw, held) = if v.horizontal { (s.x.offset, false) } else { (s.offset, s.pinned()) };
        if let Some(li) = self.index_of_path(list_path) {
            enclosing_growth::at_applied_in_tree(self, geom, li, si, Some(motion), v, raw, held)
        } else {
            v.at(raw, held)
        }
    }

    /// Resolves `(local_scroll_x, viewport_w)` for a 2D column-windowed `virtual_grid`, or `None`
    /// when column windowing is inactive or its horizontal scroll/clip viewport is missing/hidden.
    #[inline]
    #[doc(hidden)] pub fn virtual_grid_scroll_x(
        &self,
        layout: &LayoutEngine,
        scrolls: &HashMap<NodeId, ScrollState>,
        v: &crate::el::virtual_list::VirtualList,
    ) -> Option<(f64, f32)> {
        if !v.grid_col_window_ok || v.grid_cols <= 1 || v.keys.is_empty() {
            return None;
        }
        let sxi = self.index_of_path(v.grid_scroll_x_path())?;
        let sn = self.node(sxi);
        if sn.hidden() {
            return None;
        }
        let raw_x = if sn.scroll_axes.x() {
            scrolls.get(&sn.id).map_or(0.0, |s| s.x.offset)
        } else {
            0.0
        };
        Some((raw_x - v.grid_left, self.geom(layout).w(sn)))
    }
}

impl RuntimeCore {
    #[doc(hidden)] pub fn virtual_window_changed_impl(&self) -> bool {
        self.commit.virtuals.iter().any(|(path, v)| self.wants_window(path, v))
            || self.virtual_items_changed()
    }

    fn virtual_items_changed(&self) -> bool {
        if self.commit.virtual_items.is_empty() {
            return false;
        }
        let focused = self.kbd.focus.path();
        self.commit.virtual_items.iter().any(|(path, c)| {
            let Some(i) = self.tree.id_of_path(path).and_then(|id| self.tree.index_of_id(id)) else { return false };
            !self.tree.node(i).hidden() && !self.subtree_exiting(i) && c.wants_window(path, focused)
        })
    }

    /// Whether any live virtual list's viewport reaches past its mounted rows, leaving part of it
    /// blank until another commit mounts rows there.
    #[doc(hidden)] pub fn virtual_viewport_uncovered(&self) -> bool {
        self.commit.virtuals.iter().any(|(path, v)| self.viewport_uncovered(path, v))
    }

    fn viewport_uncovered(&self, path: &str, v: &crate::el::virtual_list::VirtualList) -> bool {
        let Some(i) = self.tree.id_of_path(path).and_then(|id| self.tree.index_of_id(id)) else { return false };
        if self.tree.node(i).hidden() || self.subtree_exiting(i) { return false; }
        let (offset, pinned) = self.tree.virtual_window_offset(self.tree.geom(&self.commit.layout), &self.scroll.scrolls, &self.motion, path, v);
        v.viewport_uncovered(offset, pinned)
            || self.tree.virtual_grid_scroll_x(&self.commit.layout, &self.scroll.scrolls, v).is_some_and(|(sx, vw)| v.col_window_uncovered(sx, vw))
    }

    /// Scans live, non-exiting virtual lists with `on_visible_rows` whose visible range changed
    /// since last reported, updating `reported_visible` and dropping stale queued reports. When
    /// `quiet`, updates `reported_visible` without returning actions to run or queue.
    ///
    /// Lists whose viewport still reaches unmounted/estimated rows (`viewport_uncovered`) drop
    /// any pending queued report (clearing `reported_visible` only if an undelivered report was
    /// cancelled) and defer until their window mounts and measures; returns whether any eager
    /// (non-indexed) list was deferred and needs a follow-up frame to mount its viewport.
    fn take_visible_row_reports(&mut self, quiet: bool) -> (Vec<Action>, bool) {
        if self.commit.virtuals.is_empty() { return (Vec::new(), false); }
        let mut reports = Vec::new();
        let mut uncovered_eager = false;
        let lists = self.node_lists();
        for &i in &lists.on_visible_rows {
            if self.tree.node(i).hidden() || self.subtree_exiting(i) { continue; }
            let Some(h) = self.tree.node(i).handlers.get() else { continue };
            let want_ov = h.on_visible_rows.is_some();
            let want_full = h.on_fully_visible_rows.is_some();
            let want_detail = h.on_visible_rows_detail.is_some();
            if !want_ov && !want_full && !want_detail { continue; }
            let path = self.tree.node(i).path.clone();
            let Some(v_ref) = self.commit.virtuals.get(path.as_str()) else { continue };
            let (offset, pinned) = self.tree.virtual_window_offset(self.tree.geom(&self.commit.layout), &self.scroll.scrolls, &self.motion, path.as_str(), v_ref);
            let uncovered = v_ref.viewport_uncovered(offset, pinned);
            let horizontal = v_ref.horizontal;
            let custom_inset = v_ref.visible_inset;
            let scroll_idx = self.tree.index_of_path(&v_ref.scroll_path);
            let (raw_scroll, raw_pinned) = scroll_idx
                .and_then(|si| self.scroll.scrolls.get(&self.tree.node(si).id).map(|s| (si, s)))
                .map_or((0.0, false), |(si, s)| {
                    if horizontal {
                        (s.x.offset, false)
                    } else {
                        let proj = enclosing_growth::project_applied_in_tree(
                            &self.tree,
                            self.tree.geom(&self.commit.layout),
                            i,
                            si,
                            &self.motion,
                        );
                        if proj.unsettled {
                            let top = v_ref.top;
                            let eff_top = top + proj.dy;
                            (s.offset - (eff_top - top), false)
                        } else if s.pinned() {
                            (s.max, true)
                        } else {
                            (s.offset, false)
                        }
                    }
                });
            let (sticky_lead, sticky_trail) = if !uncovered && (want_full || want_detail) {
                scroll_idx.map_or((0.0, 0.0), |si| self.sticky_cover_in_viewport(si, i, horizontal))
            } else {
                (0.0, 0.0)
            };
            let Some(v) = self.commit.virtuals.get_mut(path.as_str()) else { continue };
            if uncovered {
                let mut cancelled_ov = false;
                let mut cancelled_full = false;
                let mut cancelled_detail = false;
                self.frame.queue.retain(|a| match a {
                    Action::VisibleRows(q, _) if *q == path => {
                        cancelled_ov = true;
                        false
                    }
                    Action::FullyVisibleRows(q, _) if *q == path => {
                        cancelled_full = true;
                        false
                    }
                    Action::VisibleRowsDetail(q, _) if *q == path => {
                        cancelled_detail = true;
                        false
                    }
                    _ => true,
                });
                if cancelled_ov { v.reported_visible = None; }
                if cancelled_full { v.reported_fully_visible = None; }
                if cancelled_detail { v.reported_visible_detail = None; }
                uncovered_eager |= !v.indexed;
                continue;
            }
            if want_ov {
                let range = if v.top > 0.0 && !raw_pinned && raw_scroll < v.top {
                    v.visible_rows_with_inset(raw_scroll, raw_pinned, 0.0, 0.0).overlapping
                } else {
                    v.visible_range(offset, pinned)
                };
                if v.reported_visible.as_ref() != Some(&range) {
                    v.reported_visible = Some(range.clone());
                    self.frame.queue.retain(|a| !matches!(a, Action::VisibleRows(q, _) if *q == path));
                    if !quiet {
                        reports.push(Action::VisibleRows(path.clone(), range));
                    }
                }
            }
            if want_full || want_detail {
                let lead = sticky_lead.max(f64::from(custom_inset.0));
                let trail = sticky_trail.max(f64::from(custom_inset.1));
                let detail = v.visible_rows_with_inset(raw_scroll, raw_pinned, lead, trail);
                if want_full && v.reported_fully_visible.as_ref() != Some(&detail.fully_visible) {
                    v.reported_fully_visible = Some(detail.fully_visible.clone());
                    self.frame.queue.retain(|a| !matches!(a, Action::FullyVisibleRows(q, _) if *q == path));
                    if !quiet {
                        reports.push(Action::FullyVisibleRows(path.clone(), detail.fully_visible.clone()));
                    }
                }
                if want_detail && v.reported_visible_detail.as_ref() != Some(&detail) {
                    v.reported_visible_detail = Some(detail.clone());
                    self.frame.queue.retain(|a| !matches!(a, Action::VisibleRowsDetail(q, _) if *q == path));
                    if !quiet {
                        reports.push(Action::VisibleRowsDetail(path, detail));
                    }
                }
            }
        }
        (reports, uncovered_eager)
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn report_visible_rows_impl(&mut self) -> bool {
        let quiet = !self.layout_feedback_open() && !self.scrolling();
        let (reports, uncovered_eager) = self.take_visible_row_reports(quiet);
        let queued = !reports.is_empty();
        for action in reports {
            self.frame.queue.push(action);
        }
        queued || (!quiet && uncovered_eager)
    }

    /// Queues scroll reveals for virtual lists whose `reveal_selected` row changed on a commit.
    #[doc(hidden)] pub fn queue_reveal_selected_impl(&mut self, tx: &mut Tx, pointer_hover: bool) {
        let mut took_reveal = false;
        for (path, v) in &mut self.commit.virtuals {
            if let Some(key) = v.reveal_selected.take() {
                took_reveal = true;
                if !pointer_hover {
                    // Use the keyed ancestor path so identical row keys in other lists do not
                    // intercept the reveal, including when this row is still virtual.
                    let scope = element_path::keyed_scope(path);
                    let key = if scope.is_empty() { key.into_string() } else { format!("{scope}/{key}") };
                    tx.cold_mut().scroll_to.push(ScrollReveal::into_view(None, key));
                }
            }
        }
        if took_reveal {
            self.commit.sync_virtuals_gauge();
        }
    }

    /// Delivers changed `on_visible_rows` ranges in the same frame after commits and scroll
    /// requests settle, bounded to at most `layout_read::PASSES` follow-up commits.
    #[doc(hidden)] pub fn deliver_visible_rows_impl(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &Tx,
        commits0: u64,
        pointer_hover: bool,
    ) {
        if self.commit.virtuals.is_empty() { return; }
        let remaining =
            layout_read::PASSES.saturating_sub(usize::from(self.frame.visible_rows_followups));
        if remaining == 0 { return; }
        if self.scrolling() { self.commit.step_feedback(layout_read::FeedbackEvent::Reopened); }
        let mut scratch_tx = Tx::default();
        for _ in 0..remaining {
            let (reports, _) = self.take_visible_row_reports(false);
            if reports.is_empty() { break; }
            let mut changed = false;
            for action in reports {
                changed |= self.run_action(app, action, None, None, &mut scratch_tx).ran;
            }
            if !changed || !self.layout_feedback_open() { break; }
            self.count_layout_echo(true, false);
            let commit = if self.settled {
                Commit::SettleKeepScroll
            } else if commits0 == 0 || tx.commit.snaps() || tx.unprompted {
                Commit::Instant
            } else {
                tx.commit
            };
            let preserve_scroll_slack = tx.preserve_scroll_slack
                || (commit == Commit::Instant && commits0 > 0 && !tx.commit.lands() && tx.commit != Commit::Instant);
            let mut follow_tx = Tx { commit, preserve_scroll_slack, unprompted: tx.unprompted, ..Tx::default() };
            self.commit.set_state_unchanged(false);
            self.frame.visible_rows_followups = self.frame.visible_rows_followups.saturating_add(1);
            self.commit_for(app, &follow_tx, CommitWhy::LAYOUT);
            self.apply_keeps(app);
            self.queue_reveal_selected(&mut follow_tx, pointer_hover);
            let follow = std::mem::take(&mut self.edit.caret_follow);
            self.finish_scroll_requests(app, &mut follow_tx, follow);
            if !self.layout_feedback_open() { break; }
        }
    }

    /// Notes each list's rows drawn inside its viewport on the last frame, so the next window
    /// keeps them mounted while they're still on screen.
    #[inline]
    #[doc(hidden)] pub fn note_drawn_rows(&mut self) {
        self.tree.note_drawn_rows(&self.paint, self.env.scale, &mut self.commit.virtuals);
    }

    fn wants_window_raw(&self, path: &str, v: &crate::el::virtual_list::VirtualList) -> bool {
        let Some(i) = self.tree.id_of_path(path).and_then(|id| self.tree.index_of_id(id)) else { return false };
        if self.tree.node(i).hidden() || self.subtree_exiting(i) { return false; }
        let (offset, pinned) = self.tree.virtual_window_offset(self.tree.geom(&self.commit.layout), &self.scroll.scrolls, &self.motion, path, v);
        v.needs_window(offset, pinned)
            || self.tree.virtual_grid_scroll_x(&self.commit.layout, &self.scroll.scrolls, v).is_some_and(|(sx, vw)| v.needs_col_window(sx, vw))
    }

    #[doc(hidden)] pub fn wants_window(&self, path: &str, v: &crate::el::virtual_list::VirtualList) -> bool {
        let Some(i) = self.tree.id_of_path(path).and_then(|id| self.tree.index_of_id(id)) else { return false };
        if self.tree.node(i).hidden() || self.subtree_exiting(i) { return false; }
        if self.tree.virtual_grid_scroll_x(&self.commit.layout, &self.scroll.scrolls, v).is_some_and(|(sx, vw)| v.needs_col_window(sx, vw)) {
            return true;
        }
        let (offset, pinned) = self.tree.virtual_window_offset(self.tree.geom(&self.commit.layout), &self.scroll.scrolls, &self.motion, path, v);
        if !v.needs_window(offset, pinned) {
            return false;
        }
        if self.commit.virtual_fill.is_idle_waiting_before(self.clock)
            && !v.needs_mounted_window(offset, pinned)
            && v.idle_overscan_covered(offset, pinned)
        {
            return false;
        }
        true
    }

    /// Whether any live virtual list still holds an unhydrated Frame-0 prefix key subset.
    #[inline]
    #[doc(hidden)] pub fn has_unhydrated_virtual_prefix(&self) -> bool {
        self.commit
            .virtuals
            .values()
            .any(crate::el::virtual_list::VirtualList::has_unhydrated_prefix)
    }

    /// Extends a single virtual list's unhydrated prefix to at least `target_items` in place.
    /// Returns early without reading the retained `RowSource` while uncommitted app-state changes
    /// are pending, avoiding out-of-bounds reads on truncated state and silent key poisoning before
    /// `Measurement::window` reconciles `virtual_rows_version` and `keys_gen`.
    #[doc(hidden)] pub fn hydrate_virtual_prefix_to(
        &mut self,
        app: &dyn crate::runtime::ViewDriver,
        list_path: &str,
        target_items: usize,
    ) {
        if self.prefix_hydration_state_untrusted() {
            return;
        }
        let Some(v) = self.commit.virtuals.get_mut(list_path) else {
            return;
        };
        if !v.has_unhydrated_prefix() || target_items <= v.keys.len() {
            return;
        }
        let renamed = v.ensure_prefix_hydrated_to(target_items, app.states_ref());
        let count = v.keys.len();
        self.commit
            .key_diagnostics
            .record_virtual_duplicates(list_path, count, &renamed);
        self.commit.sync_virtuals_gauge();
    }

    /// Hydrates all live virtual lists with an unhydrated prefix to their full key tables in place.
    /// Returns early without reading retained `RowSource`s while app state is uncommitted.
    #[doc(hidden)] pub fn hydrate_all_virtual_prefixes(&mut self, app: &dyn crate::runtime::ViewDriver) {
        if self.prefix_hydration_state_untrusted() {
            return;
        }
        let mut hydrated = false;
        for (path, v) in &mut self.commit.virtuals {
            if !v.has_unhydrated_prefix() {
                continue;
            }
            let renamed = v.ensure_all_keys_hydrated(app.states_ref());
            let count = v.keys.len();
            self.commit
                .key_diagnostics
                .record_virtual_duplicates(path, count, &renamed);
            hydrated = true;
        }
        if hydrated {
            self.commit.sync_virtuals_gauge();
        }
    }

    /// Hydrates prefix-bootstrapped virtual lists only when a keyed scroll request
    /// (`scroll_key_to`, `scroll_key_center_at`, `scroll_to_anchor`) misses the loaded prefix.
    #[doc(hidden)] pub fn hydrate_virtual_prefixes_for_offsets(
        &mut self,
        app: &mut dyn AppDriver,
        requests: &[crate::runtime::scroll::offset::ScrollRequest],
    ) {
        if !self.has_unhydrated_virtual_prefix() {
            return;
        }
        let needs_hydrate = requests.iter().any(|r| {
            r.anchor != crate::runtime::scroll::offset::ScrollKeyAnchor::None
                && r.y.unwrap_or(0.0).is_finite()
                && !self.has_mounted_anchor_target(&r.key, r.anchor)
                && !self.has_direct_virtual_row_unshadowed(
                    None,
                    &r.key,
                    r.anchor == crate::runtime::scroll::offset::ScrollKeyAnchor::Anchor,
                )
        });
        if needs_hydrate {
            self.hydrate_all_virtual_prefixes(app);
        }
    }

    /// Hydrates prefix-bootstrapped virtual lists only when a `scroll_into_view` /
    /// `scroll_center` reveal target is not yet mounted or an unshadowed direct row match in
    /// the loaded prefix (so descendant fallbacks like `a/b` -> `a` do not mask off-prefix keys).
    #[doc(hidden)] pub fn hydrate_virtual_prefixes_for_reveal(
        &mut self,
        app: &mut dyn AppDriver,
        r: &ScrollReveal,
    ) {
        if !self.has_unhydrated_virtual_prefix() || r.key.is_empty() {
            return;
        }
        let (scope, key, highlight) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref());
        if self.resolve_reveal_target(scope, key, highlight).is_some()
            || self.has_direct_virtual_row_unshadowed(scope, key, false)
        {
            return;
        }
        self.hydrate_all_virtual_prefixes(app);
    }

    /// Whether an index-built list should schedule a follow-up `VIRTUAL_FILL` frame:
    /// `VirtualFill::Lazy` only wakes when its viewport is uncovered.
    fn wants_fill_frame(&self, path: &str, v: &crate::el::virtual_list::VirtualList) -> bool {
        if v.fill_mode() == crate::el::VirtualFill::Lazy {
            self.viewport_uncovered(path, v)
        } else {
            self.wants_window_raw(path, v)
        }
    }

    /// Whether an index-built list wants its window moved, whether any demanding list's viewport
    /// moved this frame, and whether every demanding list already covers its immediate idle band
    /// (so only the deferred offscreen overscan tail remains).
    fn virtual_demand(&self) -> (bool, bool, bool) {
        let (mut wanted, mut moved, mut tail_only) = (false, false, true);
        for (path, v) in &self.commit.virtuals {
            if !v.indexed || !self.wants_fill_frame(path, v) { continue; }
            wanted = true;
            let is_moving = self.tree.id_of_path(&v.scroll_path).and_then(|id| self.scroll.scrolls.get(&id)).is_some_and(|s| s.moving())
                || v.grid_scroll_x_path.as_deref().and_then(|p| self.tree.id_of_path(p)).and_then(|id| self.scroll.scrolls.get(&id)).is_some_and(|s| s.moving());
            moved |= is_moving;
            if tail_only {
                let (offset, pinned) = self.tree.virtual_window_offset(self.tree.geom(&self.commit.layout), &self.scroll.scrolls, &self.motion, path, v);
                let col_need = self.tree.virtual_grid_scroll_x(&self.commit.layout, &self.scroll.scrolls, v).is_some_and(|(sx, vw)| v.needs_col_window(sx, vw));
                tail_only = !is_moving
                    && !col_need
                    && v.fill_mode() == crate::el::VirtualFill::Budgeted
                    && !v.needs_mounted_window(offset, pinned)
                    && v.idle_overscan_covered(offset, pinned);
            }
        }
        (wanted, moved, wanted && tail_only)
    }

    /// Rows an index-built list still has to mount across the lists that want a window moved;
    /// zero when every one of them is filled.
    fn virtual_unfilled(&self) -> usize {
        let mut unfilled = 0;
        for (path, v) in &self.commit.virtuals {
            if !v.indexed || !self.wants_fill_frame(path, v) { continue; }
            let (offset, pinned) = self.tree.virtual_window_offset(self.tree.geom(&self.commit.layout), &self.scroll.scrolls, &self.motion, path, v);
            let col_need = self.tree.virtual_grid_scroll_x(&self.commit.layout, &self.scroll.scrolls, v).is_some_and(|(sx, vw)| v.needs_col_window(sx, vw));
            unfilled += v.unfilled(offset, pinned).max(usize::from(col_need));
        }
        unfilled
    }

    /// Whether an index-built list still mounts its overscan a little per frame, so the host
    /// should draw another. Each such frame commits more rows; a few frames fill it. A list
    /// whose heights keep changing past those frames waits a few frames out and resumes, until
    /// the unfilled range stops shrinking.
    #[doc(hidden)] pub fn virtual_filling_impl(&mut self) -> bool {
        let now = self.clock;
        for v in self.commit.virtuals.values_mut() {
            let st = self.tree.id_of_path(&v.scroll_path).and_then(|id| self.scroll.scrolls.get(&id));
            v.set_scroll_vel(scroll_axis_velocity(st, v.horizontal));
        }
        let rows_draw = {
            let (wanted, moved, tail_only) = self.virtual_demand();
            if !wanted {
                self.commit.virtual_fill.step(FillEvent::Frame { now, wanted: false, missing: 0, moved: false });
                false
            } else if let Some(attempt) = self.commit.virtual_fill.wake(now) {
                !self.commit.virtual_fill.step(FillEvent::Due { attempt, now }).is_empty()
            } else {
                let missing = if self.commit.virtual_fill.at_bound() { self.virtual_unfilled() } else { 0 };
                let event = if tail_only {
                    FillEvent::IdleTail { now, missing }
                } else {
                    FillEvent::Frame { now, wanted, missing, moved }
                };
                let mut draw = false;
                for effect in self.commit.virtual_fill.step(event) {
                    match effect {
                        FillEffect::Draw => draw = true,
                        FillEffect::WakeAt(due) => self.wake_at(due),
                    }
                }
                draw
            }
        };
        let items_draw = if self.commit.virtual_items.is_empty() {
            self.commit.virtual_items.step_fill(now, false, 0, false).0
        } else {
            let focused = self.kbd.focus.path();
            let (mut wanted, mut missing, mut version_changed) = (false, 0usize, false);
            for (path, c) in self.commit.virtual_items.iter() {
                let Some(i) = self.tree.id_of_path(path).and_then(|id| self.tree.index_of_id(id)) else { continue };
                if self.subtree_exiting(i) { continue; }
                if c.wants_window(path, focused) {
                    wanted = true;
                    missing += c.unfilled();
                    version_changed |= c.version_changed();
                }
            }
            let (draw, wake_due) = self.commit.virtual_items.step_fill(now, wanted, missing, version_changed);
            if let Some(due) = wake_due {
                self.wake_at(due);
            }
            draw
        };
        rows_draw || items_draw
    }
}
