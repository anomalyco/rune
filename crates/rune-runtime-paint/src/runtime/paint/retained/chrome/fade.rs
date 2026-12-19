//! Overlay scrollbar fade-opacity admission, bit-exact premultiplied thumb alpha evaluation,
//! gated hit-target synchronization, and memo state fingerprinting for `PoseOnly` scrolling.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use rune_paint::{Instance, KIND_RECT};
use rune_present::{
    ArmedScrollChrome, EvaluatedScrollChrome, PosePlan, VerticalNativeChromeSpec,
};

use crate::present::PresentBridge;
use crate::runtime::motion::props::{P_BORDER, P_FILL};
use crate::runtime::{AnimSource, Node, RuntimeCore};

#[inline]
fn fnv_mix(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0000_0100_0000_01b3);
}

#[inline]
pub(in crate::runtime::paint::retained) fn chrome_spec_shows(
    sp: &VerticalNativeChromeSpec,
) -> bool {
    let len = sp.viewport_size[1] - sp.top_offset - 2.0 * sp.inset;
    sp.max_scroll[1].max(0.0) > 0.5 && len >= sp.min_thumb
}

/// Verifies a scrollbar snapshot's cached extent and viewport size match live `ScrollState`
/// before opening overscan capture, rejecting stale `Bar::pos` up front.
#[inline]
pub(super) fn precheck_matches_scroll_state(
    rt: &RuntimeCore,
    vp_idx: usize,
    offset: [f64; 2],
    max: [f64; 2],
    sp: &VerticalNativeChromeSpec,
) -> bool {
    let vp = rt
        .build_viewport_scroll_pos(vp_idx, [0.0, 0.0], [0.0, 0.0], crate::ScrollSource::None)
        .drawn;
    let (off_x, off_y) = (offset[0] as f32, offset[1] as f32);
    let (max_x, max_y) = (max[0] as f32, max[1] as f32);
    let sp_max_y = sp.max_scroll[1];
    if !off_y.is_finite()
        || !max_y.is_finite()
        || !sp_max_y.is_finite()
        || !sp.viewport_size[0].is_finite()
        || !sp.viewport_size[1].is_finite()
        || (sp_max_y - max_y).abs() > 0.5
        || (sp.viewport_size[0] - vp[0]).abs() > 0.5
        || (sp.viewport_size[1] - vp[1]).abs() > 0.5
        || off_y < -1e-2
        || off_y > sp_max_y.max(0.0) + 1e-2
    {
        return false;
    }
    if rt.tree.nodes[vp_idx].scroll_axes.x() {
        let sp_max_x = sp.max_scroll[0];
        if !off_x.is_finite()
            || !max_x.is_finite()
            || !sp_max_x.is_finite()
            || (sp_max_x - max_x).abs() > 0.5
            || off_x.abs() > sp_max_x.max(0.0) + 1e-2
        {
            return false;
        }
    }
    true
}

/// Returns `true` when a non-thumb node inside `"scroll-bar"` would emit a visible primitive
/// (`track_inst_count != 1`), allowing precheck to reject before opening capture.
pub(super) fn chrome_node_emits_visible_box(rt: &RuntimeCore, node: &Node) -> bool {
    if node.text().is_some() || node.material.is_some() || node.vis.has_surface() {
        return true;
    }
    if rt.color(node.id, P_FILL, node.vis.fill).a > 0.0005 {
        return true;
    }
    if node.vis.border_width() > 0.0
        && (rt.color(node.id, P_BORDER, node.vis.border()).a > 0.0005
            || node.vis.border_bottom.is_some_and(|c| c.a > 0.0005)
            || node.vis.border_linear.is_some())
    {
        return true;
    }
    node.vis.cold.get().is_some_and(|c| {
        c.icon.is_some()
            || c.gradient.is_some()
            || c.radial.is_some()
            || !c.shadows.is_empty()
            || c.outline.is_some()
            || c.shape.is_some()
            || c.shape_builder.is_some()
            || c.pixels.is_some()
            || c.grid.is_some()
            || c.dot_cycle.is_some()
            || c.effect.is_some()
            || c.backdrop_blur > 0.0
    })
}

#[inline]
pub(super) fn chrome_effective_press_opacity(rt: &RuntimeCore, chrome: &ArmedScrollChrome) -> f32 {
    let track_op = rt
        .scene
        .get(chrome.track_node, rune_motion::prop::OPACITY)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    if chrome.press_node == chrome.track_node {
        track_op
    } else {
        let own = rt
            .scene
            .get(chrome.press_node, rune_motion::prop::OPACITY)
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        (track_op * own).clamp(0.0, 1.0)
    }
}

/// Returns `true` when `rt.scene` has at least one active track and every active track belongs to
/// overlay fade opacity on the `"scroll-bar"` node at `track_idx` (or its non-moving
/// `"press-strip"` / `"press-hover"` hit-strip descendants).
#[inline]
fn only_overlay_track_opacity_tracks_active(rt: &RuntimeCore, track_idx: usize) -> bool {
    let store = rt.scene.store();
    if store.active_len() == 0 {
        return false;
    }
    let Some(track_node) = rt.tree.nodes.get(track_idx).map(|n| n.id) else {
        return false;
    };
    let opacity_id = rune_motion::prop::OPACITY.id;
    store.active().all(|(id, p)| {
        if p != opacity_id {
            return false;
        }
        id == track_node
            || rt.tree.node_index.get(&id).is_some_and(|&idx| {
                rt.is_descendant_of(idx, track_idx)
                    && matches!(
                        rt.tree.nodes[idx].key.as_deref(),
                        Some("press-strip" | "press-hover")
                    )
                    && !store.is_moving(id, rune_motion::prop::OPACITY)
            })
    })
}

/// Returns `true` when every active `Scene` track belongs to `vp_idx`'s own single suffix overlay
/// `"scroll-bar"` fade opacity (matching `only_chrome_opacity_tracks_active` before
/// `PresentBridge::contents` is populated).
#[inline]
pub(in crate::runtime::paint::retained) fn only_viewport_chrome_opacity_tracks_active(
    rt: &RuntimeCore,
    vp_idx: usize,
    now_clock: f64,
) -> bool {
    if rt.scene.store().active_len() == 0 {
        return false;
    }
    let Some(vp_node) = rt.tree.nodes.get(vp_idx) else {
        return false;
    };
    let Some(driver) = vp_node
        .cold
        .get()
        .and_then(|c| c.rare.get())
        .and_then(|r| r.scroll_chrome.as_ref())
    else {
        return false;
    };
    if !driver.snapshot_vertical_native(now_clock).is_some_and(|s| s.overlay) {
        return false;
    }
    let Some(outer_idx) = vp_node.parent() else {
        return false;
    };
    let n_nodes = rt.tree.nodes.len();
    let mut track_idx: Option<usize> = None;
    for j in (outer_idx + 1)..n_nodes {
        if !rt.is_descendant_of(j, outer_idx) {
            break;
        }
        if rt.tree.nodes[j].parent() == Some(outer_idx) {
            match rt.tree.nodes[j].key.as_deref() {
                Some("scroll-bar") => {
                    if track_idx.replace(j).is_some() || j <= vp_idx {
                        return false;
                    }
                }
                Some("scroll-bar-x") => return false,
                _ => {}
            }
        }
    }
    track_idx.is_some_and(|idx| only_overlay_track_opacity_tracks_active(rt, idx))
}

impl PaintRetainedChromeFadeCoreExt for RuntimeCore {
    #[inline]
    fn chrome_node_has_blocking_anim(
        &self,
        is_track: bool,
        node: &Node,
        overlay: bool,
    ) -> bool {
        let store = self.scene.store();
        if !store.is_node_animating(node.id) {
            return false;
        }
        let is_hit_strip = matches!(node.key.as_deref(), Some("press-strip" | "press-hover"));
        if !overlay || (!is_track && !is_hit_strip) {
            return true;
        }
        let opacity_id = rune_motion::prop::OPACITY.id;
        if store
            .active()
            .any(|(id, p)| id == node.id && p != opacity_id)
        {
            return true;
        }
        is_hit_strip && store.is_moving(node.id, rune_motion::prop::OPACITY)
    }

    /// Returns `true` when any node inside viewport `viewport_idx`'s sibling `"scroll-bar"`
    /// subtree currently has an active property animation or delayed pulse in `Scene`.
    fn scroll_chrome_animating(
        &self,
        viewport_idx: usize,
    ) -> bool {
        self.scroll_chrome_anim_inner(viewport_idx, None)
    }

    /// Returns `true` when viewport `viewport_idx`'s sibling `"scroll-bar"` subtree has a
    /// `PoseOnly`-blocking animation (any non-fade-opacity track, or any animation on non-overlay).
    fn scroll_chrome_blocking_anim(
        &self,
        viewport_idx: usize,
        overlay: bool,
    ) -> bool {
        self.scroll_chrome_anim_inner(viewport_idx, Some(overlay))
    }

    fn scroll_chrome_anim_inner(&self, viewport_idx: usize, filter_overlay: Option<bool>) -> bool {
        let Some(outer_idx) = self.tree.nodes.get(viewport_idx).and_then(|n| n.parent()) else {
            return false;
        };
        let n_nodes = self.tree.nodes.len();
        for j in (outer_idx + 1)..n_nodes {
            if !self.is_descendant_of(j, outer_idx) {
                break;
            }
            if self.tree.nodes[j].parent() == Some(outer_idx)
                && self.tree.nodes[j].key.as_deref() == Some("scroll-bar")
            {
                let mut k = j;
                while k < n_nodes && (k == j || self.is_descendant_of(k, j)) {
                    let node = &self.tree.nodes[k];
                    let blocks = match filter_overlay {
                        Some(overlay) => self.chrome_node_has_blocking_anim(k == j, node, overlay),
                        None => self.scene.store().is_node_animating(node.id),
                    };
                    if blocks {
                        return true;
                    }
                    k += 1;
                }
            }
        }
        false
    }

    /// Computes a compact state key for `vp_idx`'s sibling scroll chrome (animation state,
    /// track opacity bucket, live thumb fill, and snapshot visibility/extent) so
    /// `close_ineligible_memo` invalidates immediately once any transient scrollbar state settles.
    fn scroll_chrome_memo_key(&self, vp_idx: usize) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let Some(vp_node) = self.tree.nodes.get(vp_idx) else {
            return h;
        };
        if let Some(driver) = vp_node
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.as_ref())
        {
            match driver.snapshot_vertical_native(self.now_clock()) {
                Some(snap) => {
                    fnv_mix(&mut h, 1);
                    fnv_mix(&mut h, u64::from(snap.visible));
                    fnv_mix(&mut h, u64::from(snap.overlay));
                    fnv_mix(&mut h, u64::from(chrome_spec_shows(&snap.spec)));
                    fnv_mix(&mut h, u64::from(self.wants_lazy_pose_arm_for(vp_idx)));
                    fnv_mix(&mut h, u64::from(snap.spec.viewport_size[1].to_bits()));
                }
                None => fnv_mix(&mut h, 0),
            }
        }
        if let Some(outer_idx) = vp_node.parent() {
            let store = self.scene.store();
            let n_nodes = self.tree.nodes.len();
            for j in (outer_idx + 1)..n_nodes {
                if !self.is_descendant_of(j, outer_idx) {
                    break;
                }
                if self.tree.nodes[j].parent() == Some(outer_idx)
                    && self.tree.nodes[j].key.as_deref() == Some("scroll-bar")
                {
                    let op = self
                        .scene
                        .get(self.tree.nodes[j].id, rune_motion::prop::OPACITY)
                        .unwrap_or(1.0);
                    let bucket = if op <= 0.001 {
                        0u64
                    } else if op >= 0.999 {
                        2u64
                    } else {
                        1u64
                    };
                    fnv_mix(&mut h, bucket);
                    let mut k = j;
                    let mut mask = 0u64;
                    let mut bit = 0u32;
                    while k < n_nodes && (k == j || self.is_descendant_of(k, j)) {
                        let node = &self.tree.nodes[k];
                        if bit < 64 && store.is_node_animating(node.id) {
                            mask |= 1u64 << bit;
                        }
                        if node.key.as_deref() == Some("thumb") {
                            let c = self.color(node.id, P_FILL, node.vis.fill);
                            for ch in [c.r, c.g, c.b, c.a] {
                                fnv_mix(&mut h, u64::from(ch.to_bits()));
                            }
                        }
                        bit = bit.saturating_add(1);
                        k += 1;
                    }
                    fnv_mix(&mut h, mask);
                    break;
                }
            }
        }
        h
    }

    /// Returns `true` when every active `Scene` track belongs to overlay scroll-chrome fade
    /// opacity on `chrome`'s track/hit-strip nodes (never unrelated UI or geometry springs).
    fn only_chrome_opacity_tracks_active(&self, chrome: ArmedScrollChrome) -> bool {
        if !chrome.overlay || self.scene.store().active_len() == 0 {
            return false;
        }
        let Some(&track_idx) = self.tree.node_index.get(&chrome.track_node) else {
            return false;
        };
        only_overlay_track_opacity_tracks_active(self, track_idx)
    }

    /// Like [`Self::only_chrome_opacity_tracks_active`] for the currently armed/pending pose layer.
    #[inline]
    fn only_armed_chrome_opacity_tracks_active(
        &self,
    ) -> bool {
        self.paint
            .present
            .as_deref()
            .and_then(|b| b.pose_state().armed_or_pending())
            .and_then(|a| a.scroll_chrome)
            .is_some_and(|c| self.only_chrome_opacity_tracks_active(c))
    }

    /// Returns `true` fail-closed when the armed overlay scroll chrome's interactive hit target is
    /// now open (`opacity > 0.001` after the 140 ms dwell delay) yet absent from `self.hit.hits`.
    #[inline]
    fn armed_chrome_hit_target_missing(&self) -> bool {
        let Some(chrome) = self
            .paint
            .present
            .as_deref()
            .and_then(|b| b.pose_state().armed_or_pending())
            .and_then(|a| a.scroll_chrome)
        else {
            return false;
        };
        if !chrome.overlay || chrome.base_thumb_slot.is_none() {
            return false;
        }
        chrome_effective_press_opacity(self, &chrome) > 0.001
            && !self.hit.hits.iter().any(|&(id, _)| id == chrome.press_node)
    }

    /// Evaluates overlay scrollbar fade opacity on the CPU during `step_retained_pose_only`,
    /// patches `plan.chrome[0]` + `bridge.base_instances` bit-exact from unscaled thumb `base_fill`,
    /// keeps `inh_scratch` opacity in sync for `Runtime::elements()`, and materializes the gated
    /// `press-hover` hit entry the instant its 140 ms dwell delay opens.
    fn step_pose_chrome_opacity(
        &mut self,
        prev_clock: f64,
        wheel_stepped: bool,
        explicit_dt_s: Option<f64>,
        eval: Option<&EvaluatedScrollChrome>,
        plan: &mut PosePlan,
        bridge: &mut PresentBridge,
    ) {
        let Some(chrome) = bridge
            .pose_state()
            .armed_or_pending()
            .and_then(|a| a.scroll_chrome)
        else {
            return;
        };
        if !chrome.overlay {
            return;
        }
        let press_was_off = chrome_effective_press_opacity(self, &chrome) <= 0.001;
        if self.only_chrome_opacity_tracks_active(chrome) {
            let dt_s = if wheel_stepped {
                (self.clock - prev_clock).max(0.0)
            } else {
                let d = match explicit_dt_s {
                    Some(dt) if dt.is_finite() && dt >= 0.0 => {
                        dt.min(crate::frame::clock::MAX_GAP)
                    }
                    None if self.wall_start.is_some() => {
                        (self.now_clock() - self.clock).clamp(0.0, crate::frame::clock::MAX_GAP)
                    }
                    _ => crate::frame::clock::RESUME_STEP,
                };
                self.clock += d;
                d
            };
            self.t += dt_s * f64::from(self.time_scale);
            self.scene.set_time(self.t);
            let _ = self.scene.frame();
            if self.scene.store().active_len() == 0 {
                let rem = self.motion.anim_sources() & !AnimSource::TRACKS;
                self.motion.set_anim_sources(rem);
                self.animating = rem != 0 || bridge.is_animating();
            }
        }
        let cur_opacity = self
            .scene
            .get(chrome.track_node, rune_motion::prop::OPACITY)
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        if let Some(&track_idx) = self.tree.node_index.get(&chrome.track_node) {
            let parent_op = self.tree.nodes[track_idx]
                .parent()
                .and_then(|p| self.paint.inh_scratch.get(p))
                .map_or(1.0, |h| h.opacity);
            let eff_op = (cur_opacity * parent_op).clamp(0.0, 1.0);
            if let Some(h) = self.paint.inh_scratch.get_mut(track_idx) {
                h.opacity = eff_op;
                self.paint.update_inh_mod_at_anim(track_idx, |m| m.paint_opacity = eff_op);
            }
            for nid in [chrome.slot_node, chrome.thumb_node] {
                if let Some(&idx) = self.tree.node_index.get(&nid)
                    && let Some(h) = self.paint.inh_scratch.get_mut(idx)
                {
                    h.opacity = eff_op;
                }
            }
        }
        // If a gated overlay hit strip (`press-hover`) crossed its 140 ms dwell delay during this
        // `PoseOnly` step, materialize its hit target immediately so the thumb is always draggable.
        let press_op = chrome_effective_press_opacity(self, &chrome);
        if press_was_off && press_op > 0.001 {
            if let Some(&pi) = self.tree.node_index.get(&chrome.press_node)
                && pi < self.paint.inh_scratch.len()
            {
                self.paint.update_inh_mod_at_anim(pi, |m| m.hit_opacity = press_op);
            }
            if let Some(ev) = eval
                && !self.hit.hits.iter().any(|&(id, _)| id == chrome.press_node)
            {
                self.hit.hits.push((chrome.press_node, ev.press_hit_rect_pt));
                self.hit.invalidate_grids();
                if chrome.spec.thumb_only
                    && let Some(nr) = ArmedScrollChrome::press_present_rect(ev)
                    && let Some(c0) = bridge.contents.first_mut()
                    && !c0.overlay_occluders.contains(&nr)
                {
                    c0.overlay_occluders.push(nr);
                }
            }
        }
        if press_op <= 0.001 {
            let before = self.hit.hits.len();
            self.hit.hits.retain(|&(id, _)| id != chrome.press_node);
            let removed = self.hit.hits.len() != before;
            if removed {
                self.hit.invalidate_grids();
            }
            if (!press_was_off || removed)
                && let Some(&pi) = self.tree.node_index.get(&chrome.press_node)
                && pi < self.paint.inh_scratch.len()
            {
                self.paint.update_inh_mod_at_anim(pi, |m| m.hit_opacity = press_op);
            }
            if chrome.spec.thumb_only
                && let Some(ev) = eval
                && let Some(nr) = ArmedScrollChrome::press_present_rect(ev)
                && let Some(c0) = bridge.contents.first_mut()
                && let Some(pos) = c0.overlay_occluders.iter().position(|&r| r == nr)
            {
                c0.overlay_occluders.swap_remove(pos);
            }
        }
        let base_fill = self
            .tree
            .node_index
            .get(&chrome.thumb_node)
            .and_then(|&ti| self.tree.nodes.get(ti))
            .map(|n| {
                let c = self.color(n.id, P_FILL, n.vis.fill);
                crate::runtime::paint::blend::flat_base(c, self.paint.srgb_blend, c.a < 1.0)
            });
        if plan.chrome_count > 0
            && let Some(bf) = base_fill
            && plan.chrome[0].set_opacity_with_base(bf, cur_opacity)
            && let Some(base_slot) = chrome.base_thumb_slot
            && let Some(dst) = bridge.base_instances.get_mut(base_slot as usize)
        {
            *dst = plan.chrome[0].instance;
            bridge.invalidate_base_fingerprint();
        }
    }

    #[inline]
    fn wants_lazy_pose_arm_for(&self, vp_idx: usize) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(PresentBridge::wants_lazy_pose_arm)
            && self
                .tree
                .nodes
                .get(vp_idx)
                .is_some_and(|n| self.lazy_pose_arm_viewport().is_none_or(|id| id == n.id))
    }

    /// Marks the upcoming sibling overlay `"thumb"` slot for a single transparent (`alpha = 0`)
    /// `Kind::Rect` emission when an eligible scrollport closes under `wants_lazy_pose_arm`.
    #[cold]
    #[inline(never)]
    fn arm_lazy_chrome_thumb_slot(&mut self, vp_idx: usize) {
        if !self.wants_lazy_pose_arm_for(vp_idx) {
            return;
        }
        let Some(driver) = self
            .tree
            .nodes
            .get(vp_idx)
            .and_then(|n| n.cold.get())
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.clone())
        else {
            return;
        };
        let Some((_, pre)) = self.precheck_scroll_chrome_open(vp_idx, driver.as_ref()) else {
            return;
        };
        if !pre.lazy_transparent {
            return;
        }
        if let (Ok(tr), Ok(te), Ok(th)) = (
            u32::try_from(pre.track_idx),
            u32::try_from(pre.track_end),
            u32::try_from(pre.thumb_idx),
        ) {
            self.update_retained_hints(|h| h.lazy_arm_chrome = Some((tr, te, th)));
            #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
            {
                let k = self.paint.keep.or_insert();
                if k.on && pre.track_end <= k.scan_flags.len() {
                    for f in &mut k.scan_flags[pre.track_idx..pre.track_end] {
                        *f &= !crate::runtime::paint::keep::SCAN_CLEAN;
                    }
                }
            }
        }
    }

    #[inline]
    fn is_lazy_chrome_arm_node(&self, idx: usize) -> bool {
        super::super::latch::used()
            && self
                .retained_hints()
                .lazy_arm_chrome
                .is_some_and(|(tr, te, _)| (idx as u32) >= tr && (idx as u32) < te)
    }

    #[inline]
    fn clear_lazy_chrome_arm_slot(&self) {
        if super::super::latch::used() && self.retained_hints().lazy_arm_chrome.is_some() {
            self.update_retained_hints(|h| h.lazy_arm_chrome = None);
        }
    }

    /// Emits a transparent (`alpha = 0`) plain `Kind::Rect` placeholder for the armed invisible
    /// overlay `"thumb"` so `PoseOnly` can certify on Frame 1 and fade `0.0 -> 1.0` via
    /// `step_pose_chrome_opacity` without creating a hit target or visible pixels while hidden.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn maybe_emit_lazy_chrome_thumb_cold(
        &mut self,
        i: usize,
        r: [f32; 4],
        w: f32,
        h: f32,
        radii: [f32; 4],
        clip: [f32; 4],
        fade: [f32; 4],
        has_rounded: bool,
        blur: f32,
        sc: f32,
    ) {
        if !super::super::latch::used() {
            return;
        }
        let Some((_, _, thumb_idx)) = self.retained_hints().lazy_arm_chrome else {
            return;
        };
        if thumb_idx as usize != i {
            return;
        }
        self.update_retained_hints(|h| h.lazy_arm_chrome = None);
        if self.paint.is_snapshot()
            || self.paint.is_capturing_retained()
            || has_rounded
            || fade != [0.0; 4]
            || blur != 0.0
            || (sc - 1.0).abs() > 1e-5
            || !(w > 0.0 && h > 0.0)
        {
            return;
        }
        let n = &self.tree.nodes[i];
        if n.key.as_deref() != Some("thumb")
            || n.vis.border_width() != 0.0
            || n.vis.slant != 0.0
            || !n.vis.blend_mode().is_normal()
            || !n.vis.layer_filter().is_linear()
            || n.vis.layer_mips()
            || n.vis.has_surface()
            || n.material.is_some()
            || n.text().is_some()
            || n.vis.hover().a != 0.0
            || n.vis.press().a != 0.0
            || n.vis.cold.get().is_some_and(|c| {
                c.gradient.is_some()
                    || c.radial.is_some()
                    || !c.shadows.is_empty()
                    || c.outline.is_some()
                    || c.border_dash.is_some()
                    || c.effect.is_some()
                    || c.backdrop_blur != 0.0
                    || c.icon.is_some()
                    || c.group_fill.is_some()
                    || c.hover_fill.is_some()
                    || c.press_fill.is_some()
                    || c.group_radius.is_some()
                    || c.hover_radius.is_some()
                    || c.shape.is_some()
                    || c.shape_builder.is_some()
                    || c.pixels.is_some()
                    || c.grid.is_some()
                    || c.dot_cycle.is_some()
            })
        {
            return;
        }
        let c = self.color(n.id, P_FILL, n.vis.fill);
        let base_fill = crate::runtime::paint::blend::flat_base(c, self.paint.srgb_blend, c.a < 1.0);
        if !base_fill.iter().all(|v| v.is_finite()) || base_fill[3] <= 0.0005 {
            return;
        }
        let k = self.paint.keep.or_insert();
        if k.recording && i < k.recs.len() {
            k.recs[i].set_keep(false);
        }
        self.instances.push(Instance {
            rect: [r[0], r[1], w, h],
            radii,
            fill: [0.0; 4],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            uv: [0.0; 4],
            clip,
            fade: [0; 4],
        });
    }

}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedChromeFadeCoreExt {
    fn chrome_node_has_blocking_anim(&self, is_track: bool, node: &Node, overlay: bool) -> bool;
    fn scroll_chrome_animating(&self, viewport_idx: usize) -> bool;
    fn scroll_chrome_blocking_anim(&self, viewport_idx: usize, overlay: bool) -> bool;
    fn scroll_chrome_anim_inner(&self, viewport_idx: usize, filter_overlay: Option<bool>) -> bool;
    fn scroll_chrome_memo_key(&self, vp_idx: usize) -> u64;
    fn only_chrome_opacity_tracks_active(&self, chrome: ArmedScrollChrome) -> bool;
    fn only_armed_chrome_opacity_tracks_active(&self) -> bool;
    fn armed_chrome_hit_target_missing(&self) -> bool;
    fn step_pose_chrome_opacity(&mut self, prev_clock: f64, wheel_stepped: bool, explicit_dt_s: Option<f64>, eval: Option<&EvaluatedScrollChrome>, plan: &mut PosePlan, bridge: &mut PresentBridge);
    fn wants_lazy_pose_arm_for(&self, vp_idx: usize) -> bool;
    fn arm_lazy_chrome_thumb_slot(&mut self, vp_idx: usize);
    fn is_lazy_chrome_arm_node(&self, idx: usize) -> bool;
    fn clear_lazy_chrome_arm_slot(&self);
    fn maybe_emit_lazy_chrome_thumb_cold(&mut self, i: usize, r: [f32; 4], w: f32, h: f32, radii: [f32; 4], clip: [f32; 4], fade: [f32; 4], has_rounded: bool, blur: f32, sc: f32);
}