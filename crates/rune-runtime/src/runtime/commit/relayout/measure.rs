//! Measure a retained tree at the new viewport and solve its layout.

use super::spans::{
    clear_descendant_virtual_mount, clear_relayout_aborted_text, discover_solve_scan_flags,
    layout_present_text, next_present_in_tree, reset_relayout_slot,
};
#[cfg(debug_assertions)]
use super::spans::{SolveOldIndex, scan_node_solve_flags};
use super::*;

impl Measurement<'_> {
    /// Lays the last commit's nodes out again at the viewport, in its layout tree. None when a
    /// virtual list's window has to move, which only the view can build.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn relayout(
        self,
        text: &mut TextSystem,
        prev_above_fit: &[(usize, CompactStyle)],
        prev_root_height: Option<Dimension>,
        committed_text_epoch: u64,
        has_secure_nodes: bool,
        has_inputs: bool,
        prev_scan: Option<RelayoutScanCache>,
        tx: &Tx,
    ) -> Option<(Measured, RelayoutScanCache)> {
        self.relayout_inner(
            text, prev_above_fit, prev_root_height, committed_text_epoch,
            has_secure_nodes, has_inputs, prev_scan, None, tx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn relayout_inner(
        mut self,
        text: &mut TextSystem,
        prev_above_fit: &[(usize, CompactStyle)],
        prev_root_height: Option<Dimension>,
        committed_text_epoch: u64,
        has_secure_nodes: bool,
        has_inputs: bool,
        prev_scan: Option<RelayoutScanCache>,
        inputs_fresh_gen: Option<u64>,
        tx: &Tx,
    ) -> Option<(Measured, RelayoutScanCache)> {
        if self.tree.present_count() == 0 {
            self.recycle_all_scratch();
            return None;
        }
        self.anchor_virtuals();
        if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
        self.tree.save_commit_scalars(&mut self.undo);
        self.delta.clear();
        let mut taffy = self.take_or_alloc_layout();
        let may_have_overflow = self.tree.tables.needs_compact();
        if has_inputs || has_secure_nodes || may_have_overflow {
            let input_only = has_inputs && !has_secure_nodes && !may_have_overflow;
            let fresh_len = if input_only {
                self.tree.fresh_input_indices().map(|ii| ii.inputs.len()).or_else(|| {
                    let g = inputs_fresh_gen?;
                    self.tree.input_indices
                        .is_fresh(g, self.tree.slot_cap(), self.tree.slots_slice().as_ptr())
                        .then_some(self.tree.input_indices.inputs.len())
                })
            } else {
                None
            };
            if let Some(n_inputs) = fresh_len {
                for k in 0..n_inputs {
                    let s = self.tree.input_indices.inputs[k];
                    if self.tree.is_present(s) {
                        reset_relayout_slot(&mut self.tree, &mut self.undo, &mut self.delta, s, true, false);
                    }
                }
                #[cfg(debug_assertions)]
                debug_assert!(
                    self.tree.iter_present_nodes().all(|n| !n.is_secure() && !n.has_table_overflow()),
                    "Relayout input-only fast path missed a secure or table-overflow node"
                );
            } else if let Some(root) = self.tree.root_slot().filter(|&r| self.tree.is_present(r)) {
                let mut cur = Some(root);
                while let Some(s) = cur {
                    let next = next_present_in_tree(self.tree.slots_slice(), self.tree.topo(), root, s);
                    reset_relayout_slot(&mut self.tree, &mut self.undo, &mut self.delta, s, has_inputs, has_secure_nodes);
                    cur = next;
                }
            }
        } else {
            #[cfg(debug_assertions)]
            debug_assert!(
                self.tree.iter_present_nodes().all(|n| n.input.is_none() && !n.is_secure() && !n.has_table_overflow()),
                "Relayout skipped reset scan while an input, secure, or table-overflow node existed"
            );
        }
        self.mark_quiet_rows(has_secure_nodes || may_have_overflow);
        let Some(root_slot) = self.tree.root_slot().filter(|&r| self.tree.is_present(r)) else {
            self.tree.rollback_undo(&mut self.undo);
            self.delta.clear();
            self.return_layout(taffy);
            self.recycle_all_scratch();
            return None;
        };
        let root_id = SlotId(root_slot as u32);
        debug_assert_eq!(self.tree.node(root_slot).taffy, root_id);
        let mut style = taffy.style(root_id).clone();
        if let Some(h) = prev_root_height {
            style.set_size(Size { width: style.size().width, height: h });
        }
        apply_root_sizing(&mut style, self.viewport, self.content_sizing, self.content_limits);
        taffy.set_style_and_mark_ancestors(root_id, style, std::iter::empty());
        // Restore authored unclamped styles on fitted anchored overlays and room styles on
        // `aspect_fit` elements so `solve` re-fits both against the new viewport. When no cached
        // scan is available yet, discover `aspect_fit`, `trailing_last_line`, and auto
        // `line_widgets` presence in a single pass so subsequent relayouts skip all three scans.
        let scan = restore_fit_styles_with_scan(&mut taffy, &self.tree, prev_above_fit.iter().cloned(), prev_scan);
        if let Some(cached) = prev_scan {
            debug_assert!(
                cached.has_aspect_fit
                    || !self.tree.iter_present_nodes().any(|n| n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.aspect_fit.is_some())),
                "RelayoutScanCache missed an aspect_fit node"
            );
            debug_assert!(
                cached.has_trailing
                    || !self.tree.iter_present_nodes().any(|n| {
                        n.text_spec().is_some_and(|t| t.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.trailing_last_line.is_some()))
                    }),
                "RelayoutScanCache missed a trailing_last_line node"
            );
            debug_assert!(
                cached.has_auto_line_widgets
                    || !self.tree.iter_present_nodes().any(|n| n.text_spec().is_some_and(inline::has_auto_line_widgets)),
                "RelayoutScanCache missed an auto line_widget node"
            );
        }
        // As flattening does: secure leaves don't keep a measurement, and text leaves shaped at
        // an older font/fallback epoch must re-measure in the new fonts.
        text.sync_external_fonts();
        let text_epoch = text.text_epoch();
        if has_secure_nodes || text_epoch != committed_text_epoch {
            dirty_text_nodes(&mut taffy, &self.tree, |n| {
                !n.deferred_offscreen()
                    && n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch)
            });
        } else {
            debug_assert!(
                self.tree.iter_present_nodes().all(|n| {
                    n.deferred_offscreen()
                        || n.text().is_none_or(|t| !t.redacted && n.text_epoch() == text_epoch)
                }),
                "Relayout skipped dirty_text_nodes while a redacted or stale-epoch text node existed"
            );
        }
        let (mut layout, above_fit_styles, carried_non_reused) = self.solve_inner(
            text,
            taffy,
            root_id,
            scan.has_aspect_fit,
            Some(scan.has_trailing),
            Some(scan.has_auto_line_widgets),
            Some(has_secure_nodes),
            Some(text_epoch),
        );
        if self.measure_virtuals(&layout, false, Some(tx)) || self.windows_move(&layout) {
            clear_relayout_aborted_text(&mut self.tree, &layout);
            self.tree.rollback_undo(&mut self.undo);
            self.delta.clear();
            measurement::restore_departing_glides(&mut self.tree, self.departing_glides);
            layout.restore_and_clear_prev_boxes();
            self.return_layout(layout);
            self.recycle_all_scratch();
            return None;
        }
        // The mounted rows are the ones shown, so none was culled.
        self.virtual_culled.clear();
        if self.committing {
            self.stats.layout_commit_kind = Some("relayout");
        }
        self.recycle_windowed_scratch();
        Some((Measured {
            kind: CommitKind::Relayout,
            layout,
            owns_layout: true,
            rehydrated_layout: false,
            delta: std::mem::take(&mut self.delta),
            undo: std::mem::take(&mut self.undo),
            commit_phase: measurement::LayoutCommitPhase::None,
            probe_tree: None,
            memo_reused_count: 0,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults.clone(),
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: None,
            wm_state_read: None,
            window_focused_read: None,
            primary_pointer_read: None,
            edr_headroom_read: None,
            shader_status_reads: None, shader_reads_epoch: None,
            network_status_read: None, input_source_read: None, shortcuts_inhibit_status_read: None, blur_allowed_read: None, system_screen_reader_read: None,
            clock_generation_read: None, keyboard_inset_read: None,
            view_wall_wake: None,
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: None,
            selection: Vec::new(),
            above_fit_styles,
            root_authored_height: prev_root_height,
            carried_non_reused,
            retained_rebuilt: 0,
            retained_region_reads: Vec::new(),
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: None,
            #[cfg(debug_assertions)]
            retained_snapshots: Vec::new(),
        }, scan))
    }

    /// Anchors each virtual list's reader to the first row in view, as a commit's window pass
    /// does, so rows above it that rewrap leave it in place.
    #[doc(hidden)] pub fn anchor_virtuals(&mut self) {
        self.anchor_virtuals_matching(|_| true);
    }

    /// Anchors only virtual lists whose path satisfies `include`, leaving exterior untouched lists
    /// completely unmutated during isolated `RetainedRegion` splices.
    #[doc(hidden)] pub fn anchor_virtuals_matching(
        &mut self,
        mut include: impl FnMut(&str) -> bool,
    ) {
        if self.virtuals.is_empty() { return; }
        let Self { tree, layout, scrolls, motion, virtuals, .. } = self;
        let tree: &types::TreeState = &*tree;
        let geom = tree.prev_geom(layout);
        if virtuals.len() == 1 {
            let Some((path, v)) = virtuals.iter_mut().next() else { return };
            if !include(path.as_str()) { return; }
            let (scroll_idx, list_idx, held, raw) = anchor_lookup(tree, scrolls, path, v);
            let can_anchor = !v.nested || (raw.is_finite() && v.top.is_finite() && raw >= v.top);
            apply_virtual_anchor(tree, geom, *motion, v, list_idx, scroll_idx, raw, held, can_anchor);
            return;
        }
        // Anchor outer lists before nested ones so nested lists observe their ancestors' anchors.
        ANCHOR_PATHS.with(|cell| {
            let mut paths = cell.borrow_mut();
            let mut count = 0usize;
            for p in virtuals.keys() {
                if !include(p.as_str()) { continue; }
                if let Some(slot) = paths.get_mut(count) { slot.clear(); slot.push_str(p); } else { paths.push(p.clone()); }
                count += 1;
            }
            if count > 1 {
                rune_core::sort::small_sort_unstable_by(&mut paths[..count], |a, b| a.len() < b.len());
            }
            for i in 0..count {
                let path = paths[i].as_str();
                let Some(v) = virtuals.get(path) else { continue };
                let (scroll_idx, list_idx, held, raw) = anchor_lookup(tree, scrolls, path, v);
                let can_anchor = crate::runtime::commit::measure::virtuals::nested_anchor::list_may_own_anchor(virtuals, path, true, raw);
                let Some(v) = virtuals.get_mut(path) else { continue };
                apply_virtual_anchor(tree, geom, *motion, v, list_idx, scroll_idx, raw, held, can_anchor);
            }
            if paths.len() > 16 { paths.truncate(16); paths.shrink_to(16); }
            for s in paths.iter_mut() { s.clear(); if s.capacity() > 128 { s.shrink_to(128); } }
        });
    }

    /// Marks which nodes mount quietly, as `populate_virtual_children` marks a virtual list's rows,
    /// and clears stale `virtual_mount` flags propagated into descendants on a prior commit.
    fn mark_quiet_rows(&mut self, check_reset_children: bool) {
        if self.virtuals.is_empty() { return; }
        let Self { tree, undo, virtuals, commits, .. } = self;
        let tree: &mut types::TreeState = &mut *tree;
        let commits = *commits;
        for (path, v) in virtuals.iter_mut() {
            let Some(list) = tree.index_of_path(path.as_str()).filter(|&i| tree.is_present(i)) else { continue };
            let all_quiet = v.has_quiet_mounts_at(commits);
            let mut mounted = v.mounted_indices().peekable();
            let mut child = tree.first_child(list);
            while let Some(row) = child {
                child = tree.next_sibling(row);
                if !tree.is_present(row) { continue; }
                let q = {
                    let key = tree.node(row).key.as_deref();
                    if all_quiet && mounted.peek().is_some_and(|&r| key == Some(v.keys[r].as_str())) {
                        mounted.next();
                        true
                    } else {
                        key.and_then(|k| v.index_of(k)).is_some_and(|r| v.mounts_quietly(r, commits))
                    }
                };
                let was_vm = tree.node(row).virtual_mount();
                if was_vm || check_reset_children {
                    clear_descendant_virtual_mount(tree, undo, row);
                }
                if was_vm != q {
                    tree.record_node_mutation(row, undo, None);
                    tree.node_mut(row).set_virtual_mount(q);
                }
            }
        }
    }

    /// Whether a virtual list's viewport came near the edge of its mounted rows, or its rows grew
    /// a viewport past the overscan; the view then mounts the window again.
    #[doc(hidden)] pub fn windows_move(&self, taffy: &LayoutEngine) -> bool {
        self.windows_move_excluding(taffy, |_| false)
    }

    #[doc(hidden)] pub fn windows_move_excluding(
        &self,
        taffy: &LayoutEngine,
        exclude: impl Fn(&str) -> bool,
    ) -> bool {
        let tree: &types::TreeState = &self.tree;
        let curr_geom = self.curr_geom(taffy);
        let node_idx_at = |path: &str, keep: fn(&Node) -> bool| {
            tree.index_of_path(path)
                .filter(|&i| tree.is_present(i) && keep(tree.node(i)))
                .or_else(|| tree.iter_present_slot_nodes().find_map(|(i, n)| (n.path == path && keep(n)).then_some(i)))
        };
        self.virtuals.iter().any(|(path, v)| {
            if exclude(path) { return false; }
            let list_idx = node_idx_at(path, Node::virtual_list);
            let scroll_idx = node_idx_at(&v.scroll_path, |_| true);
            if list_idx.is_some_and(|i| tree.node(i).hidden()) || scroll_idx.is_some_and(|i| tree.node(i).hidden()) {
                return false;
            }
            let scroll = scroll_idx
                .and_then(|si| self.scrolls.get(&tree.node(si).id))
                .or_else(|| tree.id_of_path(v.scroll_path.as_str()).and_then(|id| self.scrolls.get(&id)));
            if scroll.is_none() && scroll_idx.is_none() { return false; }
            let (raw, held) = scroll.map_or_else(
                || (0.0, !v.horizontal && scroll_idx.and_then(|si| tree.node(si).scroll).is_some_and(|sc| sc.stick_bottom)),
                |s| if v.horizontal { (s.x.offset, false) } else { (s.offset, s.pinned()) },
            );
            let (offset, pinned) = match (list_idx, scroll_idx) {
                (Some(li), Some(si)) => virtual_list::enclosing_growth::at_in_tree_state(
                    tree, curr_geom, li, si, self.motion, v, raw, held,
                    virtual_list::enclosing_growth::TreeGrowthMode::PreApply {
                        tx: None, first: self.commits == 0,
                        reduced_motion: self.reduced_motion, viewport: self.viewport, geom: curr_geom,
                    },
                ),
                _ => v.at(raw, held),
            };
            let needs = v.needs_window(offset, pinned)
                && !(self.idle_fill_waiting
                    && !v.needs_mounted_window(offset, pinned)
                    && v.idle_overscan_covered(offset, pinned));
            needs || v.spare(offset, pinned) > v.viewport
        }) || self.virtual_items.iter().any(|(path, c)| {
            !exclude(path)
                && !node_idx_at(path, Node::virtual_items).is_some_and(|i| tree.node(i).hidden())
                && c.wants_window(path, self.focused)
        })
    }

    /// Lays `self.tree` out from `root_id` at the viewport, places it, and lays out its text.
    #[doc(hidden)] pub fn solve(
        &mut self,
        text: &mut TextSystem,
        taffy: LayoutEngine,
        root_id: SlotId,
    ) -> (LayoutEngine, Vec<(usize, CompactStyle)>, bool) {
        self.solve_inner(text, taffy, root_id, true, None, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_inner(
        &mut self,
        text: &mut TextSystem,
        mut taffy: LayoutEngine,
        root_id: SlotId,
        mut has_aspect_fit: bool,
        mut has_trailing: Option<bool>,
        mut has_auto_line_widgets: Option<bool>,
        mut has_secure_nodes: Option<bool>,
        verified_text_epoch: Option<u64>,
    ) -> (LayoutEngine, Vec<(usize, CompactStyle)>, bool) {
        reset_taffy_visits(&mut taffy);
        if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
        let root_slot = self.tree.root_slot().filter(|&r| self.tree.is_present(r));
        let (mut placed_nodes, mut text_visited_nodes) = (0usize, 0usize);
        let scale = self.env.scale;
        if has_trailing.is_none() || has_auto_line_widgets.is_none() || has_secure_nodes.is_none() {
            let discovered = discover_solve_scan_flags(&self.tree, &self.delta, &self.undo);
            has_aspect_fit = (discovered & crate::runtime::node_index::SCAN_ASPECT_FIT) != 0;
            has_trailing = Some((discovered & crate::runtime::node_index::SCAN_TRAILING) != 0);
            has_auto_line_widgets = Some((discovered & crate::runtime::node_index::SCAN_AUTO_LINE_WIDGETS) != 0);
            has_secure_nodes = Some((discovered & crate::runtime::node_index::SCAN_SECURE) != 0);
            if self.committing { self.tree.node_index.set_pending_scan_flags(discovered); }
            #[cfg(debug_assertions)]
            {
                let mut exact = 0u8;
                for n in self.tree.iter_present_nodes() { exact |= scan_node_solve_flags(n); }
                debug_assert!(
                    (exact & !discovered) == 0,
                    "discover_solve_scan_flags missed feature bit(s): exact={exact:#x}, discovered={discovered:#x}"
                );
            }
        } else {
            let mut flags = 0u8;
            if has_aspect_fit { flags |= crate::runtime::node_index::SCAN_ASPECT_FIT; }
            if has_trailing == Some(true) { flags |= crate::runtime::node_index::SCAN_TRAILING; }
            if has_auto_line_widgets == Some(true) { flags |= crate::runtime::node_index::SCAN_AUTO_LINE_WIDGETS; }
            if has_secure_nodes == Some(true) { flags |= crate::runtime::node_index::SCAN_SECURE; }
            if self.committing { self.tree.node_index.set_pending_scan_flags(flags); }
        }
        let has_secure = has_secure_nodes.unwrap_or(true);
        let room = Size {
            width: if self.content_sizing.fits_width() { AvailableSpace::MaxContent } else { AvailableSpace::Definite(self.viewport.0) },
            height: if self.content_sizing.fits_height() { AvailableSpace::MaxContent } else { AvailableSpace::Definite(self.viewport.1) },
        };
        text.sync_external_fonts();
        let mut text_epoch = text.text_epoch();
        if verified_text_epoch != Some(text_epoch) {
            if text_epoch != self.text_epoch {
                dirty_text_nodes(&mut taffy, &self.tree, |n| !n.deferred_offscreen() && n.text().is_some());
            } else if self.commits == 0 || text_epoch != self.memo_reuse.committed_text_epoch {
                dirty_text_nodes(&mut taffy, &self.tree, |n| {
                    !n.deferred_offscreen() && n.cold.text_ref().is_some_and(|t| t.epoch != text_epoch)
                });
            } else {
                #[cfg(debug_assertions)]
                if self.committing && self.undo.saved_valid && self.undo.saved_slot_len > 0 {
                    let mut dbg_idx = SolveOldIndex::default();
                    dbg_idx.populate(&self.delta, &self.undo);
                    let saved_len = self.undo.saved_slot_len;
                    debug_assert!(
                        self.tree.iter_present_slot_nodes().all(|(s, n)| {
                            s >= saved_len || dbg_idx.is_dirty(s) || dbg_idx.has_undo_node(s, &self.undo)
                                || n.deferred_offscreen()
                                || n.cold.text_ref().is_none_or(|t| t.epoch == text_epoch)
                        }),
                        "reused slot skipped text_epoch check while a stale-epoch text node existed",
                    );
                }
            }
        }
        let cull_plan = eager_scroll_cull::prepare_cull_plan(self, &mut taffy);
        let mut applied_culls = Vec::new();
        let orig_root_style = self.content_sizing.fits_width().then(|| taffy.style(root_id).clone());
        let mut above_fit_styles = Vec::new();
        let mut carried_non_reused = false;
        let mut bumped_reused_epoch = false;
        let mut para_changed = text_layout::scratch::take_changed_paragraphs();
        for attempt in 0..2 {
            carried_non_reused = false;
            para_changed.clear();
            if attempt > 0 { bumped_reused_epoch = true; }
            let mut trailing_sizes = if has_trailing == Some(false) {
                Vec::new()
            } else {
                let lm = self.tree.split_layout_mut();
                let sizes = inline::measure_trailing_children_mut(&mut taffy, lm.nodes, lm.topo, root_slot, lm.tables, text, scale, Some(self.departing_glides));
                if has_trailing.is_none() { has_trailing = Some(!sizes.is_empty()); }
                sizes
            };
            let mut root_width_clamped = false;
            {
                let _layout_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
                run_solve_layout(&mut self.tree, &self.delta, self.departing_glides, &mut taffy, root_id, room, text, scale, &trailing_sizes, &mut para_changed, has_secure);
                // If synchronous fallback registration (e.g. a prewarmed CJK/script cache hit)
                // advanced `text_epoch` mid-pass, earlier text leaves and reused memos were
                // measured in the old fonts; re-dirty text leaves and re-measure in the new fonts.
                for _ in 0..2 {
                    let now_epoch = text.text_epoch();
                    if now_epoch == text_epoch { break; }
                    text_epoch = now_epoch;
                    dirty_text_nodes(&mut taffy, &self.tree, |n| n.text().is_some());
                    if has_trailing != Some(false) {
                        let lm = self.tree.split_layout_mut();
                        trailing_sizes = inline::measure_trailing_children_mut(&mut taffy, lm.nodes, lm.topo, root_slot, lm.tables, text, scale, Some(self.departing_glides));
                    }
                    run_solve_layout(&mut self.tree, &self.delta, self.departing_glides, &mut taffy, root_id, room, text, scale, &trailing_sizes, &mut para_changed, has_secure);
                }
                let mut solve_room = room;
                if self.content_sizing.fits_width()
                    && let Some((max_w, _)) = self.content_limits.1
                    && max_w.is_finite()
                    && max_w > 0.0
                    && taffy.box_layout(root_id).size().width >= max_w - 0.5
                {
                    let mut style = taffy.style(root_id).clone();
                    style.set_width(length(max_w));
                    taffy.set_style_and_mark_ancestors(root_id, style, std::iter::empty());
                    solve_room = Size { width: AvailableSpace::Definite(max_w), ..room };
                    root_width_clamped = true;
                    run_solve_layout(&mut self.tree, &self.delta, self.departing_glides, &mut taffy, root_id, solve_room, text, scale, &trailing_sizes, &mut para_changed, has_secure);
                }
                // `aspect_fit` elements laid out filling their room; fix each at the largest box
                // at its ratio inside it and lay out again, so siblings and alignment follow.
                let mut refit = false;
                if has_aspect_fit {
                    for i in self.tree.walk_present() {
                        let n = self.tree.node(i);
                        if let Some(fit) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.aspect_fit.as_deref()) {
                            let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
                            taffy.set_style_and_mark_ancestors(n.taffy, style, taffy_ancestors(&self.tree, n.parent()));
                            refit = true;
                        }
                    }
                    has_aspect_fit = refit;
                }
                if refit {
                    run_solve_layout(&mut self.tree, &self.delta, self.departing_glides, &mut taffy, root_id, solve_room, text, scale, &trailing_sizes, &mut para_changed, has_secure);
                }
                // Auto-height `El::line_widget` children measure at their enclosing text field's
                // resolved content width and feed the measured height back into paragraph gaps on
                // the same frame.
                if has_auto_line_widgets != Some(false) {
                    for _ in 0..3 {
                        let changed = {
                            let lm = self.tree.split_layout_mut();
                            inline::measure_auto_line_widgets_mut(&mut taffy, lm.nodes, lm.topo, root_slot, lm.tables, text, scale, &trailing_sizes, Some(self.departing_glides))
                        };
                        if !changed { break; }
                        run_solve_layout(&mut self.tree, &self.delta, self.departing_glides, &mut taffy, root_id, solve_room, text, scale, &trailing_sizes, &mut para_changed, has_secure);
                    }
                }
            }
            let present = self.tree.present_count();
            self.stats.layout_nodes = present;
            #[cfg(debug_assertions)]
            layout_diagnostics::collapsed_scrolls(&taffy, &*self.tree);

            applied_culls = eager_scroll_cull::mark_deferred_rows(self, &mut taffy, text, scale, &cull_plan);
            let place_summary = self.place_for_solve(&taffy, text_epoch, scale.to_bits());
            placed_nodes = placed_nodes.saturating_add(present);
            above_fit_styles.clear();
            #[cfg(debug_assertions)]
            if !place_summary.has_above_fit {
                debug_assert!(
                    !self.tree.iter_present_nodes().any(|n| n.above.as_ref().is_some_and(|a| a.fit)),
                    "place_for_solve missed an above.fit overlay"
                );
            }
            let fit_ran = place_summary.has_above_fit && self.fit_anchored(&mut taffy, &mut above_fit_styles);
            if fit_ran {
                run_solve_layout(&mut self.tree, &self.delta, self.departing_glides, &mut taffy, root_id, room, text, scale, &trailing_sizes, &mut para_changed, has_secure);
                let mut auto_widgets_ran = false;
                if has_auto_line_widgets != Some(false) {
                    for _ in 0..3 {
                        let changed = {
                            let lm = self.tree.split_layout_mut();
                            inline::measure_auto_line_widgets_mut(&mut taffy, lm.nodes, lm.topo, root_slot, lm.tables, text, scale, &trailing_sizes, Some(self.departing_glides))
                        };
                        if !changed { break; }
                        auto_widgets_ran = true;
                        run_solve_layout(&mut self.tree, &self.delta, self.departing_glides, &mut taffy, root_id, room, text, scale, &trailing_sizes, &mut para_changed, has_secure);
                    }
                }
                let prev_culls = applied_culls;
                applied_culls = eager_scroll_cull::mark_deferred_rows(self, &mut taffy, text, scale, &cull_plan);
                let refit_placed = super::spans::replace_after_fit(self, &taffy, &above_fit_styles, &place_summary, auto_widgets_ran || root_width_clamped, &prev_culls, &applied_culls);
                placed_nodes = placed_nodes.saturating_add(refit_placed);
            }
            let clean_text = if attempt == 0 && !fit_ran && self.reflow_widths.is_none_or(|m| m.is_empty()) {
                place_summary.clean_text_spans.as_slice()
            } else {
                &[]
            };
            if para_changed.len() > 1 {
                rune_core::sort::sort_by_u64_key_stable(&mut *para_changed, |&(idx, _)| idx as u64);
                para_changed.dedup_by_key(|(idx, _)| *idx);
            }
            if let Some(root) = root_slot {
                self.tree.ensure_origins();
                if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
                let (visited, carried, bumped) = layout_present_text(
                    &mut self.tree, &self.delta, &mut self.undo, self.reflow_widths,
                    self.departing_glides, &mut taffy, text, root, attempt,
                    text_epoch, scale, clean_text, para_changed.as_slice(),
                );
                text_visited_nodes = text_visited_nodes.saturating_add(visited);
                carried_non_reused |= carried;
                bumped_reused_epoch |= bumped;
            }
            crate::runtime::anchor::layout::deferred::recycle_clean_text_spans(place_summary.clean_text_spans);
            if text.text_epoch() == text_epoch || attempt == 1 { break; }
            // A fixed-size text leaf (unmeasured by Taffy) registered a synchronous fallback
            // during text layout; restore authored fit styles and re-solve once in the new epoch.
            text_epoch = text.text_epoch();
            if let Some(orig) = &orig_root_style {
                taffy.set_style_and_mark_ancestors(root_id, orig.clone(), std::iter::empty());
            }
            restore_fit_styles_with_scan(&mut taffy, &self.tree, above_fit_styles.drain(..), Some(RelayoutScanCache { has_aspect_fit, ..RelayoutScanCache::default() }));
            dirty_text_nodes(&mut taffy, &self.tree, |n| !n.deferred_offscreen() && n.text().is_some());
        }
        taffy.clear_scroll_cull_targets();
        self.eager_scroll_culls = Some(applied_culls);

        let visits = taffy_visits(&taffy);
        self.tree.node_index.set_last_solve_meta(visits, bumped_reused_epoch);
        if self.committing {
            self.stats.layout_total_nodes = self.tree.present_count();
            self.stats.layout_solver_visits = self.stats.layout_solver_visits.saturating_add(visits);
            self.stats.layout_placed_nodes = self.stats.layout_placed_nodes.saturating_add(placed_nodes);
            self.stats.layout_text_visited_nodes = self.stats.layout_text_visited_nodes.saturating_add(text_visited_nodes);
        }
        (taffy, above_fit_styles, carried_non_reused)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn run_solve_layout(
    tree: &mut types::TreeState,
    delta: &types::CommitDelta,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    taffy: &mut LayoutEngine,
    root_id: SlotId,
    room: Size<AvailableSpace>,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
    para_changed: &mut text_layout::ChangedParagraphs,
    has_secure: bool,
) {
    let lm = tree.split_layout_mut();
    text_layout::compute_layout_with_trailing_for_solve(
        taffy, root_id, room, lm.nodes, lm.tables, text, scale,
        trailing_sizes, delta, departing_glides, para_changed, has_secure,
    );
}

fn taffy_ancestors(tree: &types::TreeState, parent: Option<usize>) -> impl Iterator<Item = SlotId> + '_ {
    std::iter::successors(parent, |&p| tree.parent_of(p)).filter_map(|p| tree.get_node(p).map(|n| n.taffy))
}

fn dirty_text_nodes(taffy: &mut LayoutEngine, tree: &types::TreeState, pred: impl Fn(&Node) -> bool) {
    for i in tree.walk_present() {
        let n = tree.node(i);
        if pred(n) { taffy.mark_dirty_and_ancestors(n.taffy, taffy_ancestors(tree, n.parent())); }
    }
}

/// Restores fitted overlay styles and, according to `cached`, either skips the node scan
/// (`Some(c)` with `!c.has_aspect_fit`), restores `aspect_fit` room styles only (`Some(c)` with
/// `c.has_aspect_fit`), or performs one combined restore + presence scan (`None`) so subsequent
/// `Relayout` passes on the same tree skip all three full-tree scans when absent.
fn restore_fit_styles_with_scan(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    above_fit: impl IntoIterator<Item = (usize, CompactStyle)>,
    cached: Option<RelayoutScanCache>,
) -> RelayoutScanCache {
    for (i, orig) in above_fit {
        if let Some(n) = tree.get_node(i).filter(|n| !n.geom_flags.is_exiting()) {
            taffy.set_style_and_mark_ancestors(n.taffy, orig, taffy_ancestors(tree, n.parent()));
        }
    }
    let full_scan = cached.is_none();
    let mut out = cached.unwrap_or_default();
    if !full_scan && !out.has_aspect_fit { return out; }
    let mut has_aspect_fit = false;
    for i in tree.walk_present() {
        let n = tree.node(i);
        let Some(extra) = n.cold.extra() else { continue };
        if let Some(fit) = extra.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.aspect_fit.as_deref()) {
            let parent_row = n.parent().is_some_and(|p| {
                matches!(taffy.style(tree.node(p).taffy).flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
            });
            taffy.set_style_and_mark_ancestors(n.taffy, fit_room(&fit.1, parent_row), taffy_ancestors(tree, n.parent()));
            has_aspect_fit = true;
        }
        if full_scan
            && let Some(tn) = extra.text.as_ref()
            && let Some(rare) = tn.spec.cold.get().and_then(|c| c.rare.get())
        {
            if rare.trailing_last_line.is_some() { out.has_trailing = true; }
            if !out.has_auto_line_widgets && rare.line_widgets.iter().any(|w| w.auto) { out.has_auto_line_widgets = true; }
        }
    }
    out.has_aspect_fit = has_aspect_fit;
    out
}

rune_core::tls::thread_local! {
    static ANCHOR_PATHS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[inline]
fn anchor_lookup(
    tree: &types::TreeState,
    scrolls: &HashMap<NodeId, ScrollState>,
    path: &str,
    v: &crate::el::virtual_list::VirtualList,
) -> (Option<usize>, Option<usize>, bool, f64) {
    let scroll_idx = tree.index_of_path(&v.scroll_path)
        .or_else(|| tree.walk_nodes().find_map(|(i, n)| (n.path == v.scroll_path).then_some(i)));
    let list_idx = tree.index_of_path(path)
        .filter(|&i| tree.node(i).virtual_list())
        .or_else(|| tree.walk_nodes().find_map(|(i, n)| (n.path == path && n.virtual_list()).then_some(i)));
    let scroll = scroll_idx.and_then(|si| scrolls.get(&tree.node(si).id));
    let sticky = || scroll_idx.and_then(|si| tree.node(si).scroll).is_some_and(|s| s.stick_bottom);
    let held = if v.horizontal { false } else { scroll.map_or_else(sticky, |s| s.pinned()) };
    let raw = if v.horizontal { scroll.map_or(0.0, |s| s.x.offset) } else { scroll.map_or(0.0, |s| s.offset) };
    (scroll_idx, list_idx, held, raw)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn apply_virtual_anchor(
    tree: &types::TreeState, geom: types::NodeGeom<'_>, motion: Option<&tracks::MotionState>, v: &mut crate::el::virtual_list::VirtualList,
    list_idx: Option<usize>, scroll_idx: Option<usize>, raw: f64, held: bool, can_anchor: bool,
) {
    let (offset, pinned) = match (list_idx, scroll_idx) {
        (Some(li), Some(si)) => virtual_list::enclosing_growth::locate_in_tree_state(
            tree, geom, li, si, motion, v, raw, held, virtual_list::enclosing_growth::TreeGrowthMode::Applied,
        ),
        _ => v.locate(raw, held),
    };
    if held || pinned || v.passed() || v.no_anchor || !can_anchor {
        v.anchor = None;
    } else {
        v.update_first_visible_anchor(offset.min(v.camera_max_offset()));
    }
    if held || !can_anchor { v.anchor_offset = None; }
}
