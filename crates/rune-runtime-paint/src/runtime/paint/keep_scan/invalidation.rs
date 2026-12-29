//! Marks nodes affected by focus, link interaction, or lifted painting.

use super::{NodeId, PaintKeep, RuntimeCore, SCAN_DYNAMIC_EXCL, SCAN_LAYOUT_CAND, SCAN_LIFTED_EXCL, SCAN_MOVED, state};
use crate::runtime::paint::PaintSlotExt;

/// Whether every `Live` binding on `n` reaches paint through tracked invalidation, so settled
/// bindings do not disqualify `n` or its ancestors from `PaintKeep` subtree reuse:
///
/// - Unsmoothed, non-tween colour bindings bump `node.epoch` when they latch outside the
///   direct-fill patch path.
/// - Non-tween opacity, offset, and size/fraction bindings (including smoothed bindings and
///   declarative `animated_width` / `animated_height` / `animated_height_auto`) are read from
///   `Scene` and layout alone; updates enter `PaintKeep::moved` via `Scene::paint_changed` or
///   relayout's `record_moved*`, and `collapsing` transitions bump `node.epoch`.
///
/// Linear tweens (clock-driven), `Scale` (tracked in `static_scales` / `dynamic_ok`), smoothed
/// colours, rotation, blur, shaders, and other properties stay excluded and fail closed.
#[inline]
pub(super) fn live_bindings_static_ok(n: &super::Node) -> bool {
    use crate::live::Property;
    n.live.is_empty()
        || n.live.iter().all(|b| {
            !b.is_tween()
                && match b.property {
                    Property::Fill
                    | Property::TextColor
                    | Property::Border
                    | Property::Shadow
                    | Property::GradientTop
                    | Property::GradientBottom => b.enter.is_none() && b.leave.is_none(),
                    Property::Opacity
                    | Property::Offset
                    | Property::Width
                    | Property::Height
                    | Property::WidthFrac
                    | Property::HeightFrac => true,
                    _ => false,
                }
        })
}

/// Whether `r` carries an active or retired `live_w_frac` / `live_h_frac` binding.
#[inline]
pub(crate) fn has_size_frac(r: &crate::runtime::types::NodeRare) -> bool {
    use crate::live::Property;
    r.retired_size_frac != 0
        || r.live
            .iter()
            .any(|b| matches!(b.property, Property::WidthFrac | Property::HeightFrac))
}

/// Updates the stored focus stamp in place without reallocating `prev_focus` when possible.
#[doc(hidden)] pub fn sync_focus_stamp(
    k: &mut PaintKeep,
    cur_focus: Option<&str>,
    cur_flags: (bool, bool, bool),
    cur_default_ring: Option<NodeId>,
) {
    match (&mut k.prev_focus, cur_focus) {
        (Some(prev), Some(cur)) => {
            if prev.as_str() != cur {
                prev.clear();
                prev.push_str(cur);
            }
        }
        (slot, Some(cur)) => *slot = Some(cur.to_owned()),
        (slot, None) => *slot = None,
    }
    k.prev_focus_flags = cur_flags;
    k.prev_default_ring = cur_default_ring;
}

/// Marks only nodes whose painted output can change when focus moves or its visibility flags flip,
/// avoiding a window-wide `PaintKeep::key` invalidation.
#[doc(hidden)] pub fn mark_focus_dirty(
    tree: &crate::runtime::types::TreeState,
    k: &mut PaintKeep,
    cur_focus: Option<&str>,
    cur_flags: (bool, bool, bool),
    cur_default_ring: Option<NodeId>,
) {
    let path_changed = k.prev_focus.as_deref() != cur_focus;
    let flags_changed = k.prev_focus_flags != cur_flags;
    let ring_changed = k.prev_default_ring != cur_default_ring;
    if !path_changed && !flags_changed && !ring_changed {
        return;
    }
    let n = tree.slot_cap();
    let mark_path = |path: &str, scan_flags: &mut [u8]| {
        if let Some(f) = tree.index_of_path(path) {
            let mut cur = Some(f);
            while let Some(a) = cur {
                scan_flags[a] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
                cur = tree.node(a).parent();
            }
            // `focus_ring_visible` walks up to the nearest `takes_focus` ancestor, so non-focusable
            // descendants with `focus_fill`, `focus_border`, or `focus_ring` also depend on `f`.
            // `caret_browsing` `selection_group` hosts also hide/show the descendant collapsed
            // caret when keyboard focus modality flips without moving the caret byte.
            let caret_host = tree.node(f).focus.get().is_some_and(|fc| fc.caret_browsing);
            let mark_desc = |j: usize, scan_flags: &mut [u8]| {
                if (caret_host && tree.node(j).text().is_some_and(|t| t.selectable))
                    || tree.node(j).focus.get().is_some_and(|fc| {
                        fc.fill.is_some() || fc.border.is_some() || fc.ring.is_some()
                    })
                {
                    scan_flags[j] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
                }
            };
            if tree.topo_is_synced() {
                let root_present = tree.is_present(f);
                let mut cur = tree.walk_preorder_skip(f);
                while let Some(j) = cur.next() {
                    if root_present && tree.is_exiting(j) {
                        cur.skip_subtree(j);
                        continue;
                    }
                    if j != f {
                        mark_desc(j, scan_flags);
                    }
                }
            } else {
                for j in f + 1..n {
                    if !tree.is_alive(j) { continue; }
                    if !tree.contains_descendant(f, j) {
                        break;
                    }
                    mark_desc(j, scan_flags);
                }
            }
            return;
        }
        // `path` is no longer live (unmounted or scrolled out): mark the deepest surviving prefix
        // ancestor and its chain so `focus_within` and `group_focused` repaint.
        let mut prefix = path;
        while let Some(slash) = prefix.rfind('/') {
            prefix = &prefix[..slash];
            if let Some(a) = tree.index_of_path(prefix) {
                let mut cur = Some(a);
                while let Some(p) = cur {
                    scan_flags[p] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
                    cur = tree.node(p).parent();
                }
                break;
            }
        }
    };
    if path_changed || flags_changed {
        if let Some(prev) = k.prev_focus.as_deref() {
            mark_path(prev, &mut k.scan_flags);
        }
        if let Some(cur) = cur_focus
            && k.prev_focus.as_deref() != Some(cur)
        {
            mark_path(cur, &mut k.scan_flags);
        }
    }
    if ring_changed {
        for id in [k.prev_default_ring, cur_default_ring].into_iter().flatten() {
            if let Some(i) = tree.slot_of_id(id)
                && i < n
            {
                k.scan_flags[i] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
            }
        }
    }
    let (old_kb, new_kb) = (k.prev_focus_flags.0, cur_flags.0);
    if path_changed || old_kb != new_kb {
        let old_focus = k.prev_focus.as_deref();
        let old_seg = old_focus.and_then(|p| p.rsplit('/').next());
        let new_seg = cur_focus.and_then(|p| p.rsplit('/').next());
        let check_group = old_kb || new_kb;
        for (i, node) in tree.walk_nodes() {
            if (k.scan_flags[i] & SCAN_MOVED) != 0 {
                continue;
            }
            if let Some(fc) = node.focus.get()
                && fc.ring.is_some()
                && let Some(key) = fc.ring_for.as_deref()
            {
                let was = (fc.ring_always || old_kb) && old_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                let now = (fc.ring_always || new_kb) && new_seg.is_some_and(|s| crate::runtime::element_path::segment_matches_key(s, key));
                if was != now {
                    k.scan_flags[i] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
                    continue;
                }
            }
            if check_group && let Some(vc) = node.vis.cold.get()
                && vc.group_focus.is_some()
                && vc.group_motion.is_none()
                && (node.group_fade() || vc.group_opacity.is_some() || vc.group_fill.is_some() || vc.group_border.is_some() || vc.group_radius.is_some())
                && crate::runtime::motion::props::group_focused(old_kb, old_focus, node)
                    != crate::runtime::motion::props::group_focused(new_kb, cur_focus, node)
            {
                k.scan_flags[i] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
            }
        }
    }
    sync_focus_stamp(k, cur_focus, cur_flags, cur_default_ring);
}

/// Cascades `SCAN_MOVED` from `paint.origin_moved` into descendants that `Scene` does not report
/// itself. The caller clears `paint.origin_moved` after `reconcile_virtual_origin_steps`.
///
/// Normally stops at scene-mounted (`!is_implicit_static()`) nodes because `Scene` propagates
/// origin moves to them directly. When any live slot left `IMPLICIT_STATIC` since the last paint,
/// it may have been inserted into `Scene` already resting at its post-move position without
/// entering `paint_changed` or `origin_moved`, so the walk continues through scene-mounted nodes
/// as well (and still runs if `implicit_static_count()` just dropped to zero).
#[doc(hidden)] pub fn cascade_origin_moved(rt: &mut RuntimeCore, n: usize) {
    let materialized = rt.tree.take_implicit_materialized();
    if (rt.tree.implicit_static_count() != 0 || materialized)
        && rt.tree.topo_is_synced()
        && !rt.paint.origin_moved.is_empty()
    {
        const CASCADED: u8 = super::SCAN_CLEAN;
        let state::PaintState { origin_moved, keep, .. } = &mut rt.paint;
        let k = keep.or_insert();
        for &id in origin_moved.iter() {
            if let Some(i) = rt.tree.slot_of_id(id)
                && i < n
                && (k.scan_flags[i] & CASCADED) == 0
                && rt.tree.first_present_child(i).is_some()
            {
                k.scan_flags[i] |= CASCADED;
                let mut cursor = rt.tree.walk_present_from_skip(i);
                while let Some(c) = cursor.next() {
                    if c == i { continue; }
                    if c >= n
                        || (!materialized && !rt.tree.node(c).is_implicit_static())
                        || (k.scan_flags[c] & CASCADED) != 0
                    {
                        cursor.skip_subtree(c);
                        continue;
                    }
                    k.scan_flags[c] |= SCAN_MOVED | CASCADED;
                }
            }
        }
        for &id in origin_moved.iter() {
            if let Some(i) = rt.tree.slot_of_id(id) && i < n && (k.scan_flags[i] & CASCADED) != 0 {
                k.scan_flags[i] &= !CASCADED;
                let mut cursor = rt.tree.walk_present_from_skip(i);
                while let Some(c) = cursor.next() {
                    if c == i { continue; }
                    if c >= n || (k.scan_flags[c] & CASCADED) == 0 {
                        cursor.skip_subtree(c);
                        continue;
                    }
                    k.scan_flags[c] &= !CASCADED;
                }
            }
        }
    }
}

/// Marks only nodes whose link hover/press/focus paint is active on the current or previous
/// frame so idle link-bearing text nodes keep cleanly without poisoning their ancestors.
#[doc(hidden)] pub fn mark_links_dirty(tree: &crate::runtime::types::TreeState, k: &mut PaintKeep, cur_links: [Option<NodeId>; 3]) {
    let n = tree.slot_cap();
    for id in k.prev_link_nodes.into_iter().chain(cur_links).flatten() {
        if let Some(i) = tree.slot_of_id(id) && i < n { k.scan_flags[i] |= SCAN_MOVED | SCAN_LAYOUT_CAND; }
    }
    k.prev_link_nodes = cur_links;
}

/// Marks every raised or lifted-anchor subtree and its ancestor chain in `SCAN_LIFTED_EXCL` so
/// Pass-0 siblings with no lifted descendants record and copy cleanly.
#[doc(hidden)] pub fn prepare_lifted(rt: &mut RuntimeCore, tree_order: bool) {
    let tree = &rt.tree;
    let n = tree.slot_cap();
    let lifted_anchors = &rt.paint.lifted_anchors;
    let is_lifted_root = |i: usize| {
        tree.node(i).vis_flags.raise()
            || (tree_order && u32::try_from(i).is_ok_and(|idx| lifted_anchors.binary_search(&idx).is_ok()))
    };
    let k = rt.paint.keep.or_insert();
    if tree.topo_is_synced() {
        for i in 0..n {
            if !tree.is_alive(i) || (k.scan_flags[i] & SCAN_LIFTED_EXCL) != 0 || !is_lifted_root(i) {
                continue;
            }
            let mut cur = tree.walk_preorder_skip(i);
            while let Some(j) = cur.next() {
                if (k.scan_flags[j] & SCAN_LIFTED_EXCL) != 0 {
                    cur.skip_subtree(j);
                    continue;
                }
                k.scan_flags[j] |= SCAN_LIFTED_EXCL;
            }
        }
        for i in 0..n {
            if !tree.is_alive(i) || (k.scan_flags[i] & SCAN_LIFTED_EXCL) == 0 {
                continue;
            }
            let mut cur = tree.node(i).parent();
            while let Some(p) = cur {
                if (k.scan_flags[p] & SCAN_LIFTED_EXCL) != 0 {
                    break;
                }
                k.scan_flags[p] |= SCAN_LIFTED_EXCL;
                cur = tree.node(p).parent();
            }
        }
    } else {
        for i in 0..n {
            if tree.is_alive(i) && (is_lifted_root(i) || tree.node(i).parent().is_some_and(|p| (k.scan_flags[p] & SCAN_LIFTED_EXCL) != 0)) {
                k.scan_flags[i] |= SCAN_LIFTED_EXCL;
            }
        }
        for i in (0..n).rev() {
            if tree.is_alive(i) && (k.scan_flags[i] & SCAN_LIFTED_EXCL) != 0 && let Some(p) = tree.node(i).parent() {
                k.scan_flags[p] |= SCAN_LIFTED_EXCL;
            }
        }
    }
}

/// Marks every strict ancestor (stopping before the nearest scroll viewport,
/// `nodes[p].scroll.is_some()`) of any node with non-zero `row_dy_exact` or `row_phase_pt` in
/// `SCAN_DYNAMIC_EXCL`, so a wrapper above a row carrying exact sub-pixel growth pose is never
/// copied as a whole subtree while the row itself stays eligible when its own keys match.
///
/// Idempotent; must run before any other `SCAN_DYNAMIC_EXCL` writer in the frame so stopping on
/// an already-set `SCAN_DYNAMIC_EXCL` bit stays exact and `O(N)`.
pub(super) fn mark_row_pose_ancestors(rt: &mut RuntimeCore) {
    let state::PaintState {
        row_dy_exact,
        row_phase_pt,
        growth_dirty_nodes,
        growth_dirty_overflow,
        keep,
        ..
    } = &mut rt.paint;
    if row_dy_exact.is_empty() && row_phase_pt.is_empty() {
        return;
    }
    let tree = &rt.tree;
    let scan_flags = &mut keep.or_insert().scan_flags;
    let n = tree.slot_cap().min(scan_flags.len());
    let limit = n.min(row_dy_exact.len().max(row_phase_pt.len()));
    let mut mark_node = |j: usize| {
        if j >= limit || !tree.is_alive(j) {
            return;
        }
        let has_dy = row_dy_exact.get(j).copied().unwrap_or(0.0) != 0.0;
        let has_phase = row_phase_pt.get(j).copied().unwrap_or(0.0) != 0.0;
        if !has_dy && !has_phase {
            return;
        }
        let mut cur = tree.node(j).parent();
        while let Some(p) = cur {
            if p >= n || !tree.is_alive(p) || tree.node(p).scroll.is_some() || (scan_flags[p] & SCAN_DYNAMIC_EXCL) != 0 {
                break;
            }
            scan_flags[p] |= SCAN_DYNAMIC_EXCL;
            cur = tree.node(p).parent();
        }
    };
    if !*growth_dirty_overflow && !growth_dirty_nodes.is_empty() {
        for &j in growth_dirty_nodes.iter() {
            mark_node(j as usize);
        }
    } else {
        for j in 0..limit {
            mark_node(j);
        }
    }
}

/// Returns `true` when node `i` is not excluded as an ancestor of an active `row_dy_exact` /
/// `row_phase_pt` node, reading the precomputed `O(1)` `SCAN_DYNAMIC_EXCL` mark populated in
/// `fill_fits` / `prepare_scan_ctx` (including recording-only `!k.on` frames). Under `test` /
/// `test-helpers`, also debug-asserts parity with the independent parent-link oracle
/// `has_descendant_row_pose` (callers in `dynamic_ok` have already short-circuited all other
/// `SCAN_DYNAMIC_EXCL` writers).
#[inline]
pub(super) fn row_pose_ancestor_ok(rt: &RuntimeCore, i: usize, flags: u8) -> bool {
    let ok = (flags & SCAN_DYNAMIC_EXCL) == 0;
    #[cfg(any(test, feature = "test-helpers"))]
    debug_assert_eq!(
        ok,
        !has_descendant_row_pose(rt, i),
        "paint keep: node {i} SCAN_DYNAMIC_EXCL diverged from has_descendant_row_pose",
    );
    #[cfg(not(any(test, feature = "test-helpers")))]
    let _ = (rt, i);
    ok
}

/// Exact parent-link oracle mirroring [`mark_row_pose_ancestors`]: returns `true` iff `i` is not
/// a scroll viewport (`nodes[i].scroll.is_some()`) and has a strict descendant `j` (including
/// retained exits appended after live siblings) with non-zero `row_dy_exact` or `row_phase_pt`
/// without crossing any intermediate scroll viewport (`nodes[p].scroll.is_some()`).
#[cfg(any(test, feature = "test-helpers"))]
pub(super) fn has_descendant_row_pose(rt: &RuntimeCore, i: usize) -> bool {
    let row_dy_exact = &rt.paint.row_dy_exact;
    let row_phase_pt = &rt.paint.row_phase_pt;
    if row_dy_exact.is_empty() && row_phase_pt.is_empty() {
        return false;
    }
    let tree = &rt.tree;
    let n = tree.slot_cap();
    if !tree.is_alive(i) || tree.node(i).scroll.is_some() {
        return false;
    }
    let limit = n.min(row_dy_exact.len().max(row_phase_pt.len()));
    for j in 0..limit {
        if !tree.is_alive(j) || (row_dy_exact.get(j).copied().unwrap_or(0.0) == 0.0
            && row_phase_pt.get(j).copied().unwrap_or(0.0) == 0.0)
        {
            continue;
        }
        let mut cur = tree.node(j).parent();
        while let Some(p) = cur {
            if p >= n || !tree.is_alive(p) || tree.node(p).scroll.is_some() {
                break;
            }
            if p == i {
                return true;
            }
            cur = tree.node(p).parent();
        }
    }
    false
}

/// Releases excess scratch and cache capacity on `PaintState` when a window or overlay rests.
impl PaintStateKeepScanExt for state::PaintState {
    #[inline]
    fn idle_paint_state_ready(&self) -> bool {
        self.keep.get().is_none_or(|keep| keep.moved.is_empty())
            && self.idle_paint_state_ready_ignoring_moved()
    }

    #[inline]
    fn idle_paint_state_ready_ignoring_moved(&self) -> bool {
        (self.keep.get().is_none_or(|keep| !keep.off_once)
            || self.fast.get().is_some_and(|fast| fast.headless_step && fast.headless_geom_only))
            && self.paint_rank.is_none()
            && self.layer_motion_blurs.is_empty()
            && self
                .element_shaders
                .iter()
                .all(|d| d.textures.iter().all(|t| t.page.is_none()))
            && self.scale_frame.is_none()
            && self.pixel_snap.get().is_none_or(|snap| !snap.easing())
    }

    #[inline]
    fn material_flags_bits(&self) -> u8 {
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        let acrylic = (self.windows_acrylic_materials as u8) << 2;
        #[cfg(not(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material"))))]
        let acrylic = 0;
        (self.native_materials as u8)
            | ((self.wayland_blur_materials as u8) << 1)
            | acrylic
            | ((self.native_dot_cycles as u8) << 3)
            | ((self.suppress_under_punch as u8) << 4)
            | ((self.native_carets as u8) << 5)
    }

    /// Whether the next paint has been forced fresh via `PaintKeep::off_once`.
    #[inline]
    fn keep_off_once(&self) -> bool {
        self.keep.get().is_some_and(|keep| keep.off_once)
    }

    /// Advances `PaintKeep::frame` without clearing `drawn_rect_wrote`, preserving
    /// `layout_settle_pending()` across same-frame Hold -> Live fallback repaints.
    #[inline]
    fn advance_keep_frame(&mut self) {
        self.keep.or_insert().frame += 1;
    }

    #[inline]
    fn record_idle_skip_hits(&mut self, node_count: usize) {
        let keep = self.keep.or_insert();
        keep.frame_hits = node_count.min(u32::MAX as usize) as u32;
        keep.frame_misses = 0;
    }

    #[inline] fn clear_web_images(&mut self) { self.web_images.clear(); }
    #[inline] fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw) { self.web_images.push(draw); }
    #[inline] fn web_images(&self) -> &[crate::web_image::WebImageDraw] { &self.web_images }
    #[inline] fn clear_native_views(&mut self) { self.native_views.clear(); }
    #[inline] fn push_native_view(&mut self, draw: crate::native_view::NativeViewDraw) { self.native_views.push(draw); }
    #[inline] fn native_views(&self) -> &[crate::native_view::NativeViewDraw] { &self.native_views }
    #[inline] fn native_views_mut(&mut self) -> &mut [crate::native_view::NativeViewDraw] { &mut self.native_views }

    fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool {
        if self.unresolved_anchor_warnings.iter().any(|(p, k)| p == path && k == key) {
            return false;
        }
        if self.unresolved_anchor_warnings.len() >= state::MAX_UNRESOLVED_ANCHOR_WARNINGS {
            return false;
        }
        self.unresolved_anchor_warnings.insert((path.to_owned(), key.to_owned()))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn push_element_shader_for_test(&mut self, draw: crate::render::ElementShaderDraw) {
        self.element_shaders.push(draw);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateKeepScanExt {
    fn idle_paint_state_ready(&self) -> bool;
    fn idle_paint_state_ready_ignoring_moved(&self) -> bool;
    fn material_flags_bits(&self) -> u8;
    fn keep_off_once(&self) -> bool;
    fn advance_keep_frame(&mut self);
    fn record_idle_skip_hits(&mut self, node_count: usize);
    fn clear_web_images(&mut self);
    fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw);
    fn web_images(&self) -> &[crate::web_image::WebImageDraw];
    fn clear_native_views(&mut self);
    fn push_native_view(&mut self, draw: crate::native_view::NativeViewDraw);
    fn native_views(&self) -> &[crate::native_view::NativeViewDraw];
    fn native_views_mut(&mut self) -> &mut [crate::native_view::NativeViewDraw];
    fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool;
    #[cfg(any(test, feature = "test-helpers"))]
    fn push_element_shader_for_test(&mut self, draw: crate::render::ElementShaderDraw);
}
