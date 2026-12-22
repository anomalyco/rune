//! Fast-path `apply` loop for pure static `CommitKind::Relayout` commits.
//!
//! When a viewport resize lays out the exact previous tree with zero active or dormant animation
//! store tracks, zero materialized scene nodes, zero growth/virtual/matched/loop/live/reveal
//! state, and zero per-node transform or visual-channel overrides, every non-frame probe in
//! [`RuntimeCore::apply`] (trailing/vertical ride, transition, radius, opacity, offset, group
//! opacity, scale, rotation, and visual channels) is a guaranteed no-op. This loop skips
//! unmarked subtrees via `dirty_anc_gen` and emits a single
//! `Scene::set_frame(id, scene_rect, LayoutAnim::INSTANT)` per visited node, returning `None` when
//! every node completed on the fast path or `Some(slot)` where the general loop must resume.

#![forbid(unsafe_code)]

use super::*;

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static PURE_STATIC_RELAYOUT_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static PURE_STATIC_RELAYOUT_FALLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static FORCE_GENERAL_RELAYOUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Counts commits where `apply_pure_static_relayout` completed the entire tree.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn count_pure_static_relayouts<R>(f: impl FnOnce() -> R) -> (R, usize) {
    PURE_STATIC_RELAYOUT_HITS.with(|c| c.set(0));
    (f(), PURE_STATIC_RELAYOUT_HITS.with(std::cell::Cell::get))
}

/// Counts commits where `apply_pure_static_relayout` entered and returned early to the general
/// loop on a per-node guard.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn count_pure_static_relayout_fallbacks<R>(f: impl FnOnce() -> R) -> (R, usize) {
    PURE_STATIC_RELAYOUT_FALLBACKS.with(|c| c.set(0));
    (f(), PURE_STATIC_RELAYOUT_FALLBACKS.with(std::cell::Cell::get))
}

/// Runs `f` with `apply_pure_static_relayout` disabled so parity tests can compare against the
/// general loop on an identically lazy `Runtime` without enabling motion tracing.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn without_pure_static_relayout<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_GENERAL_RELAYOUT.with(|c| c.set(self.0));
        }
    }
    let prev = FORCE_GENERAL_RELAYOUT.with(|c| c.replace(true));
    let _guard = Reset(prev);
    f()
}

/// Returns `true` when `n` kept the exact identity of `old` with no scale/group-fade flags,
/// hidden/deferred flip, live rect, trailing ride, transform, motion override, live binding, loop,
/// matched key, shape builder, blur, gradient-border bottom, or reflow motion.
#[inline(always)]
fn is_plain_relayout_node(n: &Node, old: &Node) -> bool {
    const FORBIDDEN: u32 = types::NodeFlags::SCALE_TRACK | types::NodeFlags::GROUP_FADE;
    old.id == n.id
        && n.hidden() == old.hidden()
        && n.deferred_offscreen() == old.deferred_offscreen()
        && (old.flags.0 & FORBIDDEN) == 0
        && (n.flags.0 & FORBIDDEN) == 0
        && !n.has_live_rect()
        && !n.vis_flags.ride_trailing()
        && n.cold.get().is_none_or(|c| {
            c.static_scale == 1.0
                && c.rare.get().is_none_or(|r| {
                    r.matched.is_none()
                        && r.live.is_empty()
                        && r.looping.is_none()
                        && r.transition_motion.is_none()
                        && r.transition_opacity_motion.is_none()
                        && r.opacity_motion.is_none()
                        && r.growth.is_none()
                        && r.above.is_none()
                })
        })
        && n.vis.cold.get().is_none_or(|vc| {
            vc.group_opacity.is_none()
                && vc.rare.get().is_none_or(|vr| {
                    vr.offset == [0.0; 2]
                        && vr.icon_turn == 0.0
                        && vr.extra.get().is_none_or(|ve| {
                            ve.shape_builder.is_none()
                                && ve.rotate == 0.0
                                && ve.rotate_y == 0.0
                                && ve.rotate_x == 0.0
                                && ve.blur == 0.0
                                && ve.border_bottom.is_none()
                                && !ve.reflow_motion
                        })
                })
        })
}

impl RuntimeCore {
    /// Applies a pure static `CommitKind::Relayout` with one `Scene::set_frame` per visited
    /// node. Returns the preorder slot where `apply`'s general loop must resume: `None` on full
    /// completion, `Some(root_slot)` when an outer precondition fails, or `Some(i)` on the first
    /// node that fails [`is_plain_relayout_node`].
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn apply_pure_static_relayout(
        &mut self,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        delta: &types::CommitDelta,
        summary: &scan::TreeScanSummary,
        prev_inputs_empty: bool,
        prev_scale_track_empty: bool,
        root_slot: usize,
        full_walk: bool,
        dirty_anc_gen: &[u32],
        dirty_epoch: u32,
    ) -> Option<usize> {
        if self.tree.present_count() == 0
            || self.tree.has_exiting()
            || !self.tree.exiting_boxes.is_empty()
            || !self.tree.aspect_snap.is_empty()
            || self.tree.has_secure_nodes
            || !delta.inserted.is_empty()
            || !delta.removed.is_empty()
            || !delta.topo_changed.is_empty()
            || !delta.parked.is_empty()
            || !delta.unparked.is_empty()
            || !undo.exiting_changed.is_empty()
            || !undo.saved_valid
            || undo.saved_present_count != undo.saved_live_count
            || self.tree.present_count() != undo.saved_present_count
            || self.scene.store().track_len() != 0
            || self.scene.materialized_len() != 0
            || self.motion.has_matched()
            || !self.motion.loops_is_empty()
            || !self.motion.stacks.is_empty()
            || !prev_inputs_empty
            || !summary.flags.inputs.is_empty()
            || !prev_scale_track_empty
            || !summary.scale_track.is_empty()
            || !summary.matched_or_loop.is_empty()
            || !summary.node_lists.live.is_empty()
        {
            return Some(root_slot);
        }
        #[cfg(any(test, feature = "test-helpers"))]
        if FORCE_GENERAL_RELAYOUT.with(std::cell::Cell::get) {
            return Some(root_slot);
        }
        let Self { tree, scene, .. } = self;
        let old_view = tree.old_tree_view(old_scratch, undo);
        let curr_geom = apply_geom(tree, taffy);
        let mut cur = Some(root_slot);
        while let Some(i) = cur {
            if !full_walk && dirty_anc_gen.get(i).copied() != Some(dirty_epoch) {
                cur = next_present_skip_subtree(tree, root_slot, i);
                continue;
            }
            cur = next_present_preorder(tree, root_slot, i);
            let n = tree.node(i);
            let Some(old) = old_view.old_node(i) else {
                #[cfg(any(test, feature = "test-helpers"))]
                PURE_STATIC_RELAYOUT_FALLBACKS.with(|c| c.set(c.get().saturating_add(1)));
                return Some(i);
            };
            if !is_plain_relayout_node(n, old) {
                #[cfg(any(test, feature = "test-helpers"))]
                PURE_STATIC_RELAYOUT_FALLBACKS.with(|c| c.set(c.get().saturating_add(1)));
                return Some(i);
            }
            debug_assert!(n.text().is_none_or(|t| t.reveal < 0.0));
            let scene_rect = curr_geom.local_tree(tree, i);
            scene.set_frame(n.id, scene_rect, LayoutAnim::INSTANT);
        }
        #[cfg(any(test, feature = "test-helpers"))]
        PURE_STATIC_RELAYOUT_HITS.with(|c| c.set(c.get().saturating_add(1)));
        None
    }
}
