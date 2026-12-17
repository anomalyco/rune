//! Unscrolled `f64` mirror-pose tracking for the web accessibility DOM mirror.
//!
//! Resolves each node's box inside its enclosing mirrored scroller's scroll-content coordinates
//! directly from `Scene` in `f64` instead of reading the device-pixel-snapped `paint.drawn` rect
//! and adding the scroll offset back. This avoids `0.1` px `round1` wobble on stationary rows at
//! fractional and high DPR (such as `@3x`) across scroll settles, while falling back to the
//! presented `paint.drawn` rect whenever transforms, flights, anchored overlays, `screen_box`,
//! `SelfOrigin` containment, or non-contiguous parent spans apply.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::sync::Arc;

use rune_motion::{NodeId, Scene, Vec2};

use super::super::round1;
use crate::LiveRegion;
use crate::a11y::node::A11yModalMask;
use crate::el::ScrollAxes;
use crate::present::{HitQuery, LayerSample, PresentBridge, PresentedFrame};
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::{Node, P_H_FRAC, P_PRESS_OX, P_PRESS_OY, P_W_FRAC, RuntimeCore, types};

/// Inherited pose propagated top-down when computing web mirror boxes in `f64`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct MirrorPose {
    scene_origin: [f64; 2],
    extra: [f64; 2],
    scale: f64,
    anchor: [f64; 2],
    anchor_to: [f64; 2],
    #[doc(hidden)] pub force_drawn: bool,
}

impl Default for MirrorPose {
    fn default() -> Self {
        Self {
            scene_origin: [0.0, 0.0],
            extra: [0.0, 0.0],
            scale: 1.0,
            anchor: [0.0, 0.0],
            anchor_to: [0.0, 0.0],
            force_drawn: false,
        }
    }
}

/// Reads active or retired `[w_frac, h_frac]` bindings directly from `Scene` so `web::a11y`
/// does not depend on `paint::build::pose` (until `motion::tracks::size_frac` lands).
#[inline(always)]
pub(crate) fn size_frac(scene: &Scene, n: &Node) -> [Option<f32>; 2] {
    let Some(rare) = n.cold.get().and_then(|c| c.rare.get()) else { return [None, None] };
    if rare.live.is_empty() && rare.retired_size_frac == 0 {
        return [None, None];
    }
    let mut mask = rare.retired_size_frac;
    for b in &rare.live {
        match b.property {
            crate::live::Property::WidthFrac => mask |= types::NodeRare::RETIRED_W_FRAC,
            crate::live::Property::HeightFrac => mask |= types::NodeRare::RETIRED_H_FRAC,
            _ => {}
        }
    }
    if mask == 0 {
        return [None, None];
    }
    [
        ((mask & types::NodeRare::RETIRED_W_FRAC) != 0)
            .then(|| scene.get(n.id, P_W_FRAC).unwrap_or(1.0).max(0.0)),
        ((mask & types::NodeRare::RETIRED_H_FRAC) != 0)
            .then(|| scene.get(n.id, P_H_FRAC).unwrap_or(1.0).max(0.0)),
    ]
}

/// Matches `paint::retained::latch::present_event_time_s` using core `RuntimeCore` fields so
/// `web::a11y` has no edge into `paint::retained`.
#[inline]
fn present_event_time_s(rt: &RuntimeCore) -> f64 {
    if !rune_core::render_used::retained_layer_used() || rt.wall_start.is_none() {
        return rt.clock;
    }
    let Some(bridge) = rt.paint.present.as_deref() else {
        return rt.clock;
    };
    if let Some(at) = crate::input::time::current() {
        return bridge.secs_for_instant(at);
    }
    bridge.wall_now_s()
}

#[inline]
fn quantize_rect(x: f64, y: f64, w: f64, h: f64, zoom: f32) -> [f32; 4] {
    let z = f64::from(zoom);
    [
        round1((x * z) as f32),
        round1((y * z) as f32),
        round1((w.max(0.0) * z) as f32),
        round1((h.max(0.0) * z) as f32),
    ]
}

#[inline]
fn apply_frac_axis(start: f64, span: f64, origin: f32, frac: Option<f32>) -> (f64, f64) {
    let Some(f) = frac else { return (start, span) };
    let f = if f.is_finite() { f64::from(f.max(0.0)) } else { 0.0 };
    if f == 1.0 {
        return (start, span);
    }
    let next = (span * f).min(1e15);
    let o = f64::from(origin);
    let next_start = if o == 0.0 {
        start
    } else if o == 1.0 {
        start + (span - next)
    } else {
        start + o * (span - next)
    };
    (next_start, next)
}

#[allow(dead_code)]
pub(crate) trait WebA11yTreePoseCoreExt {
    fn root_mirror_pose(&self, is_page: bool) -> MirrorPose;
    fn is_mirrored_scroller(
        &self,
        i: usize,
        is_page: bool,
        in_control: bool,
        modal_mask: Option<&A11yModalMask>,
    ) -> bool;
    fn retained_selected_frame(
        &self,
        bridge: &PresentBridge,
    ) -> Option<Arc<PresentedFrame>>;
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    fn has_retained_scroll_root(&self, id: NodeId) -> bool;
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    fn has_retained_root_sample(&self, id: NodeId) -> bool;
    fn node_scroll_shift(&self, i: usize, is_scroll_x: bool) -> [f64; 2];
    fn mirror_rect_drawn(&self, i: usize, shift: [f64; 2], zoom: f32) -> [f32; 4];
    fn step_mirror_pose(
        &self,
        i: usize,
        up: MirrorPose,
        contiguous: bool,
        shift: [f64; 2],
        pushed_scroller: bool,
        zoom: f32,
        is_scroll_x: bool,
    ) -> ([f32; 4], MirrorPose);
}

impl WebA11yTreePoseCoreExt for RuntimeCore {
    /// Initial mirror pose at the root of the committed tree.
    fn root_mirror_pose(&self, is_page: bool) -> MirrorPose {
        let extra = [0.0, if is_page { 0.0 } else { f64::from(self.fit_anchor_offset()) }];
        let force_drawn = !self.tree.built
            || self.paint.drawn.len() != self.tree.nodes.len()
            || !self.paint.turn_scratch.is_empty()
            || !self.motion.flying.is_empty()
            || !self.paint.self_origin_delta.is_empty();
        MirrorPose {
            scene_origin: [0.0, 0.0],
            extra,
            scale: 1.0,
            anchor: [0.0, 0.0],
            anchor_to: [0.0, 0.0],
            force_drawn,
        }
    }

    /// Whether node `i` emits a mirrored scroll viewport (`scroll_x` in page mode, or an app-mode
    /// `app_scroll` container) and therefore carries its own scroll shift in the DOM.
    ///
    /// Shared across `tree.rs` and `tree/cache.rs` so Pass 1 `rect_bits` and `web_a11y_items()`
    /// agree on which scrollers cancel in scroll-content coordinates.
    fn is_mirrored_scroller(
        &self,
        i: usize,
        is_page: bool,
        in_control: bool,
        modal_mask: Option<&A11yModalMask>,
    ) -> bool {
        if modal_mask.is_some_and(|m| !m.included[i] && !m.outer_modal[i]) {
            return false;
        }
        let n = &self.tree.nodes[i];
        if is_page {
            return n.scroll_axes == ScrollAxes::X;
        }
        if in_control || n.input.is_some() || n.scroll.is_none() {
            return false;
        }
        if !matches!(n.role(), "none" | "presentation") {
            return true;
        }
        let has_custom = n
            .handlers
            .get()
            .is_some_and(|h| h.custom_a11y_actions.as_deref().is_some_and(|a| !a.is_empty()));
        let keep_pres_group = self.can_focus(i) || has_custom;
        let keep_pres_live_box = n.text().is_none()
            && matches!(n.a11y.live, Some(LiveRegion::Polite | LiveRegion::Assertive));
        keep_pres_group || keep_pres_live_box
    }

    /// Selects the active `PresentedFrame` for `bridge` using the same frame-selection rules as
    /// `PresentBridge::presented_content_pose`.
    #[inline]
    fn retained_selected_frame(
        &self,
        bridge: &PresentBridge,
    ) -> Option<Arc<PresentedFrame>> {
        if !bridge.has_active_layers() {
            return None;
        }
        let confirmed_only = bridge.uses_confirmed_only_hits();
        let query = bridge.effective_hit_query(&HitQuery::hover(Vec2::ZERO, present_event_time_s(self)));
        bridge
            .select_frame_for_query(&query)
            .map(|(f, _, _)| f)
            .ok()
            .or_else(|| (!confirmed_only).then(|| bridge.latest_frame()).flatten())
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline]
    fn has_retained_scroll_root(&self, id: NodeId) -> bool {
        self.retained_root_sample(id).is_some_and(|(s, _, _)| s.populated_scroll.is_some())
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline]
    fn has_retained_root_sample(&self, id: NodeId) -> bool {
        self.retained_root_sample(id).is_some()
    }

    /// Active scroll shift `[sx, sy]` in view points for node `i`, reading the presented retained
    /// scroll layer's `snapped_scroll_offset` when one is rooted at `i` and falling back to
    /// `st.drawn`.
    fn node_scroll_shift(&self, i: usize, is_scroll_x: bool) -> [f64; 2] {
        let id = self.tree.nodes[i].id;
        if let Some((sample, _, _)) = self.retained_root_sample(id)
            && sample.populated_scroll.is_some()
        {
            let raw = [
                f64::from(sample.snapped_scroll_offset.x),
                f64::from(sample.snapped_scroll_offset.y),
            ];
            return if is_scroll_x { [raw[0], 0.0] } else { self.content_to_window_f64(i, raw) };
        }
        let Some(st) = self.scroll.scrolls.get(&id) else {
            return [0.0, 0.0];
        };
        if is_scroll_x {
            [st.x.shift(), 0.0]
        } else {
            self.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()])
        }
    }

    /// Fallback mirror box reading `paint.drawn[i]` `[x, y, w, h]` directly (preserving zero-sized
    /// and suppressed unresolved-anchor `[0.0; 4]` boxes and avoiding an `f32` `[x + w, y + h]`
    /// edge round-trip) plus any active retained-layer presentation offset.
    fn mirror_rect_drawn(&self, i: usize, shift: [f64; 2], zoom: f32) -> [f32; 4] {
        let r = if self.tree.built && self.paint.drawn.len() == self.tree.nodes.len() {
            self.offset_xywh_for_presented(i, self.paint.drawn[i])
        } else {
            self.target_rect_in_window(i)
        };
        quantize_rect(
            f64::from(r[0]) + shift[0],
            f64::from(r[1]) + shift[1] + f64::from(self.page_offset()),
            f64::from(r[2]),
            f64::from(r[3]),
            zoom,
        )
    }

    /// Computes node `i`'s quantized CSS-pixel mirror rect `[x, y, w, h]` and the `MirrorPose`
    /// inherited by its contiguous children.
    fn step_mirror_pose(
        &self,
        i: usize,
        up: MirrorPose,
        contiguous: bool,
        shift: [f64; 2],
        pushed_scroller: bool,
        zoom: f32,
        is_scroll_x: bool,
    ) -> ([f32; 4], MirrorPose) {
        let n = &self.tree.nodes[i];
        let own_force_drawn = !contiguous
            || !self.scene.contains(n.id)
            || (self.tree.has_above && n.above.is_some())
            || n.vis.screen_box();
        let drawn_fallback = || {
            let drawn_shift = if is_scroll_x { [0.0, 0.0] } else { shift };
            (self.mirror_rect_drawn(i, drawn_shift, zoom), MirrorPose { force_drawn: true, ..up })
        };
        if up.force_drawn || own_force_drawn {
            return drawn_fallback();
        }
        let parent_id = n.parent().map(|p| self.tree.nodes[p].id);
        let Some((exact, y0_raw, anchor_y)) =
            self.scene.resting_child_world_pose(n.id, parent_id, (up.scene_origin[0], up.scene_origin[1]))
        else {
            return drawn_fallback();
        };
        let x0_raw = if let Some((pres, [ox, _])) =
            self.scene.presented_resting_with_parent_origin(n.id, up.scene_origin)
            && pres.parent == parent_id
        {
            ox
        } else {
            self.scene.exact_x_f64(n.id).unwrap_or_else(|| f64::from(exact.x))
        };
        let mut extra = up.extra;
        let row_dy = if !self.paint.row_dy_exact.is_empty() {
            self.paint.row_dy_exact_at(i)
        } else if !self.paint.row_dy.is_empty() {
            f64::from(self.paint.row_dy_at(i))
        } else {
            0.0
        };
        // Fold `virtual_child_sub_err` into `extra[1]` (matching `scroll_pose::apply_row_dy_exact`)
        // so both lazy resting and materialized active descendants inherit the `f32` residual.
        extra[1] += row_dy + self.virtual_growth_origin(i) + self.virtual_child_sub_err(i);
        if self.tree.has_sticky
            && let Some(&stuck) = self.scroll.stuck.get(i)
        {
            extra[0] += f64::from(stuck[0]);
            extra[1] += f64::from(stuck[1]);
        }
        if n.handlers.get().is_some_and(|h| h.press_offset.is_some()) {
            extra[0] += f64::from(self.scene.get(n.id, P_PRESS_OX).unwrap_or(0.0));
            extra[1] += f64::from(self.scene.get(n.id, P_PRESS_OY).unwrap_or(0.0));
        }
        let mut retained_child_scroll = [0.0f64; 2];
        if let Some((sample, base_scroll, fixed_viewport_box)) = self.retained_root_sample(n.id) {
            let is_scrollport = n.scroll.is_some() || fixed_viewport_box;
            let scroll_delta = if sample.populated_scroll.is_some() {
                [
                    f64::from(sample.snapped_scroll_offset.x) - f64::from(base_scroll.x),
                    f64::from(sample.snapped_scroll_offset.y) - f64::from(base_scroll.y),
                ]
            } else {
                [0.0, 0.0]
            };
            // Match `presented_pose_for`: scrollports stay at `snapped_translation` (their DOM
            // container or unmirrored-scroll branch carries scroll), while retained layers using
            // `with_scroll()` without `El::scroll()` slide with the presenter's `content_delta`.
            let root_delta = if is_scrollport {
                [f64::from(sample.snapped_translation.x), f64::from(sample.snapped_translation.y)]
            } else {
                [
                    f64::from(sample.snapped_translation.x) - scroll_delta[0],
                    f64::from(sample.snapped_translation.y) - scroll_delta[1],
                ]
            };
            if root_delta[0] != 0.0 || root_delta[1] != 0.0 {
                let inv = 1.0 / up.scale.max(1e-4);
                extra[0] += root_delta[0] * inv;
                extra[1] += root_delta[1] * inv;
            }
            if is_scrollport && n.scroll.is_none() {
                retained_child_scroll = scroll_delta;
            }
        }
        let base_w = f64::from(exact.w).max(0.0);
        let row_h = self.paint.row_h_at(i);
        let base_h = (if row_h >= 0.0 { f64::from(row_h) } else { f64::from(exact.h) }).max(0.0);
        let (mut rx0, mut rw) = (x0_raw + extra[0], base_w);
        let (mut ry0, mut rh) = (y0_raw + extra[1], base_h);
        let frac = size_frac(&self.scene, n);
        if frac[0].is_some() || frac[1].is_some() {
            let [ox, oy] = n.vis.origin.unwrap_or([0.5, 0.5]);
            (rx0, rw) = apply_frac_axis(rx0, rw, ox, frac[0]);
            (ry0, rh) = apply_frac_axis(ry0, rh, oy, frac[1]);
        }
        let sc_i = f64::from(self.paint.drawn_scale_at(i));
        let own_scaled = if up.scale > 1e-6 {
            (sc_i / up.scale - 1.0).abs() > 1e-5
        } else {
            (sc_i - up.scale).abs() > 1e-5
        };
        let (anchor, anchor_to) = if own_scaled {
            let [ox, oy] = match n.vis.origin {
                Some([ox, oy]) => [f64::from(ox), f64::from(oy)],
                None => [self.scene.anchor_frac(n.id).map_or(0.5, |a| f64::from(a.x)), f64::from(anchor_y)],
            };
            let centre = [
                x0_raw + ox * f64::from(exact.w) + extra[0],
                y0_raw + oy * f64::from(exact.h) + extra[1],
            ];
            let centre_to = [
                up.anchor_to[0] + (centre[0] - up.anchor[0]) * up.scale,
                up.anchor_to[1] + (centre[1] - up.anchor[1]) * up.scale,
            ];
            (centre, centre_to)
        } else {
            (up.anchor, up.anchor_to)
        };
        let (sx0, sy0, sw, sh) = if (sc_i - 1.0).abs() <= 1e-5 && anchor == anchor_to {
            (rx0, ry0, rw, rh)
        } else {
            (
                anchor_to[0] + (rx0 - anchor[0]) * sc_i,
                anchor_to[1] + (ry0 - anchor[1]) * sc_i,
                rw * sc_i,
                rh * sc_i,
            )
        };
        let rect = quantize_rect(sx0, sy0, sw, sh, zoom);
        // Mirrored scrollers carry their own offset in the DOM, so children stay in unscrolled
        // content coordinates (`[0.0, 0.0]`). Unmirrored scrollers still shift descendants.
        let mut child_extra = extra;
        if n.scroll.is_some() && n.input.is_none() && !pushed_scroller {
            let scroll = self.node_scroll_shift(i, false);
            if scroll[0] != 0.0 || scroll[1] != 0.0 {
                let inv = 1.0 / sc_i.max(1e-4);
                child_extra[0] -= scroll[0] * inv;
                child_extra[1] -= scroll[1] * inv;
            }
        } else if retained_child_scroll != [0.0, 0.0] {
            let inv = 1.0 / sc_i.max(1e-4);
            child_extra[0] -= retained_child_scroll[0] * inv;
            child_extra[1] -= retained_child_scroll[1] * inv;
        }
        (
            rect,
            MirrorPose {
                scene_origin: [x0_raw, y0_raw],
                extra: child_extra,
                scale: sc_i,
                anchor,
                anchor_to,
                force_drawn: false,
            },
        )
    }
}

trait WebA11yTreePoseHelpers {
    fn retained_root_sample(&self, id: NodeId) -> Option<(LayerSample, Vec2, bool)>;
}

impl WebA11yTreePoseHelpers for RuntimeCore {
    #[inline]
    fn retained_root_sample(&self, id: NodeId) -> Option<(LayerSample, Vec2, bool)> {
        let bridge = self.paint.present.as_deref()?;
        if !bridge.has_active_layers() {
            return None;
        }
        let content = bridge.contents.iter().find(|c| c.root_node == id)?;
        let frame = self.retained_selected_frame(bridge)?;
        let sample = *frame.layer(content.layer_id)?;
        Some((sample, content.base_scroll_offset, content.painted_coverage.fixed_viewport_box))
    }
}
