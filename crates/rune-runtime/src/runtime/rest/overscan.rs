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
            || self.paint.seen().len() != self.tree.slot_cap()
        {
            return;
        }
        let seen = self.paint.seen();
        let tree = &mut self.tree;
        let scrolls = &self.scroll.scrolls;
        let layout = &mut self.commit.layout;
        let mut any_changed = false;
        let mut deferred_implicit: Vec<NodeId> = Vec::new();
        for entry in self.commit.eager_scroll_cull.viewports_mut() {
            let (Some(vp_idx), Some(list_idx)) = (
                tree.slot_of_id(entry.vp_id),
                tree.slot_of_id(entry.list_id),
            ) else {
                continue;
            };
            if !tree.is_present(vp_idx) || !tree.is_present(list_idx) {
                continue;
            }
            let vp_h = tree.geom(layout).h(tree.node(vp_idx));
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
            let (mut row_ord, mut any_deferred) = (0u32, entry.has_deferred);
            let (mut active_start, mut active_end) = (u32::MAX, 0u32);
            let mut row_opt = tree.children(list_idx).find(|&c| tree.is_present(c));
            while let Some(cur) = row_opt {
                row_opt = std::iter::successors(tree.next_sibling(cur), |&s| tree.next_sibling(s))
                    .find(|&s| tree.is_present(s));
                let n_cur = tree.node(cur);
                let r_cur = tree.geom(layout).local_with_parent(n_cur, n_cur.parent().and_then(|p| tree.get_node(p)));
                let (ry, rh) = (r_cur.y, r_cur.h);
                let in_vis = (ry + rh) >= vis_y0 && ry <= vis_y1;
                let seen_any = tree
                    .walk_preorder(cur)
                    .filter(|&i| tree.is_present(i))
                    .any(|i| seen.get(i).copied().unwrap_or(false));
                if !in_vis && !seen_any && !entry.is_pinned(row_ord) {
                    any_deferred = true;
                    if tree
                        .walk_preorder(cur)
                        .skip(1)
                        .filter(|&i| tree.is_present(i))
                        .any(|i| {
                            let n = tree.node(i);
                            !n.deferred_offscreen() || n.text_layout().is_some()
                        })
                    {
                        for i in tree.walk_preorder(cur).filter(|&i| tree.is_present(i)) {
                            layout.clear_slot_cache(tree.node(i).taffy);
                        }
                        let mut d_opt =
                            crate::runtime::input::next_preorder_descendant(tree, cur, true, cur);
                        while let Some(d) = d_opt {
                            d_opt = crate::runtime::input::next_preorder_descendant(
                                tree, cur, true, d,
                            );
                            let n = tree.node_mut(d);
                            if !n.deferred_offscreen() {
                                n.set_deferred_offscreen(true);
                                if n.is_implicit_static() {
                                    deferred_implicit.push(n.id);
                                }
                                any_changed = true;
                            }
                            if n.text_layout().is_some() {
                                n.set_text_layout(None);
                                n.set_elided(None);
                                any_changed = true;
                            }
                        }
                    }
                } else if in_vis || seen_any {
                    active_start = active_start.min(row_ord);
                    active_end = active_end.max(row_ord + 1);
                }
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
        if !deferred_implicit.is_empty() {
            crate::runtime::hooks::paint::record_moved_slice(&mut self.paint, &deferred_implicit);
            crate::runtime::hooks::paint::record_origin_moved_slice(&mut self.paint, &deferred_implicit);
        }
        if any_changed {
            self.commit.eager_scroll_cull.release_gen =
                self.commit.eager_scroll_cull.release_gen.wrapping_add(1);
            self.paint.dirty_epochs_clean = false;
        }
    }
}
