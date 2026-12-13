//! Zero-penalty pass-through checks for stationary scrollports that fail `PoseOnly` invariants,
//! ensuring ineligible frames never block `upload_prefix`, `loop_step`, or `ScrollBlit`.

#![forbid(unsafe_code)]

use rune_motion::Vec2;

use crate::present::{
    CapturedLayer, ClipProvenance, FallbackPose, FallbackReason, LayerTraits, OpenRetainedCapture,
    PaintedCoverage, RetainedLayerSpec,
};
use crate::runtime::RuntimeCore;

/// Identity fallback pose used for stationary real scrollports whose `ScrollState` already bakes
/// the authoritative scroll offset directly into pass-through paint (never double-applying a
/// prior capture's relative `scroll_delta`).
pub(super) const IDENTITY_FALLBACK_POSE: FallbackPose = FallbackPose {
    translation: Vec2::ZERO,
    opacity: 1.0,
    scroll_delta: Vec2::ZERO,
    force_isolated: false,
    has_active_motion: false,
};

impl RuntimeCore {
    /// Returns `true` when a real scrollport (`node.scroll.is_some()`) has no active presenter
    /// scroll impulse or presenter-owned motion (its `ScrollState` already bakes the authoritative
    /// scroll offset directly into pass-through paint).
    #[inline]
    pub(super) fn retained_presenter_scroll_idle(&self, spec: &RetainedLayerSpec) -> bool {
        spec.scroll_impulse.is_none()
            && self
                .paint
                .present
                .as_deref()
                .is_none_or(|b| !b.fallback_pose_for(spec).has_active_motion)
    }

    /// Returns `true` when node `i` is a stationary, non-isolated, non-cached real scrollport
    /// with identity box pose and no active presenter scroll impulse or motion.
    pub(super) fn is_stationary_idle_scrollport(&self, i: usize, spec: &RetainedLayerSpec) -> bool {
        let Some(node) = self.tree.nodes.get(i) else {
            return false;
        };
        if node.vis_flags.cache()
            || node.scroll.is_none()
            || spec.scroll.is_none()
            || spec.translation != Vec2::ZERO
            || spec.translation_spring.is_some()
            || (spec.opacity - 1.0).abs() > 1e-4
            || spec.opacity_spring.is_some()
            || spec.force_isolated
            || spec.scroll_impulse.is_some()
        {
            return false;
        }
        self.paint.present.as_deref().is_none_or(|b| {
            let fp = b.fallback_pose_for(spec);
            fp.translation == Vec2::ZERO
                && (fp.opacity - 1.0).abs() <= 1e-4
                && !fp.force_isolated
                && !fp.has_active_motion
        })
    }

    /// Pre-paint check for whether `vp_idx`'s attached declarative `scroll_chrome` cannot certify
    /// on this frame (sharing the exact structural and ancestor checks of
    /// `try_build_armed_scroll_chrome`, plus unrevealed `Phase::Hidden` overlay bars).
    ///
    /// Letting stationary scrollports skip capture up front keeps `PaintKeep`, `upload_prefix`,
    /// `loop_step`, and `ScrollBlit` completely untouched on ineligible frames.
    pub(super) fn scroll_chrome_blocks_open(&self, vp_idx: usize) -> bool {
        let vp_node = &self.tree.nodes[vp_idx];
        let Some(driver) = vp_node
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.as_ref())
        else {
            return false;
        };
        let Some((snap, _)) = self.precheck_scroll_chrome_open(vp_idx, driver.as_ref()) else {
            return true;
        };
        if !snap.visible {
            let sp = &snap.spec;
            let len = sp.viewport_size[1] - sp.top_offset - 2.0 * sp.inset;
            let shows = sp.max_scroll[1].max(0.0) > 0.5 && len >= sp.min_thumb;
            if shows {
                return true;
            }
        }
        false
    }

    /// Pre-paint check for whether `vp_idx`'s scroll threshold observers cannot be certified at the
    /// live scroll offset (passing `None` for `require_unpinned` so sticky bounds evaluate at
    /// `st.offset` rather than the previous frame's stale `st.drawn`; sticky `preview_drawn_y`
    /// eligibility is already checked in `detect_subtree_traits`).
    fn scroll_threshold_blocks_open(&self, vp_idx: usize) -> bool {
        let node = &self.tree.nodes[vp_idx];
        let Some(sc) = node.scroll else {
            return false;
        };
        let Some(st) = self.scroll.scrolls.get(&node.id) else {
            return true;
        };
        if st.laid().is_some()
            || st.slack.height() != 0.0
            || st.slack.moving()
            || (sc.stick_bottom && st.pinned())
        {
            return true;
        }
        self.compute_viewport_threshold_bounds_at(vp_idx, st.max, st.offset, None)
            .is_err()
    }

    /// Routes an ineligible stationary scrollport directly to a zero-overscan pass-through
    /// `CapturedLayer::Fallback` (`BASE_CAPTURE_SLOT = 0`) before capture opens, returning `true`
    /// when handled.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_passthrough_ineligible_scrollport_open(
        &mut self,
        node_index: usize,
        spec: &RetainedLayerSpec,
        stationary_scrollport: bool,
        has_pose_blocking_descendants: bool,
        layer_depth: usize,
        duplicate_id: bool,
        detected: LayerTraits,
        early_fallback: Option<FallbackReason>,
        has_baked: bool,
    ) -> bool {
        let forced_retry = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.fallback_fresh_ids.iter().any(|&(id, _)| id == spec.id));
        let scroll_delta_zero = early_fallback.is_none()
            || self
                .paint
                .present
                .as_deref()
                .is_none_or(|b| b.fallback_pose_for(spec).scroll_delta == Vec2::ZERO);
        if !stationary_scrollport
            || has_baked
            || !scroll_delta_zero
            || !self.retained_presenter_scroll_idle(spec)
            || !(early_fallback.is_some()
                || forced_retry
                || has_pose_blocking_descendants
                || layer_depth > 0
                || self.scroll_chrome_blocks_open(node_index)
                || self.scroll_threshold_blocks_open(node_index))
        {
            return false;
        }
        let (traits, reason) = match early_fallback {
            Some(reason) => (detected, reason),
            None => (LayerTraits::SUPPORTED_2D, FallbackReason::StickyOverlap),
        };
        let bridge = self.ensure_present_bridge(false);
        bridge.frame_captures.push(CapturedLayer::Fallback {
            id: spec.id,
            traits,
            reason,
            pose: IDENTITY_FALLBACK_POSE,
            duplicate_id,
        });
        true
    }

    /// Returns `true` when a just-captured stationary scrollport failed post-paint `PoseOnly`
    /// invariants and should route to pass-through `Fallback` instead of `CapturedLayer::Eligible`.
    #[inline]
    pub(super) fn should_passthrough_ineligible_scrollport_close(
        &self,
        cap: &OpenRetainedCapture,
        cov: &PaintedCoverage,
    ) -> bool {
        cap.fixed_viewport_box
            && self.retained_presenter_scroll_idle(&cap.spec)
            && (cov.has_pose_blocking_descendants
                || cov.has_inner_layers_or_effects
                || cov.enclosing_layer_depth > 0
                || cov.clip_provenance != ClipProvenance::ProvenFixedRect)
    }

    /// Returns `true` when any pass-through scrollport fallback in `bridge.frame_captures` belongs
    /// to a structural vertical `virtual_rows` viewport whose OWN virtual list still has deferred
    /// overscan fill in flight (scoping same-gesture rearm strictly to that owning viewport).
    pub(super) fn passthrough_scrollport_virtual_filling(
        &self,
        bridge: &crate::present::PresentBridge,
    ) -> bool {
        for cap in &bridge.frame_captures {
            let CapturedLayer::Fallback { id, traits, .. } = cap else {
                continue;
            };
            if !traits.is_eligible() {
                continue;
            }
            for (idx, node) in self.tree.nodes.iter().enumerate() {
                let matches_id = node
                    .cold
                    .get()
                    .and_then(|c| c.retained_layer.as_deref())
                    .is_some_and(|s| s.id == *id);
                if matches_id
                    && let Ok(Some((_, v))) = self.structural_virtual_list_for_viewport(idx)
                    && v.has_deferred_overscan_fill()
                {
                    return true;
                }
            }
        }
        false
    }

    /// Returns `true` when any eligible pass-through scrollport fallback in `bridge.frame_captures`
    /// owns a vertical overlay `scroll_chrome` that is genuinely mid-reveal (active fade-in
    /// animation, or certified `Phase::Hidden` transitioning on an active wheel/ease gesture) —
    /// excluding permanently incompatible bars (2-axis `scroll-bar-x`, arrow buttons, user
    /// `on_scroll_offset`, non-native styles) and settled hidden bars.
    fn passthrough_scrollport_scroll_chrome_revealing(
        &self,
        bridge: &crate::present::PresentBridge,
    ) -> bool {
        let now = self.now_clock();
        for cap in &bridge.frame_captures {
            let CapturedLayer::Fallback { id, traits, .. } = cap else {
                continue;
            };
            if !traits.is_eligible() {
                continue;
            }
            for (idx, node) in self.tree.nodes.iter().enumerate() {
                let matches_id = node
                    .cold
                    .get()
                    .and_then(|c| c.retained_layer.as_deref())
                    .is_some_and(|s| s.id == *id);
                if !matches_id
                    || node.scroll.is_none()
                    || node.hidden()
                    || node.inert()
                    || self.subtree_exiting(idx)
                    || node
                        .handlers
                        .get()
                        .is_some_and(|h| h.on_scroll_offset.is_some())
                {
                    continue;
                }
                let Some(driver) = node
                    .cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .and_then(|r| r.scroll_chrome.as_ref())
                else {
                    continue;
                };
                let Some(st) = self.scroll.scrolls.get(&node.id) else {
                    continue;
                };
                if st.slack.height().abs() > 1e-5 {
                    continue;
                }
                if let Some(outer_idx) = node.parent() {
                    let mut permanent_block = false;
                    for j in (outer_idx + 1)..self.tree.nodes.len() {
                        if !self.is_descendant_of(j, outer_idx) {
                            break;
                        }
                        let key = self.tree.nodes[j].key.as_deref();
                        if (self.tree.nodes[j].parent() == Some(outer_idx)
                            && key == Some("scroll-bar-x"))
                            || matches!(key, Some("arrow-start" | "arrow-end"))
                        {
                            permanent_block = true;
                            break;
                        }
                    }
                    if permanent_block {
                        continue;
                    }
                }
                let animating = self.scroll_chrome_animating(idx);
                let scrolling =
                    st.mode.wheel().is_some() || self.scroll.wheel_active_phased(now);
                if !animating && !scrolling {
                    continue;
                }
                match driver.snapshot_vertical_native(now) {
                    Some(_) if animating => return true,
                    Some(snap) if !snap.visible && snap.overlay && scrolling => {
                        let sp = &snap.spec;
                        let len = sp.viewport_size[1] - sp.top_offset - 2.0 * sp.inset;
                        if sp.max_scroll[1].max(0.0) > 0.5 && len >= sp.min_thumb {
                            return true;
                        }
                    }
                    None if animating => return true,
                    _ => {}
                }
            }
        }
        false
    }

    /// Returns `true` when any eligible pass-through scrollport fallback in `bridge.frame_captures`
    /// was declined only because a Phase-A vertical `.sticky_top` descendant is currently clamped
    /// (or its overlay `scroll_chrome` is transiently revealing), preserving pending
    /// `same_gesture_rearm` so `PoseOnly` re-arms immediately once settled.
    pub(super) fn passthrough_scrollport_sticky_clamped(
        &self,
        bridge: &crate::present::PresentBridge,
    ) -> bool {
        if self.passthrough_scrollport_scroll_chrome_revealing(bridge) {
            return true;
        }
        if !self.tree.has_sticky {
            return false;
        }
        for cap in &bridge.frame_captures {
            let CapturedLayer::Fallback { id, traits, .. } = cap else {
                continue;
            };
            if !traits.is_eligible() {
                continue;
            }
            for (idx, node) in self.tree.nodes.iter().enumerate() {
                let matches_id = node
                    .cold
                    .get()
                    .and_then(|c| c.retained_layer.as_deref())
                    .is_some_and(|s| s.id == *id);
                if !matches_id || node.scroll.is_none() || !node.scroll_axes.y() || node.scroll_axes.x() {
                    continue;
                }
                let Some(st) = self.scroll.scrolls.get(&node.id) else {
                    continue;
                };
                let drawn_y = match st.drawn {
                    crate::runtime::PixelHold::Unseen => None,
                    _ => Some(st.drawn.y()),
                };
                for j in (idx + 1)..self.tree.nodes.len() {
                    if !self.is_descendant_of(j, idx) {
                        break;
                    }
                    let dn = &self.tree.nodes[j];
                    if dn.sticky.is_none() || dn.hidden() {
                        continue;
                    }
                    if matches!(
                        self.sticky_top_phase_for_node(idx, j, st.offset, drawn_y),
                        Ok(crate::runtime::scroll::sticky::StickyTopPhase::Clamped)
                    ) {
                        return true;
                    }
                }
            }
        }
        false
    }
}
