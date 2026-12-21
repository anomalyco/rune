//! Zero-penalty pass-through checks for stationary scrollports that fail `PoseOnly` invariants,
//! ensuring ineligible frames never block `upload_prefix`, `loop_step`, or `ScrollBlit`.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use rune_motion::{Vec2, prop};

use super::keep::CloseIneligibleMemo;
use super::virtual_window::auto_retained_layer_id;
use super::wheel_pose::guard::{IMMEDIATE_ARM_BLOCK_ANIM_SOURCES, pose_blocking_anim_sources};
use super::{stick_bottom_blocks_pose, stick_bottom_eval_y};
use crate::present::{
    CapturedLayer, ClipProvenance, FallbackPose, FallbackReason, LayerTraits, OpenRetainedCapture,
    PaintedCoverage, RetainedLayerId, RetainedLayerSpec,
};
use crate::runtime::motion::props::{P_ROTATE_X, P_ROTATE_Y};
use crate::runtime::{AnimSource, RuntimeCore};

mod cold;

/// Identity fallback pose used for stationary real scrollports whose `ScrollState` already bakes
/// the authoritative scroll offset directly into pass-through paint (never double-applying a
/// prior capture's relative `scroll_delta`).
#[doc(hidden)] pub const IDENTITY_FALLBACK_POSE: FallbackPose = FallbackPose {
    translation: Vec2::ZERO,
    opacity: 1.0,
    scroll_delta: Vec2::ZERO,
    force_isolated: false,
    has_active_motion: false,
};

#[inline]
pub(super) fn has_close_ineligible_memo(rt: &RuntimeCore, id: RetainedLayerId) -> bool {
    rt.paint
        .keep
        .get()
        .is_some_and(|k| k.retained.close_ineligible.iter().flatten().any(|m| m.id == id))
}

#[inline]
fn viewport_or_ancestor_frame_moving(rt: &RuntimeCore, node_index: usize) -> bool {
    let store = rt.scene.store();
    let mut cur = Some(node_index);
    while let Some(idx) = cur {
        let Some(node) = rt.tree.nodes.get(idx) else {
            break;
        };
        if store.is_moving(node.id, prop::FRAME) {
            return true;
        }
        cur = node.parent();
    }
    false
}

/// Returns `true` when active `PoseOnly`-blocking motion (a strict subset of
/// `prepare_pose_arm_staging`'s `IMMEDIATE_ARM_BLOCK_ANIM_SOURCES` veto) ensures a stationary
/// scrollport cannot arm on this frame, avoiding doomed speculative overscan captures and
/// `RetainedRetry` second passes.
///
/// `step_motion` syncs `AnimSource::LIVE` into `motion.anim_sources()` right before `build()`,
/// while `AnimSource::TRACKS` is gated on `tracks_moving` so the exact settle frame never stays
/// blocked on a prior-frame bit. Current-frame `live_size_springs` and moving `prop::FRAME` tracks
/// on `node_index` or its ancestors are also checked directly (catching frame 1 of panel/layout
/// springs without suppressing unrelated descendant or sibling tracks unless `close_ineligible_memo`
/// was just evicted).
#[inline]
fn pose_arm_motion_blocks_open(
    rt: &RuntimeCore,
    node_index: usize,
    evicted_close_memo: bool,
) -> bool {
    if rt.time_scale <= 0.0 {
        return false;
    }
    let store = rt.scene.store();
    let tracks_moving = store.running() && store.waiting_until().is_none();
    if tracks_moving
        && (rt.frame.live_size_springs || viewport_or_ancestor_frame_moving(rt, node_index))
    {
        return true;
    }
    let needed = if evicted_close_memo && tracks_moving {
        IMMEDIATE_ARM_BLOCK_ANIM_SOURCES
    } else {
        AnimSource::LIVE
    };
    let raw_sources = rt.motion.anim_sources();
    if (raw_sources & needed) == 0 {
        return false;
    }
    let now_clock = rt.now_clock();
    let chrome_fade =
        evicted_close_memo && tracks_moving && (raw_sources & AnimSource::TRACKS) != 0 && {
        let vp_id = rt.tree.nodes.get(node_index).map(|n| n.id);
        let armed_or_single = rt.paint.present.as_deref().and_then(|b| {
            let vp_id = vp_id?;
            b.pose_state()
                .armed_or_pending()
                .filter(|a| a.root_node == vp_id)
                .and_then(|a| a.scroll_chrome)
                .or_else(|| {
                    (b.contents.len() == 1 && b.contents[0].root_node == vp_id)
                        .then(|| b.contents[0].scroll_chrome)
                        .flatten()
                })
        });
        armed_or_single.is_some_and(|c| rt.only_chrome_opacity_tracks_active(c))
            || super::chrome::fade::only_viewport_chrome_opacity_tracks_active(
                rt, node_index, now_clock,
            )
    };
    let blocking = pose_blocking_anim_sources(rt, now_clock, chrome_fade, true)
        & IMMEDIATE_ARM_BLOCK_ANIM_SOURCES;
    (blocking & needed) != 0
}

impl PaintRetainedPassthroughCoreExt for RuntimeCore {
    /// Returns `true` when a real scrollport (`node.scroll.is_some()`) has no active presenter
    /// scroll impulse or presenter-owned motion (its `ScrollState` already bakes the authoritative
    /// scroll offset directly into pass-through paint).
    #[inline]
    fn retained_presenter_scroll_idle(&self, spec: &RetainedLayerSpec) -> bool {
        spec.scroll_impulse.is_none()
            && self
                .paint
                .present
                .as_deref()
                .is_none_or(|b| !b.fallback_pose_for(spec).has_active_motion)
    }

    /// Returns `true` when node `i` is a stationary, non-isolated, non-cached real scrollport
    /// with identity box pose and no active presenter scroll impulse or motion.
    fn is_stationary_idle_scrollport(&self, i: usize, spec: &RetainedLayerSpec) -> bool {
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
    fn scroll_chrome_blocks_open(&self, vp_idx: usize) -> bool {
        let vp_node = &self.tree.nodes[vp_idx];
        let Some(driver) = vp_node
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.as_ref())
        else {
            return false;
        };
        let Some((snap, pre)) = self.precheck_scroll_chrome_open(vp_idx, driver.as_ref()) else {
            return true;
        };
        if !snap.visible && !pre.lazy_transparent && super::chrome::fade::chrome_spec_shows(&snap.spec) {
            return true;
        }
        false
    }

    /// Pre-paint check for whether `vp_idx`'s scroll threshold observers cannot be certified at
    /// open (passing `None` for `require_unpinned` so sticky bounds evaluate at the candidate
    /// offset rather than the previous frame's stale `st.drawn`; sticky `preview_drawn_y`
    /// eligibility is already checked in `detect_subtree_traits`).
    ///
    /// For `stick_bottom` viewports with an active `WheelEase`, evaluates `stick_bottom_eval_y`
    /// (failing closed on pinned, slack, `ends_at_end()`, or non-finite targets/bounds); close-time
    /// `compute_viewport_threshold_bounds` and arm-time `verify_viewport_observers_reported_at`
    /// stay anchored to live `st.offset` so threshold observer crossings cannot be skipped.
    fn scroll_threshold_blocks_open(&self, vp_idx: usize) -> bool {
        let node = &self.tree.nodes[vp_idx];
        let Some(sc) = node.scroll else {
            return false;
        };
        let Some(st) = self.scroll.scrolls.get(&node.id) else {
            return true;
        };
        if st.laid().is_some() || st.slack.height() != 0.0 || st.slack.moving() {
            return true;
        }
        let eval_y = if sc.stick_bottom {
            if stick_bottom_blocks_pose(st) {
                return true;
            }
            let Some(y) = stick_bottom_eval_y(st) else {
                return true;
            };
            y
        } else {
            st.offset
        };
        self.compute_viewport_threshold_bounds_at(vp_idx, st.max, eval_y, None)
            .is_err()
    }

    /// Environment fingerprint for `vp_idx` covering DPI scale, viewport, viewport root
    /// `(id, epoch, target)`, tree-wide ordering/flight/blur flags (plus `layer_order_gen` when
    /// lifted anchors or `paint_order` are active), each ancestor's `id`, `target`, live scene
    /// tracks, and layer-opening visual properties (excluding ancestor epochs so unrelated sibling
    /// commits keep the memo live), and any attached `ScrollChromeDriver` spec + chrome-bar
    /// transient state (lifted/exiting/gliding/motion).
    fn close_ineligible_memo_env(&self, vp_idx: usize) -> u64 { cold::close_ineligible_memo_env(self, vp_idx) }

    /// Scrollport-scoped structural digest for `vp_idx` combining `scrollport_scoped_digest`
    /// (parent inherited paint state, ancestor `NodeId` chain, and mounted descendant
    /// `(id, epoch)` pairs), descendant layout targets / relative lifted-anchor offsets, and (when
    /// attached) sibling `scroll-bar` chrome subtrees (including position relative to `vp_idx` and
    /// key tag) so unrelated sibling commits preserve `close_ineligible_memo` across `nodes_gen`
    /// bumps.
    fn close_ineligible_memo_digest(&self, vp_idx: usize) -> u64 { cold::close_ineligible_memo_digest(self, vp_idx) }

    /// Returns the cached close-time fallback `(traits, reason)` if `id` previously fell back at
    /// close for a structural/inner-layer reason on the same viewport span and matching
    /// scrollport-scoped `(env, digest)` (taking an O(depth) check while `nodes_gen` is unchanged
    /// and verifying the subtree digest across unrelated commits; automatically expiring once the
    /// user scrolls a full viewport past an offending row so `PoseOnly` can re-admit).
    #[inline]
    fn close_ineligible_memo(
        &mut self,
        id: RetainedLayerId,
        baked_offset: Vec2,
        node_index: usize,
    ) -> Option<(LayerTraits, FallbackReason)> {
        let viewport_bits = [self.viewport.0.to_bits(), self.viewport.1.to_bits()];
        let nodes_gen = self.tree.nodes_gen();
        let slot_idx = self
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .position(|s| {
                s.is_some_and(|m| {
                    m.id == id
                        && m.viewport_bits == viewport_bits
                        && (baked_offset.x - m.scroll_offset[0]).abs() < m.half_span[0]
                        && (baked_offset.y - m.scroll_offset[1]).abs() < m.half_span[1]
                })
            })?;
        let m = self.paint.keep.or_init().retained.close_ineligible[slot_idx]?;
        let saved = self.close_memo_digest_for(id);
        if let Some((saved_env, saved_digest)) = saved {
            let cur_env = self.close_ineligible_memo_env(node_index);
            if saved_env != cur_env
                || (m.nodes_gen != nodes_gen
                    && saved_digest != self.close_ineligible_memo_digest(node_index))
            {
                self.paint.keep.or_insert().retained.close_ineligible[slot_idx] = None;
                self.clear_close_memo_digest(id);
                self.clear_chrome_memo_key(id);
                return None;
            }
            if m.nodes_gen != nodes_gen && let Some(entry) = &mut self.paint.keep.or_insert().retained.close_ineligible[slot_idx] {
                entry.nodes_gen = nodes_gen;
                entry.flags = super::fallback::traits::MEMO_FLAG_UNSCANNED;
            }
        } else if m.nodes_gen != nodes_gen {
            return None;
        }
        if let Some(saved_key) = self.chrome_memo_key_for(id)
            && saved_key != self.scroll_chrome_memo_key(node_index)
        {
            for slot in &mut self.paint.keep.or_insert().retained.close_ineligible {
                if slot.is_some_and(|e| e.id == id) {
                    *slot = None;
                }
            }
            self.clear_close_memo_digest(id);
            self.clear_chrome_memo_key(id);
            return None;
        }
        Some((m.traits, m.reason))
    }

    /// Memoizes a close-time structural/inner-layer fallback for `id` bounded to `viewport_bits`
    /// and `(scroll_offset, half_span)` so subsequent frames in the same viewport span route
    /// directly to open-time zero-overscan pass-through (`BASE_CAPTURE_SLOT = 0`), while
    /// scrolling a full viewport away re-probes `PoseOnly`. Callers with a viewport node index
    /// follow with `record_close_memo_digest` so unrelated sibling commits preserve the memo.
    fn record_close_ineligible_memo(
        &mut self,
        id: RetainedLayerId,
        scroll_offset: [f32; 2],
        half_span: [f32; 2],
        traits: LayerTraits,
        reason: FallbackReason,
    ) {
        self.clear_close_memo_digest(id);
        self.clear_chrome_memo_key(id);
        let viewport_bits = [self.viewport.0.to_bits(), self.viewport.1.to_bits()];
        let nodes_gen = self.tree.nodes_gen();
        let entry = Some(CloseIneligibleMemo {
            id,
            viewport_bits,
            nodes_gen,
            scroll_offset,
            half_span,
            traits,
            reason,
            flags: super::fallback::traits::MEMO_FLAG_UNSCANNED,
        });
        let stale_slot = self
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .position(|s| {
                s.is_none_or(|e| {
                    e.viewport_bits != viewport_bits
                        || (e.nodes_gen != nodes_gen && self.close_memo_digest_for(e.id).is_none())
                })
            });
        let evicted_id = {
            let slots = &mut self.paint.keep.or_insert().retained.close_ineligible;
            if let Some(slot) = slots.iter_mut().find(|s| s.is_some_and(|e| e.id == id)) {
                *slot = entry;
                None
            } else if let Some(pos) = stale_slot {
                let prev = slots[pos].map(|e| e.id);
                slots[pos] = entry;
                prev
            } else {
                let prev = slots[0].map(|e| e.id);
                slots.rotate_left(1);
                slots[slots.len() - 1] = entry;
                prev
            }
        };
        if let Some(evicted) = evicted_id {
            self.clear_close_memo_digest(evicted);
            self.clear_chrome_memo_key(evicted);
        }
    }

    /// Returns `true` when any node in `root_idx`'s subtree has transient opacity/blur/presence
    /// or retreating-shadow motion that could emit an inner `Kind::Layer` only temporarily without
    /// changing `(commit_gen, nodes_gen)`.
    fn subtree_has_transient_layer_motion(&self, root_idx: usize) -> bool {
        let active_scene = self.scene.store().active_len() > 0;
        let n_nodes = self.tree.nodes.len();
        for j in root_idx..n_nodes {
            if j > root_idx && self.tree.nodes[j].parent().is_none_or(|p| p < root_idx) {
                break;
            }
            let id = self.tree.nodes[j].id;
            if self.motion.has_retreating_shadows(id) {
                return true;
            }
            if active_scene {
                let store = self.scene.store();
                if store.is_animating(id, prop::OPACITY)
                    || store.is_animating(id, prop::BLUR)
                    || store.is_animating(id, prop::PRESENCE)
                    || store.is_animating(id, prop::PRESENCE_OPACITY)
                    || store.is_animating(id, P_ROTATE_X)
                    || store.is_animating(id, P_ROTATE_Y)
                {
                    return true;
                }
            }
        }
        false
    }

    /// Routes an ineligible stationary scrollport directly to a zero-overscan pass-through
    /// `CapturedLayer::Fallback` (`BASE_CAPTURE_SLOT = 0`) before capture opens, returning `true`
    /// when handled.
    #[allow(clippy::too_many_arguments)]
    fn try_passthrough_ineligible_scrollport_open(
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
        close_memo: Option<(LayerTraits, FallbackReason)>,
        evicted_close_memo: bool,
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
        {
            return false;
        }
        let structurally_blocked = early_fallback.is_some()
            || close_memo.is_some()
            || forced_retry
            || has_pose_blocking_descendants
            || layer_depth > 0;
        let motion_blocks = !structurally_blocked
            && pose_arm_motion_blocks_open(self, node_index, evicted_close_memo);
        if !structurally_blocked
            && !motion_blocks
            && !self.scroll_chrome_blocks_open(node_index)
            && !self.scroll_threshold_blocks_open(node_index)
        {
            return false;
        }
        let (traits, reason) = match early_fallback {
            Some(reason) => (detected, reason),
            None => close_memo.unwrap_or((
                LayerTraits::SUPPORTED_2D,
                if motion_blocks {
                    FallbackReason::LiveReflow
                } else {
                    FallbackReason::StickyOverlap
                },
            )),
        };
        let bridge = self.ensure_present_bridge_inner(false);
        bridge.frame_captures.push(CapturedLayer::Fallback {
            id: spec.id,
            traits,
            reason,
            pose: IDENTITY_FALLBACK_POSE,
            duplicate_id,
        });
        true
    }

    /// Finalizes a close-time fallback for a stationary idle scrollport (`IDENTITY_FALLBACK_POSE`,
    /// `dx_px == 0, dy_px == 0`), optionally memoizing structural ineligibility on
    /// `(commit_gen, nodes_gen)` and re-tagging unclipped interior `ACTIVE_CAPTURE_SLOT` records
    /// back to `BASE_CAPTURE_SLOT` with `rec.keep = true` instead of wiping `PaintKeep`.
    fn close_passthrough_ineligible_scrollport(
        &mut self,
        cap: OpenRetainedCapture,
        traits: LayerTraits,
        reason: FallbackReason,
        memoize: bool,
    ) {
        if cap.cycles_active {
            // Fail closed: `apply_retained_fallback` re-clips in place without running
            // `apply_retained_cycle_shifts` / `retained_slide_slice_safe`, so a newly recorded
            // `SlideKind::Counter` (whose `outer[0]` was `NO_CLIP`) could bleed outside
            // `eff_clip_px` on later `loop_step` ticks if `retained_conflict` were suppressed.
            self.paint.keep.or_insert().cycles.end_retained_capture(false);
        }
        let node_index = cap.node_index;
        if memoize && !self.subtree_has_transient_layer_motion(node_index) {
            let cur_scroll = self.baked_scroll_offset_for_capture(cap.root_node, &cap.spec);
            let half_span = [cap.base_bounds.w.max(1.0), cap.base_bounds.h.max(1.0)];
            let memo_env = self.close_ineligible_memo_env(node_index);
            let memo_digest = self.close_ineligible_memo_digest(node_index);
            self.record_close_ineligible_memo(cap.spec.id, [cur_scroll.x, cur_scroll.y], half_span, traits, reason);
            super::fallback::traits::set_close_ineligible_memo_flags(self, cap.spec.id, node_index);
            self.record_close_memo_digest(cap.spec.id, memo_env, memo_digest);
        }
        let inst_len_before = self.instances.len();
        let hits_before = [
            self.hit.hits.len(),
            self.hit.wheel_hits.len(),
            self.hit.overlay_hits.len(),
            self.hit.help_hits.len(),
            self.hit.drop_hits.len(),
        ];
        let s = cap.dpi_scale;
        let eff_clip_px = [
            cap.outer_clip_px[0].max((cap.base_bounds.x * s).round()),
            cap.outer_clip_px[1].max((cap.base_bounds.y * s).round()),
            cap.outer_clip_px[2].min((cap.base_bounds.right() * s).round()),
            cap.outer_clip_px[3].min((cap.base_bounds.bottom() * s).round()),
        ];
        let early_fallback_none = cap.early_fallback.is_none();
        self.apply_retained_fallback(cap, traits, reason);
        self.retag_stationary_passthrough_keep(
            node_index,
            s,
            eff_clip_px,
            inst_len_before,
            hits_before,
            early_fallback_none,
        );
    }

    /// Re-tags unclipped strictly-interior `ACTIVE_CAPTURE_SLOT` descendants back to
    /// `BASE_CAPTURE_SLOT` while preserving `rec.keep = true`, leaving clipped, straddling,
    /// inner-clip/layer, hit-shifted, or unpainted nodes fail-closed (`rec.keep = false`).
    #[allow(clippy::too_many_arguments)]
    fn retag_stationary_passthrough_keep(&mut self, node_index: usize, s: f32, eff_clip_px: [f32; 4], inst_len_before: usize, hits_before: [usize; 5], early_fallback_none: bool) {
        cold::retag_stationary_passthrough_keep(self, cold::RetagArgs { node_index, s, eff_clip_px, inst_len_before, hits_before, early_fallback_none });
    }

    /// Returns `true` when a just-captured stationary scrollport failed post-paint `PoseOnly`
    /// invariants and should route to pass-through `Fallback` instead of `CapturedLayer::Eligible`.
    #[inline]
    fn should_passthrough_ineligible_scrollport_close(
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
    fn passthrough_scrollport_virtual_filling(&self, bridge: &crate::present::PresentBridge) -> bool { cold::passthrough_scrollport_virtual_filling(self, bridge) }

    /// Returns `true` when any eligible pass-through scrollport fallback in `bridge.frame_captures`
    /// owns a vertical overlay `scroll_chrome` that is genuinely mid-reveal (active fade-in
    /// animation, or certified `Phase::Hidden` transitioning on an active wheel/ease gesture) —
    /// excluding permanently incompatible bars (2-axis `scroll-bar-x`, arrow buttons, user
    /// `on_scroll_offset`, non-native styles) and settled hidden bars.
    fn passthrough_scrollport_scroll_chrome_revealing(&self, bridge: &crate::present::PresentBridge) -> bool { cold::passthrough_scrollport_scroll_chrome_revealing(self, bridge) }

    /// Returns `true` when any eligible pass-through scrollport fallback in `bridge.frame_captures`
    /// was declined only because a Phase-A vertical `.sticky_top` descendant is currently clamped
    /// (or its overlay `scroll_chrome` is transiently revealing), preserving pending
    /// `same_gesture_rearm` so `PoseOnly` re-arms immediately once settled.
    fn passthrough_scrollport_sticky_clamped(&self, bridge: &crate::present::PresentBridge) -> bool { cold::passthrough_scrollport_sticky_clamped(self, bridge) }

    #[inline]
    fn retained_hints(&self) -> RuntimeRetainedHints {
        let _scope = self.host.companion.scope(self.commit.commit_gen());
        crate::runtime_slot(|| std::cell::Cell::new(RuntimeRetainedHints::default()), None).borrow().get()
    }

    #[inline]
    fn update_retained_hints(&self, f: impl FnOnce(&mut RuntimeRetainedHints)) {
        let _scope = self.host.companion.scope(self.commit.commit_gen());
        let slot = crate::runtime_slot(|| std::cell::Cell::new(RuntimeRetainedHints::default()), None);
        let mut h = slot.borrow().get();
        f(&mut h);
        slot.borrow().set(h);
    }

    #[inline]
    fn note_lazy_pose_arm_viewport(&self, viewport: Option<rune_motion::NodeId>) {
        self.update_retained_hints(|h| h.lazy_arm_viewport = viewport);
    }

    #[inline]
    fn lazy_pose_arm_viewport(&self) -> Option<rune_motion::NodeId> {
        super::latch::used().then(|| self.paint.present.as_ref().and_then(|_| self.retained_hints().lazy_arm_viewport)).flatten()
    }

    #[inline]
    fn auto_pose_viewport(&self) -> Option<rune_motion::NodeId> {
        (!crate::runtime::paint::spatial::spatial_nodes_enabled()
            && (self.tree.has_retained_layer || self.paint.present.is_some()))
        .then(|| self.retained_hints().auto_pose_viewport)
        .flatten()
    }

    /// Returns the explicit or active implicit auto-pose `RetainedLayerId` for node `idx`.
    #[inline]
    fn node_retained_layer_id(&self, idx: usize) -> Option<RetainedLayerId> {
        let node = self.tree.nodes.get(idx)?;
        node.cold
            .get()
            .and_then(|c| c.retained_layer.as_deref())
            .map(|s| s.id)
            .or_else(|| (self.auto_pose_viewport() == Some(node.id)).then(|| auto_retained_layer_id(node.id)))
    }

    fn record_chrome_memo_key(&self, id: RetainedLayerId, key: u64) {
        self.update_retained_hints(|h| {
            if let Some(s) = h.chrome_memo_keys.iter_mut().find(|e| e.is_some_and(|(i, _)| i == id))
            {
                *s = Some((id, key));
            } else if let Some(s) = h.chrome_memo_keys.iter_mut().find(|e| e.is_none()) {
                *s = Some((id, key));
            } else {
                h.chrome_memo_keys.rotate_left(1);
                h.chrome_memo_keys[3] = Some((id, key));
            }
        });
    }

    #[inline]
    fn chrome_memo_key_for(&self, id: RetainedLayerId) -> Option<u64> {
        self.retained_hints()
            .chrome_memo_keys
            .into_iter()
            .flatten()
            .find_map(|(i, k)| (i == id).then_some(k))
    }

    #[inline]
    fn clear_chrome_memo_key(&self, id: RetainedLayerId) {
        self.update_retained_hints(|h| {
            h.chrome_memo_keys.iter_mut().for_each(|s| if s.is_some_and(|(i, _)| i == id) { *s = None; });
        });
    }

    fn record_close_memo_digest(&self, id: RetainedLayerId, env: u64, digest: u64) {
        self.update_retained_hints(|h| {
            if let Some(s) = h
                .close_memo_digests
                .iter_mut()
                .find(|e| e.is_some_and(|(i, _, _)| i == id))
            {
                *s = Some((id, env, digest));
            } else if let Some(s) = h.close_memo_digests.iter_mut().find(|e| e.is_none()) {
                *s = Some((id, env, digest));
            } else {
                h.close_memo_digests.rotate_left(1);
                h.close_memo_digests[3] = Some((id, env, digest));
            }
        });
    }

    #[inline]
    fn close_memo_digest_for(&self, id: RetainedLayerId) -> Option<(u64, u64)> {
        self.retained_hints()
            .close_memo_digests
            .into_iter()
            .flatten()
            .find_map(|(i, env, digest)| (i == id).then_some((env, digest)))
    }

    #[inline]
    fn clear_close_memo_digest(&self, id: RetainedLayerId) {
        self.update_retained_hints(|h| {
            h.close_memo_digests.iter_mut().for_each(|s| {
                if s.is_some_and(|(i, _, _)| i == id) {
                    *s = None;
                }
            });
        });
    }

    /// Classifies why `viewport_id` currently has no armed GPU pose layer.
    fn classify_unarmed_pose_subreason(&self, viewport_id: rune_motion::NodeId, can_lazy_arm: bool) -> rune_present::PoseNoArmedReason { cold::classify_unarmed_pose_subreason(self, viewport_id, can_lazy_arm) }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedPassthroughCoreExt {
    fn retained_presenter_scroll_idle(&self, spec: &RetainedLayerSpec) -> bool;
    fn is_stationary_idle_scrollport(&self, i: usize, spec: &RetainedLayerSpec) -> bool;
    fn scroll_chrome_blocks_open(&self, vp_idx: usize) -> bool;
    fn scroll_threshold_blocks_open(&self, vp_idx: usize) -> bool;
    fn close_ineligible_memo_env(&self, vp_idx: usize) -> u64;
    fn close_ineligible_memo_digest(&self, vp_idx: usize) -> u64;
    fn close_ineligible_memo(&mut self, id: RetainedLayerId, baked_offset: Vec2, node_index: usize) -> Option<(LayerTraits, FallbackReason)>;
    fn record_close_ineligible_memo(&mut self, id: RetainedLayerId, scroll_offset: [f32; 2], half_span: [f32; 2], traits: LayerTraits, reason: FallbackReason);
    fn subtree_has_transient_layer_motion(&self, root_idx: usize) -> bool;
    fn try_passthrough_ineligible_scrollport_open(&mut self, node_index: usize, spec: &RetainedLayerSpec, stationary_scrollport: bool, has_pose_blocking_descendants: bool, layer_depth: usize, duplicate_id: bool, detected: LayerTraits, early_fallback: Option<FallbackReason>, has_baked: bool, close_memo: Option<(LayerTraits, FallbackReason)>, evicted_close_memo: bool) -> bool;
    fn close_passthrough_ineligible_scrollport(&mut self, cap: OpenRetainedCapture, traits: LayerTraits, reason: FallbackReason, memoize: bool);
    fn retag_stationary_passthrough_keep(&mut self, node_index: usize, s: f32, eff_clip_px: [f32; 4], inst_len_before: usize, hits_before: [usize; 5], early_fallback_none: bool);
    fn should_passthrough_ineligible_scrollport_close(&self, cap: &OpenRetainedCapture, cov: &PaintedCoverage) -> bool;
    fn passthrough_scrollport_virtual_filling(&self, bridge: &crate::present::PresentBridge) -> bool;
    fn passthrough_scrollport_scroll_chrome_revealing(&self, bridge: &crate::present::PresentBridge) -> bool;
    fn passthrough_scrollport_sticky_clamped(&self, bridge: &crate::present::PresentBridge) -> bool;
    fn retained_hints(&self) -> RuntimeRetainedHints;
    fn update_retained_hints(&self, f: impl FnOnce(&mut RuntimeRetainedHints));
    fn note_lazy_pose_arm_viewport(&self, viewport: Option<rune_motion::NodeId>);
    fn lazy_pose_arm_viewport(&self) -> Option<rune_motion::NodeId>;
    fn auto_pose_viewport(&self) -> Option<rune_motion::NodeId>;
    fn node_retained_layer_id(&self, idx: usize) -> Option<RetainedLayerId>;
    fn record_chrome_memo_key(&self, id: RetainedLayerId, key: u64);
    fn chrome_memo_key_for(&self, id: RetainedLayerId) -> Option<u64>;
    fn clear_chrome_memo_key(&self, id: RetainedLayerId);
    fn record_close_memo_digest(&self, id: RetainedLayerId, env: u64, digest: u64);
    fn close_memo_digest_for(&self, id: RetainedLayerId) -> Option<(u64, u64)>;
    fn clear_close_memo_digest(&self, id: RetainedLayerId);
    fn classify_unarmed_pose_subreason(&self, viewport_id: rune_motion::NodeId, can_lazy_arm: bool) -> rune_present::PoseNoArmedReason;
}

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct RuntimeRetainedHints {
    #[doc(hidden)] pub lazy_arm_viewport: Option<rune_motion::NodeId>,
    #[doc(hidden)] pub auto_pose_viewport: Option<rune_motion::NodeId>,
    #[doc(hidden)] pub auto_pose_set_tree_flag: bool,
    #[doc(hidden)] pub auto_pose_commit_gen: u64,
    #[doc(hidden)] pub auto_pose_nodes_gen: u64,
    #[doc(hidden)] pub lazy_arm_chrome: Option<(u32, u32, u32)>,
    chrome_memo_keys: [Option<(RetainedLayerId, u64)>; 4],
    close_memo_digests: [Option<(RetainedLayerId, u64, u64)>; 4],
}
