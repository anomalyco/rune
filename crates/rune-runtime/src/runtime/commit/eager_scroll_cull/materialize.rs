//! In-place row materialization & offscreen text release for culled definite-height scroll lists.

use std::rc::Rc;
use std::time::Duration;

use super::super::*;
use super::cache::{RowSpan, next_present_in_subtree};
use super::eligibility::row_matches_reveal;
use super::{EagerCullViewport, MANDATORY_OVERSCAN_VIEWPORTS, OVERSCAN_VIEWPORTS, RELEASE_VIEWPORTS};
use crate::el::{Flow, Pin};
use crate::runtime::motion::tracks::scrolling::scrolled_delta_f64_tree;

/// Time budget for progressive outward overscan materialization per scroll-cull update.
const OVERSCAN_BUDGET: Duration = Duration::from_millis(2);
/// Minimum extra overscan rows materialized beyond the mandatory band before yielding on time.
const MIN_EXTRA_OVERSCAN_ROWS: usize = 2;

#[inline]
fn row_range(
    rows: &[RowSpan], tree: &types::TreeState, geom: types::NodeGeom<'_>, y0: f32, y1: f32,
) -> (usize, usize) {
    let start = rows.partition_point(|r| {
        let l = geom.local_tree(tree, r.row_slot as usize);
        l.y + l.h < y0
    });
    let end = start + rows[start..].partition_point(|r| geom.local_tree(tree, r.row_slot as usize).y <= y1);
    (start, end)
}

#[inline]
fn has_unpinned_outside(
    row_count: usize, band_start: usize, band_end: usize, pinned_children: &[u32],
) -> bool {
    if band_start > 1 {
        let need_lo = band_start - 1;
        let lo_pins = pinned_children.partition_point(|&p| (p as usize) < band_start)
            - pinned_children.partition_point(|&p| p == 0);
        if lo_pins < need_lo { return true; }
    }
    let hi_start = band_end.max(1);
    if hi_start < row_count {
        let need_hi = row_count - hi_start;
        let hi_pins = pinned_children.partition_point(|&p| (p as usize) < row_count)
            - pinned_children.partition_point(|&p| (p as usize) < hi_start);
        if hi_pins < need_hi { return true; }
    }
    false
}

#[inline]
fn record_revealed_row(entry: &mut EagerCullViewport, ord: usize) {
    let ord_u32 = ord as u32;
    let in_band = ord_u32 >= entry.active_start && ord_u32 < entry.active_end;
    if !in_band && !entry.is_pinned(ord_u32) {
        if let Err(pos) = entry.revealed_rows.binary_search(&ord_u32) {
            entry.revealed_rows.insert(pos, ord_u32);
        }
    }
}

#[inline]
fn next_present_sibling(tree: &types::TreeState, cur: usize) -> Option<usize> {
    std::iter::successors(tree.next_sibling(cur), |&s| tree.next_sibling(s))
        .find(|&s| tree.is_present(s))
}

fn collect_list_rows(tree: &types::TreeState, list_idx: usize) -> (Vec<RowSpan>, bool, bool) {
    let mut rebuilt = Vec::new();
    let (mut rows_slot_sorted, mut dense_preorder) = (true, true);
    let (mut prev_slot, mut expected_slot) = (None, list_idx + 1);
    for cur in tree.children(list_idx) {
        if !tree.is_present(cur) { continue; }
        let cur_u32 = cur as u32;
        if let Some(ps) = prev_slot && cur_u32 <= ps { rows_slot_sorted = false; }
        prev_slot = Some(cur_u32);
        if dense_preorder {
            for s in tree.walk_present_from(cur) {
                if s != expected_slot {
                    dense_preorder = false;
                    break;
                }
                expected_slot += 1;
            }
        }
        rebuilt.push(RowSpan { row_slot: cur_u32 });
    }
    (rebuilt, rows_slot_sorted, dense_preorder)
}

/// Runs isolated `compute_subtree_layout` on one definite-size row whose interior was deferred,
/// clearing all descendant Taffy caches first so stale font-epoch measurements never survive,
/// then restoring the row's authored style while keeping its outer `(x, y, w, h)` intact.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn solve_single_row_subtree(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    row_slot: usize,
) {
    let mut cur = Some(row_slot);
    while let Some(s) = cur {
        taffy.clear_slot_cache(nodes[s].taffy);
        cur = next_present_in_subtree(nodes, topo, row_slot, s);
    }
    let taffy_slot = nodes[row_slot].taffy;
    let bl = taffy.box_layout(taffy_slot);
    let orig_style = taffy.style(taffy_slot).clone();
    let mut pinned = orig_style.clone();
    pinned.set_size(Size { width: length(bl.w), height: length(bl.h) });
    pinned.set_min_width(LengthPercentageAuto::AUTO);
    pinned.set_max_width(LengthPercentageAuto::AUTO);
    pinned.set_min_height(LengthPercentageAuto::AUTO);
    pinned.set_max_height(LengthPercentageAuto::AUTO);
    taffy.set_style_and_mark_ancestors(taffy_slot, pinned, std::iter::empty());
    let room = Size {
        width: AvailableSpace::Definite(bl.w),
        height: AvailableSpace::Definite(bl.h),
    };
    text_layout::compute_subtree_layout_with_trailing(
        taffy, taffy_slot, room, nodes, tables, text, scale, &[],
    );
    taffy.restore_style_after_subtree(taffy_slot, orig_style);
}

fn place_row_descendants(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    row_slot: usize,
) {
    let mut cur = next_present_in_subtree(nodes, topo, row_slot, row_slot);
    while let Some(i) = cur {
        cur = next_present_in_subtree(nodes, topo, row_slot, i);
        let mut l = taffy.box_layout(nodes[i].taffy);
        let parent = nodes[i].parent();
        let rtl_parent =
            parent.is_some_and(|p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing);
        if rtl_parent && let Some(p) = parent {
            l.x = types::NodeGeom::with_overrides(taffy, overrides).w(&nodes[p]) - l.x - l.w;
        }
        types::set_placed_geom(overrides, &mut nodes[i], rtl_parent);
        let [px, py] = parent.map_or([0.0, 0.0], |p| origins[p]);
        origins[i] = [px + l.x, py + l.y];
        nodes[i].set_deferred_offscreen(false);
    }
}

impl RuntimeCore {
    #[inline]
    fn finish_text_after_cull_change(&mut self, materialized: bool, epoch_before: u64) {
        if materialized {
            let prev_changed = self.scene.paint_changed().len();
            self.scene.present();
            let changed = &self.scene.paint_changed()[prev_changed..];
            if !changed.is_empty() {
                crate::runtime::hooks::paint::record_moved_slice(&mut self.paint, changed);
                crate::runtime::hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
            }
        }
        self.text.touch_kept_layouts();
        self.text.end_commit();
        if self.text.text_epoch() != epoch_before {
            self.commit.text_epoch = self.text.text_epoch();
            self.commit.dirty = true;
        }
    }

    /// Materializes a single deferred row rooted at `row_slot` in place: clears descendant Taffy
    /// caches, solves its interior subtree, places descendants, shapes text, syncs `paint.drawn`,
    /// lands frames in `Scene`, and invalidates `PaintKeep` epochs so the row paints cleanly on
    /// the current frame and exposes exact bounds to `a11y` immediately.
    fn materialize_row_in_place(&mut self, row_slot: usize) {
        if !self.tree.is_present(row_slot) { return; }
        let row_id = self.tree.node(row_slot).id;
        if self.commit.layout.mounted_node_index(row_id.0) != Some(row_slot) { return; }
        let scale = self.env.scale;
        self.tree.ensure_origins();
        {
            let lm = self.tree.split_layout_mut();
            super::ensure_row_text_shapes(lm.nodes, lm.topo, row_slot, scale);
        }
        {
            let _layout_time = crate::runtime::host_hooks::frame_profile_scope(
                crate::frame::profile::Phase::Layout,
            );
            solve_single_row_subtree(
                &mut self.commit.layout,
                self.tree.slots_slice(),
                self.tree.topo(),
                &self.tree.tables,
                &mut self.text,
                scale,
                row_slot,
            );
        }
        let had_deferred = self.tree
            .walk_present_from(row_slot)
            .any(|s| self.tree.node(s).deferred_offscreen());
        {
            let lm = self.tree.split_layout_mut();
            place_row_descendants(
                &self.commit.layout, lm.nodes, lm.topo, lm.local_overrides, lm.root_origins, row_slot,
            );
        }
        if had_deferred {
            self.commit.eager_scroll_cull.release_gen =
                self.commit.eager_scroll_cull.release_gen.wrapping_add(1);
            self.paint.dirty_epochs_clean = false;
        }
        self.commit.eager_scroll_cull.bump_mutation_gen();
        let row_target0 = self.node_target(row_slot);
        let drawn_len = self.paint.drawn.len();
        let (rx, ry, row_sid) = if row_slot < drawn_len
            && (self.paint.drawn[row_slot][2] > 0.0 || self.paint.drawn[row_slot][3] > 0.0)
        {
            (
                self.paint.drawn[row_slot][0],
                self.paint.drawn[row_slot][1],
                self.paint.spatial.cur_sid_of(row_slot),
            )
        } else {
            let [dx, dy] = scrolled_delta_f64_tree(
                &self.tree, &self.scroll.scrolls, &self.commit.virtuals, row_slot,
            );
            ((f64::from(row_target0[0]) + dx) as f32, (f64::from(row_target0[1]) + dy) as f32, 0)
        };
        let row_local = self.node_local(row_slot);
        if row_slot < drawn_len {
            self.paint.drawn[row_slot] = [rx, ry, row_local.w, row_local.h];
            self.paint.spatial.record_node_sid(row_slot, drawn_len, row_sid);
        }
        if self.scene_contains_at(row_slot, row_id) { self.scene_land_frame_at(row_slot, row_id, row_local); }
        self.tree.node_mut(row_slot).epoch = crate::runtime::paint::state::next_epoch();
        let mut cur = next_present_in_subtree(self.tree.slots_slice(), self.tree.topo(), row_slot, row_slot);
        while let Some(j) = cur {
            cur = next_present_in_subtree(self.tree.slots_slice(), self.tree.topo(), row_slot, j);
            let has_inline = {
                let (n, tables, overrides, exiting, hidden, origins) = self.tree.split_node_mut(j);
                if let Some(has_inline) = n.text_spec().map(text_layout::needs_inline_placement) {
                    let g = types::NodeGeom::curr(&self.commit.layout, overrides, exiting, hidden, origins);
                    let ins = g.inset(n);
                    let w = (g.w(n) - ins[0] - ins[2]).max(0.0);
                    relayout::lay_out_text(&mut self.text, n, tables, g, w, scale);
                    has_inline
                } else {
                    false
                }
            };
            if has_inline {
                let lm = self.tree.split_layout_mut();
                inline::place_inline_children(
                    &mut self.commit.layout,
                    &mut self.text,
                    lm.nodes,
                    lm.topo,
                    lm.tables,
                    lm.local_overrides,
                    lm.root_origins,
                    j,
                    scale,
                );
            }
            let local = self.node_local(j);
            let target = self.node_target(j);
            let nid = {
                let n = self.tree.node_mut(j);
                n.epoch = crate::runtime::paint::state::next_epoch();
                n.id
            };
            if j < drawn_len {
                let dx = target[0] - row_target0[0];
                let dy = target[1] - row_target0[1];
                self.paint.drawn[j] = [rx + dx, ry + dy, local.w, local.h];
                self.paint.spatial.record_node_sid(j, drawn_len, row_sid);
            }
            if self.scene_contains_at(j, nid) { self.scene_land_frame_at(j, nid, local); }
        }
        self.commit.layout.clear_box_written();
        self.paint.record_moved(self.tree.walk_present_from(row_slot).map(|s| self.tree.node(s).id));
    }

    #[inline]
    #[doc(hidden)] pub fn ensure_row_materialized(&mut self, row_slot: types::NodeSlot) -> bool {
        if self.tree.is_present(row_slot)
            && self.tree.walk_present_from(row_slot).skip(1).any(|s| self.tree.node(s).deferred_offscreen())
        {
            self.materialize_row_in_place(row_slot);
            true
        } else {
            false
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prune_revealed_rows(
        &mut self, entry: &mut EagerCullViewport, rows: &[RowSpan],
        band_start: usize, band_end: usize, ret_start: usize, ret_end: usize, park: bool,
    ) -> bool {
        if entry.revealed_rows.is_empty() { return false; }
        let row_count = rows.len();
        let mut revealed = std::mem::take(&mut entry.revealed_rows);
        let pinned = &entry.pinned_children;
        let mut released = false;
        revealed.retain(|&ord_u32| {
            let k = ord_u32 as usize;
            if k >= row_count
                || ord_u32 == 0
                || pinned.binary_search(&ord_u32).is_ok()
                || (k >= band_start && k < band_end)
            {
                return false;
            }
            if k >= ret_start && k < ret_end { return true; }
            released |= self.release_row_in_place(rows[k].row_slot as usize, park);
            false
        });
        entry.revealed_rows = revealed;
        released
    }

    fn release_row_in_place(&mut self, row_slot: usize, park: bool) -> bool {
        if !self.tree.is_present(row_slot) { return false; }
        let has_live_desc = self.tree.walk_present_from(row_slot).skip(1).any(|s| {
            let n = self.tree.node(s);
            !n.deferred_offscreen() || n.text_layout().is_some()
        });
        if !has_live_desc { return false; }
        // Bump even on textless rows because setting `DEFERRED_OFFSCREEN` changes `flags.epoch_bits()`.
        self.commit.eager_scroll_cull.release_gen =
            self.commit.eager_scroll_cull.release_gen.wrapping_add(1);
        self.commit.eager_scroll_cull.bump_mutation_gen();
        self.paint.dirty_epochs_clean = false;
        for s in self.tree.walk_present_from(row_slot) {
            self.commit.layout.clear_slot_cache(self.tree.node(s).taffy);
        }
        let text_epoch = self.text.text_epoch();
        let lm = self.tree.split_layout_mut();
        let mut released = false;
        let mut cur = next_present_in_subtree(lm.nodes, lm.topo, row_slot, row_slot);
        while let Some(s) = cur {
            cur = next_present_in_subtree(lm.nodes, lm.topo, row_slot, s);
            let n = &mut lm.nodes[s];
            if !n.deferred_offscreen() {
                n.set_deferred_offscreen(true);
                if n.is_implicit_static() {
                    crate::runtime::hooks::paint::record_moved_one(&mut self.paint, n.id);
                    crate::runtime::hooks::paint::record_origin_moved_one(&mut self.paint, n.id);
                }
            }
            if n.text_layout().is_some() {
                let fresh_epoch = n.text_epoch() == text_epoch;
                if let Some(laid) = n.take_text_layout() && park && fresh_epoch {
                    self.text.park_culled_layout(laid);
                }
                n.set_elided(None);
                released = true;
            }
        }
        released
    }

    #[inline]
    fn maybe_materialize_reveal_row(
        &mut self, entry: &mut EagerCullViewport, ord: usize, row_slot: usize,
        scope: Option<&str>, key: &str, highlight: Option<&str>,
    ) -> bool {
        if self.tree.is_present(row_slot)
            && self.tree.walk_present_from(row_slot).skip(1).any(|s| self.tree.node(s).deferred_offscreen())
            && row_matches_reveal(&self.tree, row_slot, scope, key, highlight)
        {
            self.materialize_row_in_place(row_slot);
            record_revealed_row(entry, ord);
            true
        } else {
            false
        }
    }

    /// Materializes any deferred row containing `key` or `highlight` so `Tx::scroll_into_view`,
    /// `Tx::scroll_key_to`, and highlight reveals always measure exact target & highlight geometry.
    #[doc(hidden)] pub fn materialize_deferred_for_reveal(
        &mut self, scope: Option<&str>, key: &str, highlight: Option<&str>,
    ) {
        if self.commit.eager_scroll_cull.is_empty() || !self.commit.layout.supports_subtree_layout() {
            return;
        }
        let mut entries = std::mem::take(&mut self.commit.eager_scroll_cull.viewports);
        let mut any_materialized = false;
        let epoch_before = self.text.text_epoch();

        for entry in &mut entries {
            if !entry.has_deferred { continue; }
            let Some(list_idx) = self.tree.slot_of_id(entry.list_id).filter(|&i| self.tree.is_present(i)) else {
                continue;
            };
            if entry.has_fresh_rows_tree(&self.tree, list_idx) {
                let rows = Rc::clone(&entry.cache.rows);
                for (ord, r) in rows.iter().enumerate() {
                    any_materialized |= self.maybe_materialize_reveal_row(
                        entry, ord, r.row_slot as usize, scope, key, highlight,
                    );
                }
            } else {
                let mut child_opt = self.tree.first_present_child(list_idx);
                let mut ord = 0usize;
                while let Some(cur) = child_opt {
                    child_opt = next_present_sibling(&self.tree, cur);
                    any_materialized |= self.maybe_materialize_reveal_row(
                        entry, ord, cur, scope, key, highlight,
                    );
                    ord += 1;
                }
            }
        }

        self.commit.eager_scroll_cull.viewports = entries;
        if any_materialized { self.finish_text_after_cull_change(true, epoch_before); }
    }

    /// Checks all active culled eager scroll viewports against their current scroll offset and
    /// viewport height. Whenever scroll moved near or past the materialized window edge, lays out
    /// and shapes newly-entering rows in place BEFORE paint (zero blank frames!) and releases
    /// `NodeText::layout`s on rows past [`RELEASE_VIEWPORTS`] while parking their Stage-1 shapes.
    #[inline]
    #[doc(hidden)] pub fn materialize_eager_scroll_culls(&mut self) -> bool {
        if self.commit.eager_scroll_cull.is_empty() || !self.commit.layout.supports_subtree_layout() {
            return false;
        }
        self.materialize_eager_scroll_culls_cold()
    }

    #[cold]
    #[inline(never)]
    fn materialize_eager_scroll_culls_cold(&mut self) -> bool {
        let budget = if self.uses_wall_clock_budgets() { OVERSCAN_BUDGET } else { Duration::MAX };
        self.materialize_eager_scroll_culls_within(budget, usize::MAX)
    }

    /// Updates active culled eager scroll viewports using `O(log R)` binary-search windowing,
    /// `RELEASE_VIEWPORTS` hysteresis, unconditional mandatory-band materialization, and
    /// progressive outward overscan capped by `budget` (after `>= 2` extra rows) or
    /// `max_extra_overscan_rows`.
    #[doc(hidden)] pub fn materialize_eager_scroll_culls_within(
        &mut self, budget: Duration, max_extra_overscan_rows: usize,
    ) -> bool {
        if self.commit.eager_scroll_cull.is_empty() || !self.commit.layout.supports_subtree_layout() {
            return false;
        }
        let started = (budget != Duration::MAX).then(rune_core::time::now);
        let mut entries = std::mem::take(&mut self.commit.eager_scroll_cull.viewports);
        let (mut any_materialized, mut any_released, mut any_meta_changed) = (false, false, false);
        let epoch_before = self.text.text_epoch();
        let can_park_epoch = self.commit.text_epoch == epoch_before;

        for entry in &mut entries {
            let Some(vp_idx) = self.tree.slot_of_id(entry.vp_id).filter(|&i| self.tree.is_present(i)) else {
                any_meta_changed |= std::mem::take(&mut entry.overscan_incomplete);
                continue;
            };
            let Some(list_idx) = self.tree.slot_of_id(entry.list_id).filter(|&i| self.tree.is_present(i)) else {
                any_meta_changed |= std::mem::take(&mut entry.overscan_incomplete);
                continue;
            };
            let cur_vp_h = self.tree.geom(&self.commit.layout).h(self.tree.node(vp_idx));
            if !cur_vp_h.is_finite() || cur_vp_h <= 0.0 {
                any_meta_changed |= std::mem::take(&mut entry.overscan_incomplete);
                continue;
            }
            let cur_scroll_y = self.scroll.scrolls.get(&entry.vp_id).map_or(0.0, |s| s.offset.max(0.0) as f32);
            let needs_mat = entry.needs_materialize(cur_scroll_y, cur_vp_h);
            if !needs_mat && entry.revealed_rows.is_empty() { continue; }

            let rows: Rc<[RowSpan]> = if entry.has_fresh_rows_tree(&self.tree, list_idx) {
                Rc::clone(&entry.cache.rows)
            } else {
                let (rebuilt, rows_slot_sorted, dense_preorder) = collect_list_rows(&self.tree, list_idx);
                let rc: Rc<[RowSpan]> = Rc::from(rebuilt);
                if rc.len() == entry.cache.rows.len() && !entry.cache.has_nested_virtual {
                    entry.cache.nodes_gen = self.tree.nodes_gen();
                    entry.cache.slot_cap = self.tree.slot_cap();
                    entry.cache.present_count = self.tree.present_count();
                    entry.cache.row_count = rc.len();
                    entry.cache.vp_idx = vp_idx;
                    entry.cache.list_idx = list_idx;
                    entry.cache.list_parent = self.tree.node(list_idx).parent();
                    entry.cache.rows_slot_sorted = rows_slot_sorted;
                    entry.cache.dense_preorder = dense_preorder;
                    entry.cache.rows = Rc::clone(&rc);
                    entry.cache.indices_fresh = true;
                }
                rc
            };

            let row_count = rows.len();
            let raw_y0 = cur_scroll_y - entry.list_top;
            let raw_y1 = raw_y0 + cur_vp_h;
            let ret_pad = cur_vp_h * RELEASE_VIEWPORTS;
            let (ret_start, ret_end) = row_range(
                &rows, &self.tree, self.tree.geom(&self.commit.layout),
                (raw_y0 - ret_pad).max(0.0), (raw_y1 + ret_pad).max(0.0),
            );
            if !needs_mat {
                let band_start = (entry.active_start as usize).min(row_count);
                let band_end = (entry.active_end as usize).min(row_count).max(band_start);
                let park = can_park_epoch && self.text.text_epoch() == epoch_before;
                let prev_rev_len = entry.revealed_rows.len();
                any_released |= self.prune_revealed_rows(
                    entry, &rows, band_start, band_end, ret_start, ret_end, park,
                );
                any_meta_changed |= entry.revealed_rows.len() != prev_rev_len;
                continue;
            }

            let vis_y0 = raw_y0.max(0.0);
            let vis_y1 = raw_y1.max(vis_y0);
            let mand_pad = cur_vp_h * MANDATORY_OVERSCAN_VIEWPORTS;
            let mat_pad = cur_vp_h * OVERSCAN_VIEWPORTS;
            let mat_y0_target = (raw_y0 - mat_pad).max(0.0);
            let mat_y1_target = (raw_y1 + mat_pad).max(0.0);
            let g = self.tree.geom(&self.commit.layout);
            let (mand_start, mand_end) = row_range(
                &rows, &self.tree, g, (raw_y0 - mand_pad).max(0.0), (raw_y1 + mand_pad).max(0.0),
            );
            let (mat_start, mat_end) = row_range(&rows, &self.tree, g, mat_y0_target, mat_y1_target);

            // Clamp the previous active band to `entry.mat_y0..entry.mat_y1` so any overscan rows
            // previously trimmed at idle rest outside the contiguous band are never treated as live.
            let old_start = (entry.active_start as usize).min(row_count);
            let old_end = (entry.active_end as usize).min(row_count).max(old_start);
            let (prev_mat_start, prev_mat_end) = row_range(&rows, &self.tree, g, entry.mat_y0, entry.mat_y1);
            let valid_start = old_start.max(prev_mat_start);
            let valid_end = old_end.min(prev_mat_end).max(valid_start);

            let kept_start = valid_start.max(ret_start);
            let kept_end = valid_end.min(ret_end);
            let can_keep = kept_start < kept_end && kept_start <= mand_end && mand_start <= kept_end;
            let park = can_park_epoch && self.text.text_epoch() == epoch_before;

            let (mut band_start, mut band_end) = if can_keep {
                for (k, r) in rows.iter().enumerate().take(kept_start).skip(old_start) {
                    if !entry.is_pinned(k as u32) {
                        any_released |= self.release_row_in_place(r.row_slot as usize, park);
                    }
                }
                for (k, r) in rows.iter().enumerate().take(old_end).skip(kept_end) {
                    if !entry.is_pinned(k as u32) {
                        any_released |= self.release_row_in_place(r.row_slot as usize, park);
                    }
                }
                (kept_start.min(mand_start), kept_end.max(mand_end))
            } else {
                for (k, r) in rows.iter().enumerate().take(old_end).skip(old_start) {
                    if !entry.is_pinned(k as u32) && !(k >= mand_start && k < mand_end) {
                        any_released |= self.release_row_in_place(r.row_slot as usize, park);
                    }
                }
                (mand_start, mand_end)
            };

            // Materialize the mandatory band unconditionally so zero blank visible rows appear.
            for r in &rows[mand_start..mand_end] {
                any_materialized |= self.ensure_row_materialized(r.row_slot as usize);
            }

            // Expand outward toward `mat_start..mat_end` while budget allows, always picking the
            // unmaterialized edge closest to `[vis_y0, vis_y1]`.
            let target_start = band_start.min(mat_start);
            let target_end = band_end.max(mat_end);
            let mut extra_rows = 0usize;
            while (band_start > target_start || band_end < target_end)
                && extra_rows < max_extra_overscan_rows
            {
                let pick_top = match (band_start > target_start, band_end < target_end) {
                    (true, false) => true,
                    (false, true) => false,
                    (true, true) => {
                        let g = self.tree.geom(&self.commit.layout);
                        let tl = g.local_tree(&self.tree, rows[band_start - 1].row_slot as usize);
                        let bl = g.local_tree(&self.tree, rows[band_end].row_slot as usize);
                        (vis_y0 - (tl.y + tl.h)).max(0.0) <= (bl.y - vis_y1).max(0.0)
                    }
                    (false, false) => break,
                };
                let r = if pick_top {
                    band_start -= 1;
                    rows[band_start]
                } else {
                    let r = rows[band_end];
                    band_end += 1;
                    r
                };
                if self.ensure_row_materialized(r.row_slot as usize) {
                    any_materialized = true;
                    extra_rows += 1;
                    if extra_rows >= MIN_EXTRA_OVERSCAN_ROWS
                        && started.is_some_and(|t| t.elapsed() >= budget)
                    {
                        break;
                    }
                }
            }

            let (new_y0, new_y1) = if band_start < band_end {
                let g = self.tree.geom(&self.commit.layout);
                let y0 = if band_start == 0 {
                    0.0
                } else {
                    g.local_tree(&self.tree, rows[band_start].row_slot as usize).y
                };
                let y1 = if band_end >= row_count {
                    entry.content_h
                } else {
                    let ll = g.local_tree(&self.tree, rows[band_end - 1].row_slot as usize);
                    ll.y + ll.h
                };
                (y0, y1)
            } else {
                (mat_y0_target, mat_y1_target)
            };

            if !entry.revealed_rows.is_empty() {
                let park_revealed = can_park_epoch && self.text.text_epoch() == epoch_before;
                let prev_rev_len = entry.revealed_rows.len();
                any_released |= self.prune_revealed_rows(
                    entry, &rows, band_start, band_end, ret_start, ret_end, park_revealed,
                );
                any_meta_changed |= entry.revealed_rows.len() != prev_rev_len;
            }

            let next_has_deferred =
                has_unpinned_outside(row_count, band_start, band_end, &entry.pinned_children);
            let next_incomplete =
                next_has_deferred && (band_start > mat_start || band_end < mat_end);
            any_meta_changed |= entry.viewport_h.to_bits() != cur_vp_h.to_bits()
                || entry.scroll_y.to_bits() != cur_scroll_y.to_bits()
                || entry.mat_y0.to_bits() != new_y0.to_bits()
                || entry.mat_y1.to_bits() != new_y1.to_bits()
                || entry.active_start != band_start as u32
                || entry.active_end != band_end as u32
                || entry.has_deferred != next_has_deferred
                || entry.overscan_incomplete != next_incomplete;
            entry.viewport_h = cur_vp_h;
            entry.scroll_y = cur_scroll_y;
            entry.mat_y0 = new_y0;
            entry.mat_y1 = new_y1;
            entry.active_start = band_start as u32;
            entry.active_end = band_end as u32;
            entry.has_deferred = next_has_deferred;
            entry.overscan_incomplete = next_incomplete;
        }

        self.commit.eager_scroll_cull.viewports = entries;
        if any_meta_changed { self.commit.eager_scroll_cull.bump_mutation_gen(); }
        if any_materialized || any_released {
            self.finish_text_after_cull_change(any_materialized, epoch_before);
        }
        any_materialized
    }

    /// Forces every deferred offscreen row across all culled eager scroll viewports to
    /// materialize immediately (used when accessibility activates or document-wide selection runs).
    #[doc(hidden)] pub fn materialize_all_eager_scroll_culls(&mut self) {
        if self.commit.eager_scroll_cull.is_empty() || !self.commit.layout.supports_subtree_layout() {
            return;
        }
        let entries = std::mem::take(&mut self.commit.eager_scroll_cull.viewports);
        self.commit.eager_scroll_cull.bump_mutation_gen();
        let mut any_materialized = false;
        let epoch_before = self.text.text_epoch();

        for entry in entries {
            let Some(list_idx) = self.tree.slot_of_id(entry.list_id).filter(|&i| self.tree.is_present(i)) else {
                continue;
            };
            if entry.has_fresh_rows_tree(&self.tree, list_idx) {
                for r in entry.cache.rows.iter() {
                    any_materialized |= self.ensure_row_materialized(r.row_slot as usize);
                }
            } else {
                let mut child_opt = self.tree.first_present_child(list_idx);
                while let Some(cur) = child_opt {
                    child_opt = next_present_sibling(&self.tree, cur);
                    any_materialized |= self.ensure_row_materialized(cur);
                }
            }
        }

        if any_materialized { self.finish_text_after_cull_change(true, epoch_before); }
    }
}
