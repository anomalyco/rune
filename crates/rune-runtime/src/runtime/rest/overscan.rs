//! Idle-rest release of off-screen overscan `TextLayout`s and Taffy slot caches for culled
//! vertical scroll lists (`EagerCullViewport`).

use super::*;

impl RuntimeCore {
    /// Defers unseen, non-pinned overscan rows in active `EagerCullViewport`s at `Rest::Idle`,
    /// dropping their `TextLayout`s and Taffy slot caches while tightening `[mat_y0, mat_y1]` to the
    /// visible band so any subsequent scroll re-materializes them in place before paint with zero
    /// blank text flash.
    #[doc(hidden)] pub fn defer_idle_eager_scroll_overscan(&mut self) {
        if self.commit.eager_scroll_cull.is_empty()
            || !self.commit.layout.supports_subtree_layout()
            || !self.tree.built
            || self.paint.seen().len() != self.tree.nodes.len()
        {
            return;
        }
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let seen = self.paint.seen();
        let node_index = &self.tree.node_index;
        let nodes = &mut self.tree.nodes;
        let local_overrides = &self.tree.local_overrides;
        let exiting_boxes = &self.tree.exiting_boxes;
        let hidden_boxes = &self.tree.hidden_boxes;
        let root_origins = &self.tree.root_origins;
        let scrolls = &self.scroll.scrolls;
        let layout = &mut self.commit.layout;
        for entry in self.commit.eager_scroll_cull.viewports_mut() {
            let (Some(&vp_idx), Some(&list_idx)) = (
                node_index.get(&entry.vp_id),
                node_index.get(&entry.list_id),
            ) else {
                continue;
            };
            if vp_idx >= present_len || list_idx >= present_len {
                continue;
            }
            let vp_h = types::NodeGeom::curr(layout, local_overrides, exiting_boxes, hidden_boxes, root_origins).h(&nodes[vp_idx]);
            if !vp_h.is_finite() || vp_h <= 0.0 {
                continue;
            }
            let scroll_y = scrolls
                .get(&entry.vp_id)
                .map_or(0.0, |st| st.offset.max(0.0) as f32);
            let vis_y0 = (scroll_y - entry.list_top).max(0.0);
            let vis_y1 = (scroll_y + vp_h - entry.list_top).min(entry.content_h);
            if vis_y0 <= entry.mat_y0
                && vis_y1 >= entry.mat_y1
                && entry.revealed_rows.is_empty()
            {
                entry.overscan_incomplete = false;
                continue;
            }
            let mut list_end = list_idx + 1;
            while list_end < present_len
                && nodes[list_end]
                    .parent()
                    .is_some_and(|p| p >= list_idx)
            {
                list_end += 1;
            }
            let (mut cur, mut row_ord, mut any_deferred) = (list_idx + 1, 0u32, entry.has_deferred);
            let (mut active_start, mut active_end) = (u32::MAX, 0u32);
            while cur < list_end && nodes[cur].parent() == Some(list_idx) {
                let mut row_end = cur + 1;
                while row_end < list_end
                    && nodes[row_end].parent().is_some_and(|p| p >= cur)
                {
                    row_end += 1;
                }
                let r_cur = types::NodeGeom::curr(layout, local_overrides, exiting_boxes, hidden_boxes, root_origins).local(nodes, cur);
                let (ry, rh) = (r_cur.y, r_cur.h);
                let in_vis = (ry + rh) >= vis_y0 && ry <= vis_y1;
                let seen_any = (cur..row_end).any(|i| seen.get(i).copied().unwrap_or(false));
                if !in_vis && !seen_any && !entry.is_pinned(row_ord) {
                    any_deferred = true;
                    if nodes[(cur + 1)..row_end]
                        .iter()
                        .any(|n| !n.deferred_offscreen() || n.text_layout().is_some())
                    {
                        for n in &nodes[cur..row_end] {
                            layout.clear_slot_cache(n.taffy);
                        }
                        for n in &mut nodes[(cur + 1)..row_end] {
                            n.set_deferred_offscreen(true);
                            if n.text_layout().is_some() {
                                n.set_text_layout(None);
                                n.set_elided(None);
                            }
                        }
                    }
                } else if in_vis || seen_any {
                    active_start = active_start.min(row_ord);
                    active_end = active_end.max(row_ord + 1);
                }
                cur = row_end;
                row_ord += 1;
            }
            entry.revealed_rows.clear();
            entry.overscan_incomplete = false;
            if any_deferred {
                entry.mat_y0 = vis_y0;
                entry.mat_y1 = vis_y1;
                entry.active_start = active_start.min(row_ord);
                entry.active_end = active_end;
                entry.scroll_y = scroll_y;
                entry.viewport_h = vp_h;
                entry.has_deferred = true;
            }
        }
    }
}
