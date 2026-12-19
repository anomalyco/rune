//! Single-pass subtree trait detection and external anchored-overlay checks for
//! [`crate::El::retained_layer`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::NodeId;

use crate::present::LayerTraits;
use crate::runtime::RuntimeCore;
use crate::runtime::paint::retained::{RetainedOpenArgs, stick_bottom_blocks_pose};
use crate::runtime::paint::retained::virtual_window::{
    has_blocking_viewport_root_observer, has_non_visible_rows_observer,
};

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static DETECT_SUBTREE_TRAITS_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn detect_subtree_traits_calls() -> u64 {
    DETECT_SUBTREE_TRAITS_CALLS.with(std::cell::Cell::get)
}

/// Returns `true` when `rt.tree.nodes[j]` carries a `.scroll_edge_fade` / `.scroll_fade` that
/// cannot be translated or composited on the retained `PoseOnly` fast path: uncertified root
/// fades, non-scroll nodes, progressive-blur fades, fades inside a non-scroll retained layer, and
/// actively scrolling same-axis inner scrollers. Stationary blur-free inner scrollers (orthogonal
/// or same-axis) keep constant content-local fade edges during outer `PoseOnly` scrolling because
/// wheel/touch targeting them fails with `ScrollChainHandoff`.
#[inline]
pub(super) fn has_blocking_scroll_fade(
    rt: &RuntimeCore,
    root_idx: usize,
    j: usize,
    root_scroll_axes: Option<crate::el::ScrollAxes>,
    active_inner_scroller: bool,
) -> bool {
    let node = &rt.tree.nodes[j];
    if node.scroll_edges.fade == 0.0 {
        return false;
    }
    if j == root_idx {
        return !crate::runtime::paint::retained::scroll_fade::is_certifiable_root_scroll_fade(
            node,
        );
    }
    if node.scroll.is_none() || node.scroll_edges.fade_style.has_blur() {
        return true;
    }
    match root_scroll_axes {
        Some(axes) => {
            active_inner_scroller
                && ((axes.x() && node.scroll_axes.x()) || (axes.y() && node.scroll_axes.y()))
        }
        None => true,
    }
}

pub(in crate::runtime::paint::retained) const MEMO_FLAG_HAS_INNER_SCROLL_FADE: u8 = 1 << 0;
pub(in crate::runtime::paint::retained) const MEMO_FLAG_HAS_LIVE_3D: u8 = 1 << 1;
pub(in crate::runtime::paint::retained) const MEMO_FLAG_UNSCANNED: u8 = 1 << 2;

/// Scans `root_idx`'s subtree for features whose `detect_subtree_traits` outcome can change
/// without bumping `nodes_gen` or `close_ineligible_memo_env`:
/// - `MEMO_FLAG_HAS_INNER_SCROLL_FADE`: a blur-free same-axis descendant scrollport with
///   `scroll_edges.fade != 0.0` (flips from allowed to `NonRectangularClip` once active).
/// - `MEMO_FLAG_HAS_LIVE_3D`: any node with a `Property::RotateX` / `Property::RotateY` live
///   binding, an active/delayed `P_ROTATE_X` / `P_ROTATE_Y` track, or `has_presented_3d`.
pub(in crate::runtime::paint::retained) fn scan_close_ineligible_memo_flags(
    rt: &RuntimeCore,
    root_idx: usize,
) -> u8 {
    let n_nodes = rt.tree.nodes.len();
    let Some(root) = rt.tree.nodes.get(root_idx) else {
        return 0;
    };
    let root_scroll_axes = root.scroll.map(|_| root.scroll_axes);
    let store = rt.scene.store();
    let active_scene = store.active_len() > 0;
    let mut flags = 0u8;
    for j in root_idx..n_nodes {
        let node = &rt.tree.nodes[j];
        if j > root_idx && node.parent().is_none_or(|p| p < root_idx) {
            break;
        }
        if (flags & MEMO_FLAG_HAS_INNER_SCROLL_FADE) == 0
            && j > root_idx
            && node.scroll.is_some()
            && node.scroll_edges.fade != 0.0
            && !node.scroll_edges.fade_style.has_blur()
            && let Some(axes) = root_scroll_axes
            && ((axes.x() && node.scroll_axes.x()) || (axes.y() && node.scroll_axes.y()))
        {
            flags |= MEMO_FLAG_HAS_INNER_SCROLL_FADE;
        }
        if (flags & MEMO_FLAG_HAS_LIVE_3D) == 0 {
            let has_live_3d = node.cold.get().is_some_and(|c| {
                c.live.iter().any(|b| {
                    matches!(
                        b.property,
                        crate::live::Property::RotateX | crate::live::Property::RotateY
                    )
                })
            });
            let has_anim_3d = active_scene
                && (store.is_animating(node.id, crate::runtime::motion::props::P_ROTATE_X)
                    || store.is_animating(node.id, crate::runtime::motion::props::P_ROTATE_Y));
            if has_live_3d || has_anim_3d || crate::runtime::has_presented_3d(&rt.scene, node) {
                flags |= MEMO_FLAG_HAS_LIVE_3D;
            }
        }
        if flags == (MEMO_FLAG_HAS_INNER_SCROLL_FADE | MEMO_FLAG_HAS_LIVE_3D) {
            break;
        }
    }
    flags
}

/// Populates `CloseIneligibleMemo::flags` for `id` by scanning `node_index`'s subtree.
#[inline]
pub(in crate::runtime::paint::retained) fn set_close_ineligible_memo_flags(
    rt: &mut RuntimeCore,
    id: crate::present::RetainedLayerId,
    node_index: usize,
) {
    let flags = scan_close_ineligible_memo_flags(rt, node_index);
    for slot in &mut rt.paint.keep.or_insert().retained.close_ineligible {
        if let Some(m) = slot
            && m.id == id
        {
            m.flags = flags;
        }
    }
}

/// Returns cached `CloseIneligibleMemo::flags` for `id`, scanning `node_index` once if the slot is
/// still marked `MEMO_FLAG_UNSCANNED` (e.g. after a `nodes_gen` digest refresh or a direct
/// `record_close_ineligible_memo` call).
#[inline]
pub(in crate::runtime::paint::retained) fn ensure_close_ineligible_memo_flags(
    rt: &mut RuntimeCore,
    id: crate::present::RetainedLayerId,
    node_index: usize,
) -> u8 {
    let cur = rt
        .paint
        .keep
        .get()
        .and_then(|k| k.retained.close_ineligible.iter().flatten().find(|m| m.id == id))
        .map_or(MEMO_FLAG_UNSCANNED, |m| m.flags);
    if (cur & MEMO_FLAG_UNSCANNED) == 0 {
        return cur;
    }
    let flags = scan_close_ineligible_memo_flags(rt, node_index);
    for slot in &mut rt.paint.keep.or_insert().retained.close_ineligible {
        if let Some(m) = slot
            && m.id == id
        {
            m.flags = flags;
        }
    }
    flags
}

/// Returns `true` when a stationary, non-baked, non-duplicate scrollport's open-time `args`,
/// `spec`, presenter state, root mask feather, and cached `memo_flags` carry no unsupported trait
/// that could override a cached `close_ineligible_memo` fallback without bumping `nodes_gen` or
/// `close_ineligible_memo_env`.
#[inline]
pub(in crate::runtime::paint::retained) fn can_skip_traits_for_close_memo(
    rt: &RuntimeCore,
    vp_id: NodeId,
    spec: &crate::present::RetainedLayerSpec,
    args: RetainedOpenArgs,
    memo_flags: u8,
) -> bool {
    if (memo_flags & (MEMO_FLAG_HAS_LIVE_3D | MEMO_FLAG_UNSCANNED)) != 0
        || spec.traits.first_unsupported().is_some()
        || args.blur > 0.0
        || !args.blur.is_finite()
        || args.has_rounded_clip
        || args.fade != [0.0; 4]
        || args.is_turned
        || args.in_cache
        || args.lifted
        || rt.edit.app_ime_composing()
        || rt
            .scene
            .presented(vp_id)
            .is_some_and(|p| !p.mask.is_none() && p.mask.feather.0 != [0.0; 4])
        || !rt.retained_presenter_scroll_idle(spec)
        || rt
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.fallback_pose_for(spec).scroll_delta != rune_motion::Vec2::ZERO)
    {
        return false;
    }
    if (memo_flags & MEMO_FLAG_HAS_INNER_SCROLL_FADE) != 0
        && (rt.pointer.touch_scroll().is_some_and(|t| t.id() != vp_id)
            || rt.scroll.scrolls.keys().any(|&id| id != vp_id && rt.inner_scroller_active(id)))
    {
        return false;
    }
    true
}

impl PaintRetainedFallbackTraitsCoreExt for RuntimeCore {
    /// Scans the subtree rooted at `root_idx` in a single pass for static/runtime Phase 1
    /// exclusion traits and pose-only-blocking descendants (observers, focused text inputs/carets,
    /// and external anchored overlays/popovers targeting a node inside this subtree).
    fn detect_subtree_traits(
        &self,
        root_idx: usize,
        args: RetainedOpenArgs,
    ) -> (LayerTraits, bool) {
        #[cfg(any(test, feature = "test-helpers"))]
        DETECT_SUBTREE_TRAITS_CALLS.with(|c| c.set(c.get().wrapping_add(1)));
        let mut traits = LayerTraits::SUPPORTED_2D;
        let mut pose_blocked = self.has_anchored_overlay_in_subtree(root_idx);
        let mut clamped_sticky_count = 0usize;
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
            let node = &self.tree.nodes[j];
            if j > root_idx && node.parent().is_none_or(|p| p < root_idx) {
                break;
            }
            let active_inner_scroller =
                j > root_idx && node.scroll.is_some() && self.inner_scroller_active(node.id);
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
            let blocking_scroll_fade = has_blocking_scroll_fade(
                self,
                root_idx,
                j,
                root_scroll_axes,
                active_inner_scroller,
            );
            if root_non_rect_clip || !node.vis.cutouts.is_empty() || blocking_scroll_fade {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
            }
            if (j > root_idx && node.vis_flags.raise()) || (j == root_idx && node.vis_flags.cache())
            {
                traits = traits.union(LayerTraits::SUPPORTED_2D.with_sticky_overlap());
            }
            if node.virtual_list() {
                if j > root_idx && self.has_inner_scroll_ancestor(root_idx, j) {
                    // A nested `.virtual_rows` owned by an inner scroller (e.g. a diff/log/tool
                    // card inside a row) stays stationary during outer `PoseOnly` scrolling; fail
                    // closed until its fill, mounted state, entering rows, and growth stack settle.
                    if self.nested_virtual_list_unsettled(j) {
                        pose_blocked = true;
                    }
                } else {
                    seen_vlists += 1;
                    if j == root_idx || allowed_vlist_idx != Some(j) || seen_vlists > 1 {
                        pose_blocked = true;
                    }
                }
            }
            if node.virtual_items() || node.vis_flags.cache() {
                pose_blocked = true;
            }
            if j > root_idx && !node.hidden() && !pose_blocked {
                let has_children =
                    j + 1 < n_nodes && self.tree.nodes[j + 1].parent() == Some(j);
                let presented = self.scene.presented(node.id);
                let paint_own =
                    presented.map_or(1.0, |p| p.opacity) * node.vis.layer_opacity;
                // Only pre-block geometry-independent inner `Kind::Layer` emitters that cannot
                // fold away; geometry-dependent rounded cuts / overlapping fades are decided at
                // close time with bounded capture-window memoization so eligible timelines (e.g.
                // contained nested rounded badges or non-overlapping fades) still arm `PoseOnly`.
                let multi_paint_opacity = paint_own > 0.001
                    && paint_own < 1.0 - 1e-4
                    && has_children
                    && (node.vis.fill.a > 0.0
                        || node.vis.border_width() > 0.0
                        || !node.vis.shadows.is_empty()
                        || self.tree.nodes[j + 1..n_nodes]
                            .iter()
                            .take_while(|c| c.parent().is_some_and(|p| p >= j))
                            .filter(|c| c.parent() == Some(j))
                            .nth(1)
                            .is_some());
                let presented_blur =
                    paint_own > 0.001 && presented.is_some_and(|p| p.blur > 0.0);
                let non_normal_blend =
                    paint_own > 0.001 && !node.vis.blend_mode().is_normal();
                let drop_shadow = paint_own > 0.001
                    && (node.vis.alpha_cast > 0
                        || self
                            .motion
                            .retreating_shadows_of(node.id)
                            .iter()
                            .any(|rs| !rs.shadow.inset && rs.alpha_cast));
                let collapsing_partial = node.collapsing() && !node.clips_both_axes();
                if multi_paint_opacity || presented_blur || non_normal_blend || drop_shadow {
                    pose_blocked = true;
                } else if collapsing_partial {
                    let mut cur = node.parent();
                    while let Some(p) = cur {
                        if p == root_idx {
                            break;
                        }
                        let pn = &self.tree.nodes[p];
                        if pn.vis.clip_radius.is_some() || pn.vis.clip_corners.is_some() {
                            pose_blocked = true;
                            break;
                        }
                        cur = pn.parent();
                    }
                }
            }
            if active_inner_scroller {
                pose_blocked = true;
            }
            if allowed_vlist_idx.is_some() && j > root_idx && self.is_exiting(node.id) {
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
                    st.laid().is_some() || (sc.stick_bottom && stick_bottom_blocks_pose(st))
                })
            {
                pose_blocked = true;
            }
            if let Some(h) = node.handlers.get() {
                let obs_blocks = if j == root_idx && node.scroll.is_some() {
                    has_blocking_viewport_root_observer(h)
                } else if j > root_idx && node.scroll.is_some() {
                    // A stationary inner scroller (orthogonal or same-axis) never changes its own
                    // scroll offset during outer `PoseOnly` scrolling (wheel/touch targeting the
                    // inner scroller fails `armed.root_node != viewport_id` with
                    // `ScrollChainHandoff`); still reject geometry/visibility/caret/row observers
                    // that depend on outer scroll position.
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
                } else if j > root_idx
                    && node.virtual_list()
                    && self.has_inner_scroll_ancestor(root_idx, j)
                {
                    // A stationary nested `.virtual_rows` owned by an inner scroller never changes
                    // its own visible rows during outer `PoseOnly` scrolling; still reject
                    // outer-scroll-dependent geometry/visibility/caret/scroll observers.
                    h.on_intersection.is_some()
                        || h.on_visible.is_some()
                        || h.on_drawn_layout.is_some()
                        || h.drawn_rect
                            .as_ref()
                            .is_some_and(|l| l.source.has_active_subscribers())
                        || h.reveal_caret.is_some()
                        || h.on_scroll_offset.is_some()
                        || h.on_scroll_offset_tx.is_some()
                        || h.on_at_bottom.is_some()
                        || h.on_far_from_bottom.is_some()
                        || h.on_near_top.is_some()
                        || h.on_scroll_snap.is_some()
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
                if vc.mask.is_some() || vc.shader.is_some() || vc.motion_blur.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
                }
            }
            if let Some(c) = node.cold.get() {
                if c.live.iter().any(|b| {
                    matches!(
                        b.property,
                        crate::live::Property::MotionBlur | crate::live::Property::MotionBlurAffine
                    )
                }) {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_non_rectangular_clip());
                }
                if c.native_view.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_external_surface());
                }
                if c.material.is_some() {
                    traits = traits.union(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
                }
                if j > root_idx
                    && !pose_blocked
                    && let Some(driver) = c.rare.get().and_then(|r| r.scroll_chrome.as_ref())
                    && (node.scroll.is_none()
                        || inner_scroll_chrome_animating(self, j)
                        || driver
                            .post_pose_hold_wake_at(self.clock.min(self.now_clock()))
                            .is_some())
                {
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
                        let phase = self.scroll.scrolls.get(&self.tree.nodes[root_idx].id).map(|st| {
                            let scale = if self.env.scale.is_finite() && self.env.scale > 0.0 {
                                self.env.scale
                            } else {
                                1.0
                            };
                            let exact_f64 = st.offset + f64::from(st.slack.height());
                            let (preview_drawn_y, _) =
                                st.drawn.draw(exact_f64, st.offset, st.pinned(), scale);
                            self.sticky_top_phase_for_node(
                                root_idx,
                                j,
                                st.offset,
                                Some(preview_drawn_y),
                            )
                        });
                        match phase {
                            Some(Ok(
                                crate::runtime::scroll::sticky::StickyTopPhase::Unstuck { .. }
                                    | crate::runtime::scroll::sticky::StickyTopPhase::Pushed { .. },
                            )) => {}
                            Some(Ok(
                                crate::runtime::scroll::sticky::StickyTopPhase::Clamped { .. },
                            )) => {
                                clamped_sticky_count += 1;
                                if clamped_sticky_count > crate::present::POSE_MAX_STATIONARY_SPANS
                                    || args.isolate
                                    || self.tree.nodes[root_idx].vis_flags.cache()
                                {
                                    pose_blocked = true;
                                }
                            }
                            _ => pose_blocked = true,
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

    /// Returns the nearest strict ancestor of `node_idx` below `root_idx` that is a scroll
    /// viewport, if any.
    fn inner_scroll_ancestor(
        &self,
        root_idx: usize,
        node_idx: usize,
    ) -> Option<usize> {
        let mut cur = self.tree.nodes[node_idx].parent();
        while let Some(p) = cur {
            if p == root_idx {
                return None;
            }
            if self.tree.nodes[p].scroll.is_some() {
                return Some(p);
            }
            cur = self.tree.nodes[p].parent();
        }
        None
    }

    /// Returns `true` when any strict ancestor of `node_idx` below `root_idx` is a scroll viewport.
    #[inline]
    fn has_inner_scroll_ancestor(&self, root_idx: usize, node_idx: usize) -> bool {
        self.inner_scroll_ancestor(root_idx, node_idx).is_some()
    }

    /// Returns `true` when a nested `.virtual_rows` list at `node_idx` (owned by an inner scroll
    /// viewport) has pending fill, unmounted state, stale extents, unsettled entering rows, or
    /// active growth-stack motion — mirroring `eligible_virtual_list_for_viewport`.
    fn nested_virtual_list_unsettled(&self, node_idx: usize) -> bool {
        let node = &self.tree.nodes[node_idx];
        let list_path = node.path.as_str();
        let Some(v) = self.commit.virtuals.get(list_path) else {
            return true;
        };
        if (self.commit.virtual_fill.is_active()
            && ((!v.indexed && self.virtual_window_changed()) || self.wants_window(list_path, v)))
            || v.has_deferred_overscan_fill()
            || v.has_stale_extents()
            || v.is_restored_pending()
            || v.mounted.is_none()
        {
            return true;
        }
        if !v.entering.is_empty() {
            for key in &v.entering {
                let row_path = crate::runtime::commit::path::node_path(list_path, Some(key), 0);
                let Some(&id) = self.tree.path_ids.get(row_path.as_str()) else {
                    continue;
                };
                if self.scene.phase(id) != Some(rune_motion::Phase::Present)
                    || self
                        .motion
                        .grows
                        .get(&id)
                        .is_some_and(|g| g.moving() || (g.h <= 1e-4 && g.target > 1e-4))
                {
                    return true;
                }
            }
        }
        self.motion.stacks.get(&node.id).is_some_and(|stack| {
            stack.moving
                || stack.growing
                || !stack.closing.is_empty()
                || !stack.pending_heights.is_empty()
                || stack.width_hold != crate::runtime::types::WidthHold::Off
                || stack.handoff.row().is_some()
                || !stack.runs.is_empty()
        })
    }

    /// Returns `true` when an inner scroll viewport `id` has active scroll motion (glide, coast,
    /// wheel ease, touch pan/coast, shrink-end ease, slack motion, or nudge hold).
    fn inner_scroller_active(&self, id: NodeId) -> bool {
        if self.pointer.touch_scroll().is_some_and(|t| t.id() == id) {
            return true;
        }
        self.scroll.scrolls.get(&id).is_some_and(|st| {
            !matches!(
                st.mode,
                crate::runtime::scroll_mode::ScrollMode::Rest(_)
                    | crate::runtime::scroll_mode::ScrollMode::Pinned(_)
            ) || !matches!(st.x.motion, crate::runtime::XMotion::Rest)
                || st.laid().is_some()
                || st.slack.height() != 0.0
                || st.slack.moving()
                || st.nudge.due().is_some()
        })
    }
}

/// Returns `true` when any node inside an inner viewport's sibling `"scroll-bar"` or
/// `"scroll-bar-x"` chrome subtrees currently has an active property animation in `Scene`.
fn inner_scroll_chrome_animating(rt: &RuntimeCore, viewport_idx: usize) -> bool {
    let Some(outer_idx) = rt.tree.nodes.get(viewport_idx).and_then(|n| n.parent()) else {
        return false;
    };
    let n_nodes = rt.tree.nodes.len();
    let store = rt.scene.store();
    let mut s = outer_idx + 1;
    while s < n_nodes && rt.tree.nodes[s].parent().is_some_and(|p| p >= outer_idx) {
        let end = (rt.tree.subtree_end(s) + 1).min(n_nodes);
        if matches!(
            rt.tree.nodes[s].key.as_deref(),
            Some("scroll-bar" | "scroll-bar-x")
        ) {
            for k in s..end {
                if store.is_node_animating(rt.tree.nodes[k].id) {
                    return true;
                }
            }
        }
        s = end;
    }
    false
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedFallbackTraitsCoreExt {
    fn detect_subtree_traits(&self, root_idx: usize, args: RetainedOpenArgs) -> (LayerTraits, bool);
    fn has_anchored_overlay_in_subtree(&self, root_idx: usize) -> bool;
    fn inner_scroll_ancestor(&self, root_idx: usize, node_idx: usize) -> Option<usize>;
    fn has_inner_scroll_ancestor(&self, root_idx: usize, node_idx: usize) -> bool;
    fn nested_virtual_list_unsettled(&self, node_idx: usize) -> bool;
    fn inner_scroller_active(&self, id: NodeId) -> bool;
}
