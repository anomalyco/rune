//! Overlay scrollbar fade-opacity admission, bit-exact premultiplied thumb alpha evaluation,
//! gated hit-target synchronization, and memo state fingerprinting for `PoseOnly` scrolling.

#![forbid(unsafe_code)]

use rune_present::{ArmedScrollChrome, EvaluatedScrollChrome, PosePlan};

use crate::present::PresentBridge;
use crate::runtime::motion::props::P_FILL;
use crate::runtime::{AnimSource, Node, RuntimeCore};

#[inline]
fn fnv_mix(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0000_0100_0000_01b3);
}

impl RuntimeCore {
    #[inline]
    pub(super) fn chrome_node_has_blocking_anim(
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
    pub(in crate::runtime::paint::retained) fn scroll_chrome_animating(
        &self,
        viewport_idx: usize,
    ) -> bool {
        self.scroll_chrome_anim_inner(viewport_idx, None)
    }

    /// Returns `true` when viewport `viewport_idx`'s sibling `"scroll-bar"` subtree has a
    /// `PoseOnly`-blocking animation (any non-fade-opacity track, or any animation on non-overlay).
    pub(in crate::runtime::paint::retained) fn scroll_chrome_blocking_anim(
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
    /// track opacity bucket, snapshot visibility/extent) so `close_ineligible_memo` invalidates
    /// immediately once any transient scrollbar animation or visibility state settles.
    pub(in crate::runtime::paint::retained) fn scroll_chrome_memo_key(&self, vp_idx: usize) -> u64 {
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
                    fnv_mix(&mut h, u64::from(snap.spec.max_scroll[1].to_bits()));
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
                        if bit < 64 && store.is_node_animating(self.tree.nodes[k].id) {
                            mask |= 1u64 << bit;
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
    pub(in crate::runtime::paint::retained) fn only_chrome_opacity_tracks_active(
        &self,
        chrome: ArmedScrollChrome,
    ) -> bool {
        let store = self.scene.store();
        if !chrome.overlay || store.active_len() == 0 {
            return false;
        }
        let Some(&track_idx) = self.tree.node_index.get(&chrome.track_node) else {
            return false;
        };
        let opacity_id = rune_motion::prop::OPACITY.id;
        store.active().all(|(id, p)| {
            if p != opacity_id {
                return false;
            }
            id == chrome.track_node
                || self.tree.node_index.get(&id).is_some_and(|&idx| {
                    self.is_descendant_of(idx, track_idx)
                        && matches!(
                            self.tree.nodes[idx].key.as_deref(),
                            Some("press-strip" | "press-hover")
                        )
                        && !store.is_moving(id, rune_motion::prop::OPACITY)
                })
        })
    }

    /// Like [`Self::only_chrome_opacity_tracks_active`] for the currently armed/pending pose layer.
    #[inline]
    pub(in crate::runtime::paint::retained) fn only_armed_chrome_opacity_tracks_active(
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
    pub(in crate::runtime::paint::retained) fn armed_chrome_hit_target_missing(&self) -> bool {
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
        let press_op = self
            .scene
            .get(chrome.press_node, rune_motion::prop::OPACITY)
            .unwrap_or(1.0);
        press_op > 0.001 && !self.hit.hits.iter().any(|&(id, _)| id == chrome.press_node)
    }

    /// Evaluates overlay scrollbar fade opacity on the CPU during `step_retained_pose_only`,
    /// patches `plan.chrome[0]` + `bridge.base_instances` bit-exact from unscaled thumb `base_fill`,
    /// keeps `inh_scratch` opacity in sync for `Runtime::elements()`, and materializes the gated
    /// `press-hover` hit entry the instant its 140 ms dwell delay opens.
    pub(in crate::runtime::paint::retained) fn step_pose_chrome_opacity(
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
        let press_was_off = self
            .scene
            .get(chrome.press_node, rune_motion::prop::OPACITY)
            .is_some_and(|o| o <= 0.001);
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
        let press_op = self
            .scene
            .get(chrome.press_node, rune_motion::prop::OPACITY)
            .unwrap_or(1.0);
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

    /// Computes a scrollport-scoped FNV-1a digest combining scrollport/list node epochs, ancestor
    /// inherited paint state (`inh_scratch` clip/opacity/scale/transform/effects + ancestor epochs),
    /// and every mounted descendant's `(id, epoch)` inside `vp_idx` so equal-sized child row edits
    /// and ancestor clip/opacity changes always invalidate while unrelated sibling commits stay live.
    pub(in crate::runtime::paint::retained) fn scrollport_subtree_digest(
        &self,
        vp_idx: usize,
        list_idx: usize,
    ) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let vp_node = &self.tree.nodes[vp_idx];
        let list_node = &self.tree.nodes[list_idx];
        fnv_mix(&mut h, vp_node.id.0);
        fnv_mix(&mut h, u64::from(vp_node.epoch));
        fnv_mix(&mut h, list_node.id.0);
        fnv_mix(&mut h, u64::from(list_node.epoch));
        if let Some(p_idx) = vp_node.parent() {
            if let Some(pinh) = self.paint.inh_scratch.get(p_idx) {
                let (clip, pclip) = self.paint.inh_clips_of(pinh);
                let cold = self.paint.inh_cold_of(pinh);
                let pmod = self.paint.inh_mod_of(pinh);
                for v in [
                    pinh.opacity.to_bits(),
                    pmod.paint_opacity.to_bits(),
                    pmod.scale.to_bits(),
                    pinh.dx.to_bits(),
                    pinh.dy.to_bits(),
                    pmod.turn,
                    pinh.rigid[0].to_bits(),
                    pinh.rigid[1].to_bits(),
                    u32::from(pinh.flags),
                    cold.blur.to_bits(),
                    cold.brightness.to_bits(),
                    u32::from(cold.rounded.is_some()) | (u32::from(cold.color_matrix.is_some()) << 1),
                ] {
                    fnv_mix(&mut h, u64::from(v));
                }
                for v in clip.into_iter().chain(pclip).chain(cold.paint_fade) {
                    fnv_mix(&mut h, u64::from(v.to_bits()));
                }
            }
            let mut anc = Some(p_idx);
            while let Some(a) = anc {
                let an = &self.tree.nodes[a];
                fnv_mix(&mut h, an.id.0);
                fnv_mix(&mut h, u64::from(an.epoch));
                anc = an.parent();
            }
        }
        let end = self.tree.subtree_end(vp_idx);
        fnv_mix(&mut h, (end - vp_idx) as u64);
        for n in &self.tree.nodes[(vp_idx + 1)..=end] {
            fnv_mix(&mut h, n.id.0);
            fnv_mix(&mut h, u64::from(n.epoch));
        }
        h
    }
}