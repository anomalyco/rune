//! Measure a retained tree at the new viewport and solve its layout.

use super::spans::build_relayout_spans;
use super::*;

impl Measurement<'_> {
    /// Lays the last commit's nodes out again at the viewport, in its layout tree. None when a
    /// virtual list's window has to move, which only the view can build.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn relayout(
        mut self,
        text: &mut TextSystem,
        prev_above_fit: &[(usize, CompactStyle)],
        prev_root_height: Option<Dimension>,
        committed_text_epoch: u64,
        has_secure_nodes: bool, has_inputs: bool,
        prev_scan: Option<RelayoutScanCache>,
        tx: &Tx,
    ) -> Option<(Measured, RelayoutScanCache)> {
        self.anchor_virtuals();
        let len = self.nodes.len();
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        nodes.reserve(len);
        let mut all_moved = true;
        for slot in self.nodes.iter_mut() {
            debug_assert!(has_inputs || slot.input.is_none());
            debug_assert!(has_secure_nodes || !slot.is_secure());
            if (has_inputs && slot.input.is_some()) || (has_secure_nodes && slot.is_secure()) {
                all_moved = false;
                // The new nodes lay their text out again; the cache then holds the only reference.
                // A by-paragraph field's goes with it, to re-break its paragraphs from.
                let kept = slot.take_text_layout().filter(|l| matches!(l, TextLayout::Paragraphs(_)));
                let mut copy = slot.clone();
                copy.set_text_layout(kept);
                copy.epoch = crate::runtime::paint::state::next_epoch();
                copy.clear_commit_marks();
                copy.set_elided(None);
                copy.set_virtual_mount(false);
                copy.clear_run_layout();
                copy.clear_tabular_layout();
                nodes.push(copy);
            } else if slot.has_table_overflow() {
                all_moved = false;
                let mut n = Node::clone_moved(slot);
                // Overflow slots are excluded from `ReusedSpan`, so `leaf_measure` skips recording
                // their pre-measure paragraph id; bump to a fresh epoch so `preserve_unchanged_epochs`
                // restores `slot.epoch` only if the original settled `ParagraphLayout` still matches.
                if matches!(n.text_layout(), Some(TextLayout::Paragraphs(_)))
                    || slot.text().is_some_and(|t| t.by_paragraph(false))
                {
                    n.epoch = crate::runtime::paint::state::next_epoch();
                }
                n.set_virtual_mount(false);
                nodes.push(n);
            } else {
                let mut n = Node::take_moved_inner(slot, false);
                n.set_virtual_mount(false);
                nodes.push(n);
            }
        }
        self.mark_quiet_rows(&mut nodes);
        let mut reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
        let mut split = std::mem::take(&mut self.memo_reuse.split_scratch);
        build_relayout_spans(self.nodes, &nodes, self.virtuals, self.path_ids, self.node_index, self.prev_eager_culls, all_moved, &mut split, &mut reused);
        self.memo_reuse.split_scratch = split;
        let root = nodes[0].taffy;
        let mut style = taffy.style(root).clone();
        if let Some(h) = prev_root_height {
            style.set_size(Size { width: style.size().width, height: h });
        }
        apply_root_sizing(&mut style, self.viewport, self.content_sizing, self.content_limits);
        taffy.set_style_and_mark_ancestors(root, style, std::iter::empty());
        // Restore authored unclamped styles on fitted anchored overlays and room styles on
        // `aspect_fit` elements so `solve` re-fits both against the new viewport. When no cached
        // scan is available yet, discover `aspect_fit`, `trailing_last_line`, and auto
        // `line_widgets` presence in a single pass so subsequent relayouts skip all three scans.
        let scan = restore_fit_styles_with_scan(&mut taffy, &nodes, prev_above_fit.iter().cloned(), prev_scan);
        if let Some(cached) = prev_scan {
            debug_assert!(
                cached.has_aspect_fit
                    || !nodes
                        .iter()
                        .any(|n| n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.aspect_fit.is_some())),
                "RelayoutScanCache missed an aspect_fit node"
            );
            debug_assert!(
                cached.has_trailing
                    || !nodes.iter().any(|n| {
                        n.text_spec().is_some_and(|t| {
                            t.cold
                                .get()
                                .and_then(|c| c.rare.get())
                                .is_some_and(|r| r.trailing_last_line.is_some())
                        })
                    }),
                "RelayoutScanCache missed a trailing_last_line node"
            );
            debug_assert!(
                cached.has_auto_line_widgets
                    || !nodes.iter().any(|n| n.text_spec().is_some_and(inline::has_auto_line_widgets)),
                "RelayoutScanCache missed an auto line_widget node"
            );
        }
        // As flattening does: secure leaves don't keep a measurement, and text leaves shaped at
        // an older font/fallback epoch must re-measure in the new fonts.
        text.sync_external_fonts();
        let text_epoch = text.text_epoch();
        if has_secure_nodes || text_epoch != committed_text_epoch {
            dirty_text_nodes(&mut taffy, &nodes, |n| {
                !n.deferred_offscreen()
                    && n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch)
            });
        } else {
            debug_assert!(
                nodes.iter().all(|n| {
                    n.deferred_offscreen()
                        || n.text().is_none_or(|t| !t.redacted && n.text_epoch() == text_epoch)
                }),
                "Relayout skipped dirty_text_nodes while a redacted or stale-epoch text node existed"
            );
        }
        let (layout, mut nodes, above_fit_styles, carried_non_reused) = self.solve_inner(
            text,
            taffy,
            root,
            nodes,
            &reused,
            scan.has_aspect_fit,
            Some(scan.has_trailing),
            Some(scan.has_auto_line_widgets),
            Some(has_secure_nodes),
            Some(text_epoch),
        );
        if self.measure_virtuals(&nodes, &layout, false, Some(tx)) || self.windows_move(&nodes, &layout) {
            memo_reuse::restore_moved_nodes(self.nodes, &mut nodes, types::NodeGeom::prev(&layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), types::NodeGeom::with_overrides(&layout, &self.next_overrides), &reused, self.departing_glides);
            reused.clear();
            self.memo_reuse.reused_scratch = reused;
            nodes.clear();
            *self.spare_nodes = nodes;
            *self.layout = layout; self.recycle_all_scratch();
            return None;
        }
        // The mounted rows are the ones shown, so none was culled.
        self.virtual_culled.clear();
        if self.committing {
            self.stats.layout_commit_kind = Some("relayout");
        }
        self.recycle_windowed_scratch(); Some((Measured {
            kind: CommitKind::Relayout,
            layout,
            owns_layout: true,
            nodes, root_origins: self.next_origins, local_overrides: self.next_overrides,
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
            network_status_read: None, shortcuts_inhibit_status_read: None, blur_allowed_read: None, system_screen_reader_read: None,
            clock_generation_read: None, keyboard_inset_read: None,
            view_wall_wake: None,
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: None,
            memo_reused: reused,
            selection: Vec::new(),
            above_fit_styles,
            root_authored_height: prev_root_height,
            carried_non_reused,
            retained_rebuilt: 0,
            retained_region_reads: Vec::new(),
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: None,
            in_place_retained: None,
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
        if self.virtuals.len() == 1 {
            let Some((path, v)) = self.virtuals.iter_mut().next() else { return };
            if !include(path.as_str()) { return; }
            let (scroll_idx, list_idx, held, raw) = anchor_lookup(self.nodes, self.path_ids, self.node_index, self.scrolls, path, v);
            let can_anchor = !v.nested || (raw.is_finite() && v.top.is_finite() && raw >= v.top);
            apply_virtual_anchor(self.nodes, types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), self.motion, v, list_idx, scroll_idx, raw, held, can_anchor);
            return;
        }
        // Anchor outer lists before nested ones so nested lists observe their ancestors' anchors.
        ANCHOR_PATHS.with(|cell| {
            let mut paths = cell.borrow_mut();
            let mut count = 0usize;
            for p in self.virtuals.keys() {
                if !include(p.as_str()) { continue; }
                if let Some(slot) = paths.get_mut(count) { slot.clear(); slot.push_str(p); } else { paths.push(p.clone()); }
                count += 1;
            }
            if count > 1 {
                rune_core::sort::small_sort_unstable_by(&mut paths[..count], |a, b| {
                    a.len() < b.len()
                });
            }
            for i in 0..count {
                let path = paths[i].as_str();
                let Some(v) = self.virtuals.get(path) else { continue };
                let (scroll_idx, list_idx, held, raw) = anchor_lookup(self.nodes, self.path_ids, self.node_index, self.scrolls, path, v);
                let can_anchor = crate::runtime::commit::measure::virtuals::nested_anchor::list_may_own_anchor(self.virtuals, path, true, raw);
                let Some(v) = self.virtuals.get_mut(path) else { continue };
                apply_virtual_anchor(self.nodes, types::NodeGeom::prev(self.layout, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), self.motion, v, list_idx, scroll_idx, raw, held, can_anchor);
            }
            if paths.len() > 16 { paths.truncate(16); paths.shrink_to(16); }
            for s in paths.iter_mut() { s.clear(); if s.capacity() > 128 { s.shrink_to(128); } }
        });
    }

    /// Marks which nodes mount quietly, as `populate_virtual_children` marks a virtual list's rows.
    fn mark_quiet_rows(&mut self, nodes: &mut [Node]) {
        if self.virtuals.is_empty() {
            return;
        }
        for (path, v) in self.virtuals.iter_mut() {
            let Some(&list) = self.path_ids.get(path.as_str()).and_then(|id| self.node_index.get(id)) else { continue };
            let all_quiet = v.has_quiet_mounts_at(self.commits);
            let mut mounted = v.mounted_indices().peekable();
            for n in nodes.iter_mut().skip(list + 1).take_while(|n| n.parent() >= Some(list)).filter(|n| n.parent() == Some(list)) {
                let q = if all_quiet
                    && mounted
                        .peek()
                        .is_some_and(|&r| n.key.as_deref() == Some(v.keys[r].as_str()))
                {
                    mounted.next();
                    true
                } else {
                    n.key.as_deref().and_then(|k| v.index_of(k)).is_some_and(|row| v.mounts_quietly(row, self.commits))
                };
                n.set_virtual_mount(q);
            }
        }
    }

    /// Whether a virtual list's viewport came near the edge of its mounted rows, or its rows grew
    /// a viewport past the overscan; the view then mounts the window again.
    #[doc(hidden)] pub fn windows_move(&self, nodes: &[Node], taffy: &LayoutEngine) -> bool {
        self.windows_move_excluding(nodes, taffy, |_| false)
    }

    #[doc(hidden)] pub fn windows_move_excluding(
        &self,
        nodes: &[Node],
        taffy: &LayoutEngine,
        exclude: impl Fn(&str) -> bool,
    ) -> bool {
        let node_idx_at = |path: &str, keep: fn(&Node) -> bool| {
            self.path_ids
                .get(path)
                .and_then(|id| self.node_index.get(id))
                .copied()
                .filter(|&i| nodes.get(i).is_some_and(|n| n.path == path && keep(n)))
                .or_else(|| nodes.iter().position(|n| n.path == path && keep(n)))
        };
        self.virtuals.iter().any(|(path, v)| {
            if exclude(path) {
                return false;
            }
            let list_idx = node_idx_at(path, Node::virtual_list);
            let scroll_idx = node_idx_at(&v.scroll_path, |_| true);
            if list_idx.is_some_and(|i| nodes[i].hidden()) || scroll_idx.is_some_and(|i| nodes[i].hidden()) {
                return false;
            }
            let scroll = scroll_idx
                .and_then(|si| self.scrolls.get(&nodes[si].id))
                .or_else(|| self.path_ids.get(v.scroll_path.as_str()).and_then(|id| self.scrolls.get(id)));
            if scroll.is_none() && scroll_idx.is_none() { return false; }
            let (raw, held) = scroll.map_or_else(
                || (0.0, !v.horizontal && scroll_idx.and_then(|si| nodes[si].scroll).is_some_and(|sc| sc.stick_bottom)),
                |s| if v.horizontal { (s.x.offset, false) } else { (s.offset, s.pinned()) },
            );
            let (offset, pinned) = match (list_idx, scroll_idx) {
                (Some(li), Some(si)) => virtual_list::enclosing_growth::at_in_tree(
                    nodes, self.curr_geom(taffy), li, si, self.motion, v, raw, held,
                    virtual_list::enclosing_growth::TreeGrowthMode::PreApply {
                        tx: None, first: self.commits == 0,
                        reduced_motion: self.reduced_motion, viewport: self.viewport, geom: self.curr_geom(taffy),
                    },
                ),
                _ => v.at(raw, held),
            };
            v.needs_window(offset, pinned) || v.spare(offset, pinned) > v.viewport
        }) || self.virtual_items.iter().any(|(path, c)| {
            !exclude(path)
                && !node_idx_at(path, Node::virtual_items).is_some_and(|i| nodes[i].hidden())
                && c.wants_window(path, self.focused)
        })
    }

    /// Lays `nodes` out from `root_id` at the viewport, places them, and lays out their text.
    #[doc(hidden)] pub fn solve(&mut self, text: &mut TextSystem, taffy: LayoutEngine, root_id: SlotId, nodes: Vec<Node>, reused: &[memo_reuse::ReusedSpan]) -> (LayoutEngine, Vec<Node>, Vec<(usize, CompactStyle)>, bool) {
        self.solve_inner(text, taffy, root_id, nodes, reused, true, None, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_inner(
        &mut self,
        text: &mut TextSystem,
        mut taffy: LayoutEngine,
        root_id: SlotId,
        mut nodes: Vec<Node>,
        reused: &[memo_reuse::ReusedSpan],
        mut has_aspect_fit: bool,
        mut has_trailing: Option<bool>,
        mut has_auto_line_widgets: Option<bool>,
        mut has_secure_nodes: Option<bool>,
        verified_text_epoch: Option<u64>,
    ) -> (LayoutEngine, Vec<Node>, Vec<(usize, CompactStyle)>, bool) {
        reset_taffy_visits(&mut taffy);
        let mut placed_nodes = 0usize;
        let mut text_visited_nodes = 0usize;
        let scale = self.env.scale;
        if has_trailing.is_none() || has_auto_line_widgets.is_none() || has_secure_nodes.is_none() {
            let discovered = discover_solve_scan_flags(self.node_index, self.nodes, &nodes, reused);
            has_aspect_fit = (discovered & crate::runtime::node_index::SCAN_ASPECT_FIT) != 0;
            has_trailing = Some((discovered & crate::runtime::node_index::SCAN_TRAILING) != 0);
            has_auto_line_widgets = Some((discovered & crate::runtime::node_index::SCAN_AUTO_LINE_WIDGETS) != 0);
            has_secure_nodes = Some((discovered & crate::runtime::node_index::SCAN_SECURE) != 0);
            if self.committing { self.node_index.set_pending_scan_flags(discovered); }
            #[cfg(debug_assertions)]
            {
                let mut exact = 0u8;
                for n in &nodes {
                    exact |= scan_node_solve_flags(n);
                }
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
            if self.committing { self.node_index.set_pending_scan_flags(flags); }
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
                dirty_text_nodes(&mut taffy, &nodes, |n| !n.deferred_offscreen() && n.text().is_some());
            } else if self.commits == 0 || text_epoch != self.memo_reuse.committed_text_epoch {
                // `reused` holds only live nodes from the prior committed tree (parked splices
                // never enter `reused`); scan them whenever `committed_text_epoch` lags `text_epoch`.
                for span in reused {
                    for n in &nodes[span.new_start..span.new_start + span.len] {
                        if !n.deferred_offscreen() && n.cold.text_ref().is_some_and(|t| t.epoch != text_epoch) {
                            taffy.mark_dirty_and_ancestors(n.taffy, taffy_ancestors(&nodes, n.parent()));
                        }
                    }
                }
            } else {
                #[cfg(debug_assertions)]
                for span in reused {
                    debug_assert!(
                        nodes[span.new_start..span.new_start + span.len].iter().all(|n| {
                            n.deferred_offscreen() || n.cold.text_ref().is_none_or(|t| t.epoch == text_epoch)
                        }),
                        "reused span skipped text_epoch check while a stale-epoch text node existed",
                    );
                }
            }
        }
        let cull_plan = eager_scroll_cull::prepare_cull_plan(self, &mut taffy, &mut nodes, reused);
        let mut applied_culls = Vec::new();
        let orig_root_style = self.content_sizing.fits_width().then(|| taffy.style(root_id).clone());
        let mut above_fit_styles = Vec::new();
        let mut carried_non_reused = false;
        let mut bumped_reused_epoch = false;
        let mut para_changed = text_layout::scratch::take_changed_paragraphs();
        for attempt in 0..2 {
            carried_non_reused = false;
            para_changed.clear();
            if attempt > 0 {
                bumped_reused_epoch = true;
            }
            let mut trailing_sizes = if has_trailing == Some(false) {
                Vec::new()
            } else {
                let sizes = inline::measure_trailing_children_mut(&mut taffy, &mut nodes, self.tables, text, scale, Some(self.departing_glides));
                if has_trailing.is_none() {
                    has_trailing = Some(!sizes.is_empty());
                }
                sizes
            };
            let mut root_width_clamped = false;
            {
                let _layout_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
                text_layout::compute_layout_with_trailing_for_solve(&mut taffy, root_id, room, &mut nodes, self.tables, text, scale, &trailing_sizes, reused, self.departing_glides, &mut para_changed, has_secure);
                // If synchronous fallback registration (e.g. a prewarmed CJK/script cache hit)
                // advanced `text_epoch` mid-pass, earlier text leaves and reused memos were
                // measured in the old fonts; re-dirty text leaves and re-measure in the new fonts.
                for _ in 0..2 {
                    let now_epoch = text.text_epoch();
                    if now_epoch == text_epoch { break; }
                    text_epoch = now_epoch;
                    dirty_text_nodes(&mut taffy, &nodes, |n| n.text().is_some());
                    if has_trailing != Some(false) {
                        trailing_sizes = inline::measure_trailing_children_mut(&mut taffy, &mut nodes, self.tables, text, scale, Some(self.departing_glides));
                    }
                    text_layout::compute_layout_with_trailing_for_solve(&mut taffy, root_id, room, &mut nodes, self.tables, text, scale, &trailing_sizes, reused, self.departing_glides, &mut para_changed, has_secure);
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
                    text_layout::compute_layout_with_trailing_for_solve(&mut taffy, root_id, solve_room, &mut nodes, self.tables, text, scale, &trailing_sizes, reused, self.departing_glides, &mut para_changed, has_secure);
                }
                // `aspect_fit` elements laid out filling their room; fix each at the largest box
                // at its ratio inside it and lay out again, so siblings and alignment follow.
                let mut refit = false;
                if has_aspect_fit {
                    for n in &nodes {
                        if let Some(fit) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.aspect_fit.as_deref()) {
                            let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
                            taffy.set_style_and_mark_ancestors(n.taffy, style, taffy_ancestors(&nodes, n.parent()));
                            refit = true;
                        }
                    }
                    has_aspect_fit = refit;
                }
                if refit {
                    text_layout::compute_layout_with_trailing_for_solve(&mut taffy, root_id, solve_room, &mut nodes, self.tables, text, scale, &trailing_sizes, reused, self.departing_glides, &mut para_changed, has_secure);
                }
                // Auto-height `El::line_widget` children measure at their enclosing text field's
                // resolved content width and feed the measured height back into paragraph gaps on
                // the same frame.
                if has_auto_line_widgets != Some(false) {
                    for _ in 0..3 {
                        if !inline::measure_auto_line_widgets_mut(&mut taffy, &mut nodes, self.tables, text, scale, &trailing_sizes, Some(self.departing_glides)) {
                            break;
                        }
                        text_layout::compute_layout_with_trailing_for_solve(&mut taffy, root_id, solve_room, &mut nodes, self.tables, text, scale, &trailing_sizes, reused, self.departing_glides, &mut para_changed, has_secure);
                    }
                }
            }
            self.stats.layout_nodes = nodes.len();
            #[cfg(debug_assertions)]
            layout_diagnostics::collapsed_scrolls(&taffy, &nodes);

            applied_culls = eager_scroll_cull::mark_deferred_rows(
                self, &mut taffy, &mut nodes, text, scale, &cull_plan,
            );
            let place_summary = self.place_with_reused_for_solve(
                &taffy,
                &mut nodes,
                if attempt == 0 { reused } else { &[] },
                text_epoch,
                scale.to_bits(),
            );
            placed_nodes = placed_nodes.saturating_add(nodes.len());
            above_fit_styles.clear();
            #[cfg(debug_assertions)]
            if !place_summary.has_above_fit {
                debug_assert!(
                    !nodes.iter().any(|n| n.above.as_ref().is_some_and(|a| a.fit)),
                    "place_with_reused_for_solve missed an above.fit overlay"
                );
            }
            let fit_ran = place_summary.has_above_fit
                && self.fit_anchored(&mut taffy, &nodes, &mut above_fit_styles);
            if fit_ran {
                text_layout::compute_layout_with_trailing_for_solve(&mut taffy, root_id, room, &mut nodes, self.tables, text, scale, &trailing_sizes, reused, self.departing_glides, &mut para_changed, has_secure);
                let mut auto_widgets_ran = false;
                if has_auto_line_widgets != Some(false) {
                    for _ in 0..3 {
                        if !inline::measure_auto_line_widgets_mut(&mut taffy, &mut nodes, self.tables, text, scale, &trailing_sizes, Some(self.departing_glides)) { break; }
                        auto_widgets_ran = true;
                        text_layout::compute_layout_with_trailing_for_solve(&mut taffy, root_id, room, &mut nodes, self.tables, text, scale, &trailing_sizes, reused, self.departing_glides, &mut para_changed, has_secure);
                    }
                }
                let prev_culls = applied_culls;
                applied_culls = eager_scroll_cull::mark_deferred_rows(self, &mut taffy, &mut nodes, text, scale, &cull_plan);
                let refit_placed = super::spans::replace_after_fit(self, &taffy, &mut nodes, &above_fit_styles, &place_summary, auto_widgets_ran || root_width_clamped, &prev_culls, &applied_culls);
                placed_nodes = placed_nodes.saturating_add(refit_placed);
            }
            debug_assert!(reused.windows(2).all(|w| w[0].new_start + w[0].len <= w[1].new_start));
            let clean_text = if attempt == 0
                && !fit_ran
                && self.reflow_widths.is_none_or(|m| m.is_empty())
            {
                place_summary.clean_text_spans.as_slice()
            } else {
                &[]
            };
            if para_changed.len() > 1 {
                rune_core::sort::sort_by_u64_key_stable(&mut *para_changed, |&(idx, _)| idx as u64);
                para_changed.dedup_by_key(|(idx, _)| *idx);
            }
            let (mut clean_idx, mut span_idx, mut pc_idx, mut i) = (0usize, 0usize, 0usize, 0usize);
            while i < nodes.len() {
                if !clean_text.is_empty() && text.text_epoch() == text_epoch {
                    while clean_idx < clean_text.len() && clean_text[clean_idx].1 <= i { clean_idx += 1; }
                    if let Some(&(cs, ce)) = clean_text.get(clean_idx) && cs <= i {
                        while pc_idx < para_changed.len() && para_changed[pc_idx].0 < i { pc_idx += 1; }
                        let skip_end = para_changed.get(pc_idx).map_or(ce, |&(j, _)| ce.min(j));
                        if skip_end > i { i = skip_end; continue; }
                    }
                }
                let cur_i = i;
                i += 1;
                let i = cur_i;
                if nodes[i].deferred_offscreen() {
                    continue;
                }
                let Some(spec) = nodes[i].text_spec() else { continue };
                text_visited_nodes = text_visited_nodes.saturating_add(1);
                let ins = self.curr_geom(&taffy).inset(&nodes[i]);
                let w = (taffy.box_layout(nodes[i].taffy).w - ins[0] - ins[2]).max(0.0);
                let prev_text_epoch = nodes[i].text_epoch();
                let epoch_stale = prev_text_epoch != text.text_epoch();
                let mut epoch_bumped = false;
                while span_idx < reused.len() && reused[span_idx].new_start + reused[span_idx].len <= i { span_idx += 1; }
                let reused_old = reused.get(span_idx)
                    .filter(|s| i >= s.new_start && i < s.new_start + s.len)
                    .and_then(|s| self.nodes.get(s.old_start + (i - s.new_start)));
                let has_inline = text_layout::needs_inline_placement(spec);
                let is_live = spec.cold.live.is_some();
                let reflow = reused_old.and_then(|old| {
                    self.reflow_widths.filter(|m| !m.is_empty()).and_then(|m| m.get(&old.id).copied())
                });
                while pc_idx < para_changed.len() && para_changed[pc_idx].0 < i { pc_idx += 1; }
                let orig_para = para_changed.get(pc_idx).filter(|&&(j, _)| j == i).map(|&(_, id)| id);
                let kept_valid = attempt == 0 && if let Some(old) = reused_old {
                    if is_live {
                        text_layout::can_keep_live_text_layout(&nodes[i], spec, old, self.prev_geom(&taffy), w, epoch_stale, reflow)
                    } else {
                        orig_para.is_none_or(|old_id| matches!(nodes[i].text_layout(), Some(TextLayout::Paragraphs(p)) if Some(p.id()) == old_id))
                            && text_layout::can_keep_reused_text_layout_with_text(&nodes[i], spec, old, self.prev_geom(&taffy), self.curr_geom(&taffy), w, scale, epoch_stale, reflow, text)
                    }
                } else {
                    let carried = text_layout::can_keep_carried_single_line_layout(&nodes[i], spec, w, scale, epoch_stale);
                    if carried {
                        carried_non_reused = true;
                    }
                    carried
                };
                if kept_valid {
                    if has_inline { inline::place_inline_children_with_glides(&mut taffy, text, &mut nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, i, scale, self.departing_glides); }
                    continue;
                }
                let reflow_relaid = reflow.is_some();
                let had_waiting = orig_para == Some(None)
                    || matches!(nodes[i].text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
                let prev_para_id = orig_para.unwrap_or_else(|| match nodes[i].text_layout() {
                    Some(TextLayout::Paragraphs(p)) if !p.waiting() => Some(p.id()),
                    _ => None,
                });
                if is_live {
                    if nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some()) {
                        lay_out_text_inner(text, &mut nodes[i], self.tables, self.curr_geom(&taffy), w, scale, true);
                        nodes[i].epoch = crate::runtime::paint::state::next_epoch();
                        if reused_old.is_some() { bumped_reused_epoch = true; }
                        if has_inline {
                            inline::place_inline_children_with_glides(&mut taffy, text, &mut nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, i, scale, self.departing_glides);
                            if reflow_relaid { inline::bump_inline_descendant_epochs(&mut nodes, i); }
                        }
                        continue;
                    }
                    if reused_old.is_some() {
                        nodes[i].epoch = crate::runtime::paint::state::next_epoch();
                        epoch_bumped = true;
                        bumped_reused_epoch = true;
                    }
                } else {
                    tracks::record_departing_glide(self.departing_glides, &nodes[i]);
                    text_layout::release_non_paragraph_layout(&mut nodes[i]);
                }
                lay_out_text(text, &mut nodes[i], self.tables, self.curr_geom(&taffy), w, scale);
                let para_id_changed = (reused_old.is_some() || prev_para_id.is_some())
                    && matches!(nodes[i].text_layout(), Some(TextLayout::Paragraphs(p)) if Some(p.id()) != prev_para_id);
                if !epoch_bumped && (reflow_relaid || had_waiting || para_id_changed || nodes[i].text_epoch() != prev_text_epoch) {
                    nodes[i].epoch = crate::runtime::paint::state::next_epoch();
                    if reused_old.is_some() { bumped_reused_epoch = true; }
                }
                if has_inline {
                    inline::place_inline_children_with_glides(&mut taffy, text, &mut nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, i, scale, self.departing_glides);
                    if reflow_relaid {
                        inline::bump_inline_descendant_epochs(&mut nodes, i);
                        if reused_old.is_some() { bumped_reused_epoch = true; }
                    }
                }
            }
            if text.text_epoch() == text_epoch || attempt == 1 { break; }
            // A fixed-size text leaf (unmeasured by Taffy) registered a synchronous fallback
            // during text layout; restore authored fit styles and re-solve once in the new epoch.
            text_epoch = text.text_epoch();
            if let Some(orig) = &orig_root_style {
                taffy.set_style_and_mark_ancestors(root_id, orig.clone(), std::iter::empty());
            }
            restore_fit_styles_with_scan(&mut taffy, &nodes, above_fit_styles.drain(..), Some(RelayoutScanCache { has_aspect_fit, ..RelayoutScanCache::default() }));
            dirty_text_nodes(&mut taffy, &nodes, |n| !n.deferred_offscreen() && n.text().is_some());
        }
        taffy.clear_scroll_cull_targets();
        self.eager_scroll_culls = Some(applied_culls);

        let visits = taffy_visits(&taffy);
        self.node_index.set_last_solve_meta(visits, bumped_reused_epoch);
        if self.committing {
            self.stats.layout_total_nodes = nodes.len();
            self.stats.layout_solver_visits = self.stats.layout_solver_visits.saturating_add(visits);
            self.stats.layout_placed_nodes = self.stats.layout_placed_nodes.saturating_add(placed_nodes);
            self.stats.layout_text_visited_nodes = self.stats.layout_text_visited_nodes.saturating_add(text_visited_nodes);
        }
        (taffy, nodes, above_fit_styles, carried_non_reused)
    }
}

#[inline(always)]
fn scan_node_solve_flags(n: &Node) -> u8 {
    let mut bits = 0u8;
    if n.is_secure() || n.in_secure() { bits |= crate::runtime::node_index::SCAN_SECURE; }
    if n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.aspect_fit.is_some()) {
        bits |= crate::runtime::node_index::SCAN_ASPECT_FIT;
    }
    if let Some(spec) = n.text_spec()
        && let Some(rare) = spec.cold.get().and_then(|c| c.rare.get())
    {
        if rare.trailing_last_line.is_some() {
            bits |= crate::runtime::node_index::SCAN_TRAILING;
        }
        if rare.line_widgets.iter().any(|w| w.auto) {
            bits |= crate::runtime::node_index::SCAN_AUTO_LINE_WIDGETS;
        }
    }
    bits
}

fn discover_solve_scan_flags(
    node_index: &NodeIndex,
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
) -> u8 {
    if let Some(prev_flags) = node_index.committed_scan_flags_if_synced(old_nodes.len())
        && !reused.is_empty()
        && reused
            .windows(2)
            .all(|w| w[0].new_start + w[0].len <= w[1].new_start)
    {
        let mut flags = prev_flags;
        let n = nodes.len();
        let mut cur = 0usize;
        for span in reused {
            if span.len == 0
                || span.new_start < cur
                || span.new_start.checked_add(span.len).is_none_or(|e| e > n)
                || span.old_start.checked_add(span.len).is_none_or(|e| e > old_nodes.len())
            {
                continue;
            }
            for node in &nodes[cur..span.new_start] {
                flags |= scan_node_solve_flags(node);
            }
            cur = span.new_start + span.len;
        }
        for node in &nodes[cur..n] {
            flags |= scan_node_solve_flags(node);
        }
        return flags;
    }
    let mut flags = 0u8;
    for node in nodes {
        flags |= scan_node_solve_flags(node);
    }
    flags
}

fn taffy_ancestors(nodes: &[Node], parent: Option<usize>) -> impl Iterator<Item = SlotId> + '_ {
    std::iter::successors(parent, |&p| nodes[p].parent()).map(|p| nodes[p].taffy)
}

fn dirty_text_nodes(taffy: &mut LayoutEngine, nodes: &[Node], pred: impl Fn(&Node) -> bool) {
    for n in nodes.iter().filter(|n| pred(n)) {
        taffy.mark_dirty_and_ancestors(n.taffy, taffy_ancestors(nodes, n.parent()));
    }
}

/// Restores fitted overlay styles and, according to `cached`, either skips the node scan
/// (`Some(c)` with `!c.has_aspect_fit`), restores `aspect_fit` room styles only (`Some(c)` with
/// `c.has_aspect_fit`), or performs one combined restore + presence scan (`None`) so subsequent
/// `Relayout` passes on the same tree skip all three full-tree scans when absent.
fn restore_fit_styles_with_scan(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    above_fit: impl IntoIterator<Item = (usize, CompactStyle)>,
    cached: Option<RelayoutScanCache>,
) -> RelayoutScanCache {
    for (i, orig) in above_fit {
        if let Some(n) = nodes.get(i) {
            taffy.set_style_and_mark_ancestors(n.taffy, orig, taffy_ancestors(nodes, n.parent()));
        }
    }
    let full_scan = cached.is_none();
    let mut out = cached.unwrap_or_default();
    if !full_scan && !out.has_aspect_fit { return out; }
    let mut has_aspect_fit = false;
    for n in nodes {
        let Some(extra) = n.cold.extra() else { continue };
        if let Some(fit) = extra.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.aspect_fit.as_deref()) {
            let parent_row = n.parent().is_some_and(|p| {
                matches!(taffy.style(nodes[p].taffy).flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
            });
            taffy.set_style_and_mark_ancestors(n.taffy, fit_room(&fit.1, parent_row), taffy_ancestors(nodes, n.parent()));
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
    nodes: &[Node], path_ids: &HashMap<types::NodePath, NodeId>, node_index: &NodeIndex,
    scrolls: &HashMap<NodeId, ScrollState>, path: &str, v: &crate::el::virtual_list::VirtualList,
) -> (Option<usize>, Option<usize>, bool, f64) {
    let scroll_idx = path_ids.get(v.scroll_path.as_str()).and_then(|id| node_index.get(id)).copied()
        .filter(|&i| nodes.get(i).is_some_and(|n| n.path == v.scroll_path))
        .or_else(|| nodes.iter().position(|n| n.path == v.scroll_path));
    let list_idx = path_ids.get(path).and_then(|id| node_index.get(id)).copied()
        .filter(|&i| nodes.get(i).is_some_and(|n| n.path == path && n.virtual_list()))
        .or_else(|| nodes.iter().position(|n| n.path == path && n.virtual_list()));
    let scroll = scroll_idx.and_then(|si| scrolls.get(&nodes[si].id));
    let sticky = || scroll_idx.and_then(|si| nodes[si].scroll).is_some_and(|s| s.stick_bottom);
    let held = if v.horizontal { false } else { scroll.map_or_else(sticky, |s| s.pinned()) };
    let raw = if v.horizontal { scroll.map_or(0.0, |s| s.x.offset) } else { scroll.map_or(0.0, |s| s.offset) };
    (scroll_idx, list_idx, held, raw)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn apply_virtual_anchor(
    nodes: &[Node], geom: types::NodeGeom<'_>, motion: Option<&tracks::MotionState>, v: &mut crate::el::virtual_list::VirtualList,
    list_idx: Option<usize>, scroll_idx: Option<usize>, raw: f64, held: bool, can_anchor: bool,
) {
    let (offset, pinned) = match (list_idx, scroll_idx) {
        (Some(li), Some(si)) => virtual_list::enclosing_growth::locate_in_tree(
            nodes, geom, li, si, motion, v, raw, held, virtual_list::enclosing_growth::TreeGrowthMode::Applied,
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
