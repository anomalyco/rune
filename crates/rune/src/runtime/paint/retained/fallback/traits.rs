//! Single-pass subtree trait detection and external anchored-overlay checks for
//! [`crate::El::retained_layer`].

use crate::present::LayerTraits;
use crate::runtime::RuntimeCore;
use crate::runtime::paint::retained::RetainedOpenArgs;
use crate::runtime::paint::retained::virtual_window::{
    has_blocking_viewport_root_observer, has_non_visible_rows_observer,
};

impl RuntimeCore {
    /// Scans the subtree rooted at `root_idx` in a single pass for static/runtime Phase 1
    /// exclusion traits and pose-only-blocking descendants (observers, focused text inputs/carets,
    /// and external anchored overlays/popovers targeting a node inside this subtree).
    pub(in crate::runtime::paint::retained) fn detect_subtree_traits(
        &self,
        root_idx: usize,
        args: RetainedOpenArgs,
    ) -> (LayerTraits, bool) {
        let mut traits = LayerTraits::SUPPORTED_2D;
        let mut pose_blocked = self.has_anchored_overlay_in_subtree(root_idx);
        if args.blur > 0.0 {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
        }
        if args.has_rounded_clip || args.fade != [0.0; 4] {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
        }
        if args.is_turned {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
        }
        if args.in_cache || args.lifted {
            traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
        }
        let allowed_vlist_idx = match self.eligible_virtual_list_for_viewport(root_idx) {
            Ok(Some((idx, _))) => Some(idx),
            Ok(None) => None,
            Err(()) => {
                pose_blocked = true;
                None
            }
        };
        let root_scroll_axes = self.tree.nodes[root_idx]
            .scroll
            .map(|_| self.tree.nodes[root_idx].scroll_axes);
        let mut seen_vlists = 0usize;
        let app_ime = self.edit.app_ime_composing();
        let n_nodes = self.tree.nodes.len();
        for j in root_idx..n_nodes {
            if j > root_idx && !self.is_descendant_of(j, root_idx) {
                break;
            }
            let node = &self.tree.nodes[j];
            if node.vis.has_surface() {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
            }
            if node.vis.slant != 0.0 || crate::runtime::has_presented_3d(&self.scene, node) {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
            }
            let root_non_rect_clip = j == root_idx
                && (node.vis.clip_radius.is_some()
                    || node.vis.clip_corners.is_some()
                    || node.vis.clip.is_some_and(|f| f != [0.0; 4])
                    || self
                        .scene
                        .presented(node.id)
                        .is_some_and(|p| !p.mask.is_none() && p.mask.feather.0 != [0.0; 4]));
            let same_scroll_axis = node.scroll.is_some()
                && match root_scroll_axes {
                    Some(axes) => {
                        (axes.x() && node.scroll_axes.x()) || (axes.y() && node.scroll_axes.y())
                    }
                    None => true,
                };
            // Allow orthogonal content-local scroll-edge fades on inner scrollers (e.g. horizontal
            // `.scroll_x().scroll_edge_fade(...)` Markdown code blocks and tables inside a vertical
            // retained layer): their horizontal fade edges translate cleanly with vertical `PoseOnly`.
            let blocking_scroll_fade = node.scroll_edges.fade != 0.0
                && (j == root_idx || node.scroll.is_none() || same_scroll_axis);
            if root_non_rect_clip || !node.vis.cutouts.is_empty() || blocking_scroll_fade {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
            }
            if (j > root_idx && node.vis_flags.raise()) || (j == root_idx && node.vis_flags.cache())
            {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
            }
            if node.virtual_list() {
                seen_vlists += 1;
                if j == root_idx || allowed_vlist_idx != Some(j) || seen_vlists > 1 {
                    pose_blocked = true;
                }
            }
            if node.virtual_items() || node.vis_flags.cache() {
                pose_blocked = true;
            }
            if allowed_vlist_idx.is_some()
                && j > root_idx
                && (same_scroll_axis || self.is_exiting(node.id))
            {
                pose_blocked = true;
            }
            if node.ime_cursor() && app_ime {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_composing_ime());
            }
            if node.ime_cursor() && self.kbd.focus.is(&node.path) {
                pose_blocked = true;
            }
            if j == root_idx
                && let Some(sc) = node.scroll
                && self.scroll.scrolls.get(&node.id).is_none_or(|st| {
                    st.laid().is_some()
                        || (sc.stick_bottom
                            && (st.pinned()
                                || st.slack.height() != 0.0
                                || st.slack.moving()
                                || st.offset >= st.max - crate::runtime::scroll::bottom::AT_BOTTOM))
                })
            {
                pose_blocked = true;
            }
            if let Some(h) = node.handlers.get() {
                let obs_blocks = if j == root_idx && node.scroll.is_some() {
                    has_blocking_viewport_root_observer(h)
                } else if j > root_idx && node.scroll.is_some() && !same_scroll_axis {
                    // An orthogonal-axis inner scroller (e.g. horizontal `.scroll_x()` code block
                    // or Markdown table with an overlay horizontal scrollbar) never changes its
                    // own scroll offset during outer vertical `PoseOnly` scrolling; still reject
                    // geometry/visibility/caret observers that depend on outer scroll position.
                    h.on_intersection.is_some()
                        || h.on_visible.is_some()
                        || h.on_drawn_layout.is_some()
                        || h.drawn_rect
                            .as_ref()
                            .is_some_and(|l| l.source.has_active_subscribers())
                        || h.reveal_caret.is_some()
                        || h.on_visible_rows.is_some()
                        || h.on_fully_visible_rows.is_some()
                        || h.on_visible_rows_detail.is_some()
                } else {
                    has_non_visible_rows_observer(h)
                        || (allowed_vlist_idx != Some(j) && h.on_visible_rows.is_some())
                };
                if obs_blocks {
                    pose_blocked = true;
                }
            }
            if let Some(vc) = node.vis.cold.get() {
                if vc.backdrop_blur > 0.0 {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                if vc.effect.is_some() || vc.web_image.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
                }
                if vc.affine.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_projective_3d());
                }
                if vc.mask.is_some() || vc.shader.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
                }
            }
            if let Some(c) = node.cold.get() {
                if c.native_view.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
                }
                if c.material.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                if j > root_idx && c.scroll_chrome.is_some() {
                    pose_blocked = true;
                }
                if (j > root_idx && (c.above.is_some() || c.retained_layer.is_some()))
                    || node.is_portal_surface()
                {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
                }
                if c.sticky.is_some() {
                    if !self.is_phase_a_sticky_top_candidate(root_idx, j) {
                        traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
                    } else if !node.hidden() {
                        let phase_ok = self.scroll.scrolls.get(&self.tree.nodes[root_idx].id).is_some_and(|st| {
                            let scale = if self.env.scale.is_finite() && self.env.scale > 0.0 {
                                self.env.scale
                            } else {
                                1.0
                            };
                            let exact_f64 = st.offset + f64::from(st.slack.height());
                            let (preview_drawn_y, _) =
                                st.drawn.draw(exact_f64, st.offset, st.pinned(), scale);
                            matches!(
                                self.sticky_top_phase_for_node(
                                    root_idx,
                                    j,
                                    st.offset,
                                    Some(preview_drawn_y),
                                ),
                                Ok(
                                    crate::runtime::scroll::sticky::StickyTopPhase::Unstuck { .. }
                                        | crate::runtime::scroll::sticky::StickyTopPhase::Pushed { .. }
                                )
                            )
                        });
                        if !phase_ok {
                            pose_blocked = true;
                        }
                    }
                }
                if let Some(inp) = c.input.as_deref() {
                    if inp.edit.preedit().is_some() {
                        traits = traits.union(LayerTraits::SUPPORTED_2D.with_composing_ime());
                    }
                    if inp.edit.focused {
                        pose_blocked = true;
                    }
                }
            }
        }
        if allowed_vlist_idx.is_some() && seen_vlists != 1 {
            pose_blocked = true;
        }
        (traits, pose_blocked)
    }

    /// Returns `true` when any external `El::above` / `El::anchored` overlay or backdrop tracked
    /// in `last_anchor_targets` depends on an anchor target or boundary inside `root_idx`'s subtree.
    fn has_anchored_overlay_in_subtree(&self, root_idx: usize) -> bool {
        if self.paint.last_anchor_targets.is_empty() && !self.tree.has_above {
            return false;
        }
        let nodes = &self.tree.nodes;
        let key_index = self.tree.key_index_for(nodes, self.commit.commit_gen());
        let exiting = |idx: usize| self.subtree_exiting(idx);
        let in_subtree = |idx: usize| idx == root_idx || self.is_descendant_of(idx, root_idx);
        let overlay_hits = |ov: usize| -> bool {
            let Some(a) = nodes[ov].above.as_ref() else {
                return false;
            };
            if !a.backdrop
                && let Some(j) =
                    crate::runtime::anchor::anchor_index_live_in(nodes, key_index, ov, a, &exiting)
                && in_subtree(j)
            {
                return true;
            }
            if nodes[ov].above_boundary.is_some()
                && let Some(b) =
                    crate::runtime::anchor::boundary_index_live(nodes, key_index, ov, &exiting)
                && in_subtree(b)
            {
                return true;
            }
            false
        };
        for id in self.paint.last_anchor_targets.keys() {
            if let Some(&ov) = self.tree.node_index.get(id)
                && overlay_hits(ov)
            {
                return true;
            }
        }
        if let Some(indices) = self.tree.fresh_input_indices() {
            for &ov in &indices.above_overlays {
                if overlay_hits(ov) {
                    return true;
                }
            }
        }
        false
    }
}
