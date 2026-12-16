//! In-place row materialization & offscreen text release for culled definite-height scroll lists.

use super::super::*;
use super::{OVERSCAN_VIEWPORTS, subtree_end};
use crate::el::{Flow, Pin};

/// Runs isolated `compute_subtree_layout` on one definite-size row whose interior was deferred,
/// clearing all descendant Taffy caches first so stale font-epoch measurements never survive,
/// then restoring the row's authored style while keeping its outer `(x, y, w, h)` intact.
pub(super) fn solve_single_row_subtree(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    row_start: usize,
    row_end: usize,
) {
    for n in &nodes[row_start..row_end] {
        taffy.clear_slot_cache(n.taffy);
    }
    let row_slot = nodes[row_start].taffy;
    let bl = taffy.box_layout(row_slot);
    let orig_style = taffy.style(row_slot).clone();
    let mut pinned = orig_style.clone();
    pinned.set_size(Size {
        width: length(bl.w),
        height: length(bl.h),
    });
    pinned.set_min_width(LengthPercentageAuto::AUTO);
    pinned.set_max_width(LengthPercentageAuto::AUTO);
    pinned.set_min_height(LengthPercentageAuto::AUTO);
    pinned.set_max_height(LengthPercentageAuto::AUTO);
    taffy.set_style_and_mark_ancestors(row_slot, pinned, std::iter::empty());
    let room = Size {
        width: AvailableSpace::Definite(bl.w),
        height: AvailableSpace::Definite(bl.h),
    };
    text_layout::compute_subtree_layout_with_trailing(
        taffy,
        row_slot,
        room,
        nodes,
        tables,
        text,
        scale,
        &[],
    );
    taffy.restore_style_after_subtree(row_slot, orig_style);
}

fn place_row_descendants(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    row_start: usize,
    row_end: usize,
) {
    for i in (row_start + 1)..row_end {
        let mut l = taffy.box_layout(nodes[i].taffy);
        if let Some(p) = nodes[i]
            .parent()
            .filter(|&p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing)
        {
            l.x = nodes[p].local.w - l.x - l.w;
        }
        if nodes[i].flow() == Flow::Rtl {
            l.inset.swap(0, 2);
        }
        nodes[i].local = MRect::new(l.x, l.y, l.w, l.h);
        let (px, py) = nodes[i]
            .parent()
            .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
        let x = px + l.x;
        let y = py + l.y;
        nodes[i].target = [x, y, x + l.w, y + l.h];
        tables.set_node_inset(&mut nodes[i], l.inset);
        nodes[i].set_deferred_offscreen(false);
    }
}

fn row_matches_reveal(
    nodes: &[Node],
    row_start: usize,
    row_end: usize,
    scope: Option<&str>,
    key: &str,
    highlight: Option<&str>,
) -> bool {
    if let Some(hkey) = highlight {
        let has_key = nodes[row_start..row_end]
            .iter()
            .any(|n| super::super::path::in_scope(&n.path, scope) && n.named(key));
        if !has_key {
            return false;
        }
        return nodes[row_start..row_end].iter().any(|n| {
            super::super::path::in_scope(&n.path, scope)
                && n.text_spec().is_some_and(|spec| {
                    !spec.cold.highlights.is_empty()
                        && !n.is_secure()
                        && spec.cold.highlights.iter().any(|h| {
                            h.key
                                .as_deref()
                                .is_some_and(|hk| crate::flight::selects_under(hkey, &n.path, hk))
                        })
                })
        });
    }
    for n in &nodes[row_start..row_end] {
        if !super::super::path::in_scope(&n.path, scope) {
            continue;
        }
        if n.named(key) {
            return true;
        }
        if let Some(spec) = n.text_spec()
            && !spec.cold.highlights.is_empty()
            && !n.is_secure()
            && spec.cold.highlights.iter().any(|h| {
                h.key
                    .as_deref()
                    .is_some_and(|hk| crate::flight::selects_under(key, &n.path, hk))
            })
        {
            return true;
        }
    }
    false
}

impl RuntimeCore {
    /// Materializes a single deferred row (`row_start..row_end`) in place: clears descendant
    /// Taffy caches, solves its interior subtree, places descendants, shapes text, syncs
    /// `paint.drawn`, lands frames in `Scene`, and invalidates `PaintKeep` epochs so the row
    /// paints cleanly on the current frame and exposes exact bounds to `a11y` immediately.
    fn materialize_row_in_place(&mut self, row_start: usize, row_end: usize) {
        let row_id = self.tree.nodes[row_start].id;
        if self.commit.layout.mounted_node_index(row_id.0) != Some(row_start) {
            return;
        }
        let scale = self.env.scale;
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        super::ensure_row_text_shapes(&mut self.tree.nodes[..present_len], row_start, row_end, scale);
        solve_single_row_subtree(
            &mut self.commit.layout,
            &self.tree.nodes[..present_len],
            &self.tree.tables,
            &mut self.text,
            scale,
            row_start,
            row_end,
        );
        place_row_descendants(
            &self.commit.layout,
            &mut self.tree.nodes[..present_len],
            &mut self.tree.tables,
            row_start,
            row_end,
        );
        let row_target0 = self.tree.nodes[row_start].target;
        let [rx, ry] = if row_start < self.paint.drawn.len()
            && (self.paint.drawn[row_start][2] > 0.0 || self.paint.drawn[row_start][3] > 0.0)
        {
            [
                self.paint.drawn[row_start][0],
                self.paint.drawn[row_start][1],
            ]
        } else {
            let [dx, dy] = scrolled_delta_f64(
                &self.tree.nodes[..present_len],
                &self.scroll.scrolls,
                &self.commit.virtuals,
                row_start,
            );
            [
                (f64::from(row_target0[0]) + dx) as f32,
                (f64::from(row_target0[1]) + dy) as f32,
            ]
        };
        let row_local = self.tree.nodes[row_start].local;
        if row_start < self.paint.drawn.len() {
            self.paint.drawn[row_start] = [rx, ry, row_local.w, row_local.h];
        }
        if self.scene.contains(row_id) {
            self.scene.land_frame(row_id, row_local);
        }
        self.tree.nodes[row_start].epoch = crate::runtime::paint_keep::next_epoch();
        self.paint.record_moved([row_id]);
        for j in (row_start + 1)..row_end {
            let has_inline = {
                let n = &mut self.tree.nodes[j];
                if let Some(has_inline) = n.text_spec().map(text_layout::needs_inline_placement) {
                    let ins = self.tree.tables.node_inset(n);
                    let w = (n.local.w - ins[0] - ins[2]).max(0.0);
                    relayout::lay_out_text(&mut self.text, n, &self.tree.tables, w, scale);
                    has_inline
                } else {
                    false
                }
            };
            if has_inline {
                inline::place_inline_children(
                    &mut self.commit.layout,
                    &mut self.text,
                    &mut self.tree.nodes[..present_len],
                    &mut self.tree.tables,
                    j,
                    scale,
                );
            }
            let n = &mut self.tree.nodes[j];
            n.epoch = crate::runtime::paint_keep::next_epoch();
            let nid = n.id;
            let local = n.local;
            let target = n.target;
            if j < self.paint.drawn.len() {
                let dx = target[0] - row_target0[0];
                let dy = target[1] - row_target0[1];
                self.paint.drawn[j] = [rx + dx, ry + dy, local.w, local.h];
            }
            if self.scene.contains(nid) {
                self.scene.land_frame(nid, local);
            }
            self.paint.record_moved([nid]);
        }
    }

    /// Materializes any deferred row containing `key` or `highlight` so `Tx::scroll_into_view`,
    /// `Tx::scroll_key_to`, and highlight reveals always measure exact target & highlight geometry.
    pub(in crate::runtime) fn materialize_deferred_for_reveal(
        &mut self,
        scope: Option<&str>,
        key: &str,
        highlight: Option<&str>,
    ) {
        if self.commit.eager_scroll_cull.is_empty() || !self.commit.layout.supports_subtree_layout()
        {
            return;
        }
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let entries = std::mem::take(&mut self.commit.eager_scroll_cull.viewports);
        let mut any_materialized = false;
        let epoch_before = self.text.text_epoch();

        for entry in &entries {
            if !entry.has_deferred {
                continue;
            }
            let Some(&list_idx) = self
                .tree
                .node_index
                .get(&entry.list_id)
                .filter(|&&i| i < present_len)
            else {
                continue;
            };
            let list_end = subtree_end(&self.tree.nodes[..present_len], list_idx);
            let mut cur = list_idx + 1;
            while cur < list_end {
                if self.tree.nodes[cur].parent() != Some(list_idx) {
                    break;
                }
                let row_end = subtree_end(&self.tree.nodes[..present_len], cur);
                if self.tree.nodes[(cur + 1)..row_end]
                    .iter()
                    .any(Node::deferred_offscreen)
                    && row_matches_reveal(
                        &self.tree.nodes[..present_len],
                        cur,
                        row_end,
                        scope,
                        key,
                        highlight,
                    )
                {
                    self.materialize_row_in_place(cur, row_end);
                    any_materialized = true;
                }
                cur = row_end;
            }
        }

        self.commit.eager_scroll_cull.viewports = entries;
        if any_materialized {
            self.scene.present();
            self.text.touch_kept_layouts();
            self.text.end_commit();
            if self.text.text_epoch() != epoch_before {
                self.commit.text_epoch = self.text.text_epoch();
                self.commit.dirty = true;
            }
        }
    }

    /// Checks all active culled eager scroll viewports against their current scroll offset and
    /// viewport height. Whenever scroll moved near or past the materialized window edge, lays out
    /// and shapes newly-entering rows in place BEFORE paint (zero blank frames!) and releases
    /// `NodeText::layout`s on rows that scrolled far outside the active window.
    #[inline]
    pub(in crate::runtime) fn materialize_eager_scroll_culls(&mut self) -> bool {
        if self.commit.eager_scroll_cull.is_empty() || !self.commit.layout.supports_subtree_layout()
        {
            return false;
        }
        self.materialize_eager_scroll_culls_cold()
    }

    #[cold]
    #[inline(never)]
    fn materialize_eager_scroll_culls_cold(&mut self) -> bool {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let mut entries = std::mem::take(&mut self.commit.eager_scroll_cull.viewports);
        let mut any_materialized = false;
        let mut any_released = false;
        let epoch_before = self.text.text_epoch();

        for entry in &mut entries {
            let Some(&vp_idx) = self
                .tree
                .node_index
                .get(&entry.vp_id)
                .filter(|&&i| i < present_len)
            else {
                continue;
            };
            let Some(&list_idx) = self
                .tree
                .node_index
                .get(&entry.list_id)
                .filter(|&&i| i < present_len)
            else {
                continue;
            };
            let cur_vp_h = self.tree.nodes[vp_idx].local.h;
            if !cur_vp_h.is_finite() || cur_vp_h <= 0.0 {
                continue;
            }
            let cur_scroll_y = self
                .scroll
                .scrolls
                .get(&entry.vp_id)
                .map_or(0.0, |s| s.offset.max(0.0) as f32);
            if !entry.needs_materialize(cur_scroll_y, cur_vp_h) {
                continue;
            }

            let overscan = cur_vp_h * OVERSCAN_VIEWPORTS;
            let new_y0 = (cur_scroll_y - overscan - entry.list_top).max(0.0);
            let new_y1 = (cur_scroll_y + cur_vp_h + overscan - entry.list_top).max(0.0);
            let list_end = subtree_end(&self.tree.nodes[..present_len], list_idx);

            let mut cur = list_idx + 1;
            let mut row_ord = 0u32;
            let mut any_deferred = false;
            let mut active_start = u32::MAX;
            let mut active_end = 0u32;
            while cur < list_end {
                if self.tree.nodes[cur].parent() != Some(list_idx) {
                    break;
                }
                let row_end = subtree_end(&self.tree.nodes[..present_len], cur);
                let row_y = self.tree.nodes[cur].local.y;
                let row_h = self.tree.nodes[cur].local.h;
                let in_window = (row_y + row_h) >= new_y0 && row_y <= new_y1;
                if in_window {
                    active_start = active_start.min(row_ord);
                    active_end = active_end.max(row_ord + 1);
                }
                let active = in_window || entry.is_pinned(row_ord);
                if active {
                    if self.tree.nodes[(cur + 1)..row_end]
                        .iter()
                        .any(Node::deferred_offscreen)
                    {
                        self.materialize_row_in_place(cur, row_end);
                        any_materialized = true;
                    }
                } else {
                    any_deferred = true;
                    let has_live_desc = self.tree.nodes[(cur + 1)..row_end]
                        .iter()
                        .any(|n| !n.deferred_offscreen() || n.text_layout().is_some());
                    if has_live_desc {
                        for n in &self.tree.nodes[cur..row_end] {
                            self.commit.layout.clear_slot_cache(n.taffy);
                        }
                        for n in &mut self.tree.nodes[(cur + 1)..row_end] {
                            n.set_deferred_offscreen(true);
                            if n.text_layout().is_some() {
                                n.set_text_layout(None);
                                n.set_elided(None);
                                any_released = true;
                            }
                        }
                    }
                }
                cur = row_end;
                row_ord += 1;
            }

            entry.viewport_h = cur_vp_h;
            entry.scroll_y = cur_scroll_y;
            entry.mat_y0 = new_y0;
            entry.mat_y1 = new_y1;
            entry.active_start = active_start.min(row_ord);
            entry.active_end = active_end;
            entry.has_deferred = any_deferred;
        }

        self.commit.eager_scroll_cull.viewports = entries;
        if any_materialized || any_released {
            if any_materialized {
                self.scene.present();
            }
            self.text.touch_kept_layouts();
            self.text.end_commit();
            if self.text.text_epoch() != epoch_before {
                self.commit.text_epoch = self.text.text_epoch();
                self.commit.dirty = true;
            }
        }
        any_materialized
    }

    /// Forces every deferred offscreen row across all culled eager scroll viewports to
    /// materialize immediately (used when accessibility activates or document-wide selection runs).
    pub(in crate::runtime) fn materialize_all_eager_scroll_culls(&mut self) {
        if self.commit.eager_scroll_cull.is_empty() || !self.commit.layout.supports_subtree_layout()
        {
            return;
        }
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let entries = std::mem::take(&mut self.commit.eager_scroll_cull.viewports);
        let mut any_materialized = false;
        let epoch_before = self.text.text_epoch();

        for entry in entries {
            let Some(&list_idx) = self
                .tree
                .node_index
                .get(&entry.list_id)
                .filter(|&&i| i < present_len)
            else {
                continue;
            };
            let list_end = subtree_end(&self.tree.nodes[..present_len], list_idx);
            let mut cur = list_idx + 1;
            while cur < list_end {
                if self.tree.nodes[cur].parent() != Some(list_idx) {
                    break;
                }
                let row_end = subtree_end(&self.tree.nodes[..present_len], cur);
                if self.tree.nodes[(cur + 1)..row_end]
                    .iter()
                    .any(Node::deferred_offscreen)
                {
                    self.materialize_row_in_place(cur, row_end);
                    any_materialized = true;
                }
                cur = row_end;
            }
        }

        if any_materialized {
            self.scene.present();
            self.text.touch_kept_layouts();
            self.text.end_commit();
            if self.text.text_epoch() != epoch_before {
                self.commit.text_epoch = self.text.text_epoch();
                self.commit.dirty = true;
            }
        }
    }
}
