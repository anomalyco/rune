//! Fast-path `apply` loop for pure static `CommitKind::Relayout` commits.
//!
//! When a viewport resize lays out the exact previous tree with zero active or dormant animation
//! store tracks, zero materialized scene nodes, zero growth/virtual/matched/loop/live/reveal
//! state, and zero per-node transform or visual-channel overrides, every non-frame probe in
//! [`RuntimeCore::apply`] (trailing/vertical ride, transition, radius, opacity, offset, group
//! opacity, scale, rotation, and visual channels) is a guaranteed no-op. This loop skips
//! `skip_spans` in O(1) and emits a single `Scene::set_frame(id, scene_rect, LayoutAnim::INSTANT)`
//! per unskipped node, returning the index where the general loop must resume (`nodes.len()` when
//! every node completed on the fast path).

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

/// Counts commits where `apply_pure_static_relayout` completed the entire tree (`0..nodes.len()`).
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

/// Returns `true` when `n` was moved 1:1 from `old` with no scale/group-fade flags, trailing
/// ride, transform, motion override, live binding, loop, matched key, shape builder, blur,
/// gradient-border bottom, or reflow motion.
#[inline(always)]
fn is_plain_relayout_node(n: &Node, old: &Node) -> bool {
    const MOVED: u32 = types::NodeFlags::MOVED_STUB;
    const FORBIDDEN: u32 = types::NodeFlags::SCALE_TRACK | types::NodeFlags::GROUP_FADE;
    old.id == n.id
        && (old.flags.0 & (MOVED | FORBIDDEN)) == MOVED
        && (n.flags.0 & (MOVED | FORBIDDEN)) == 0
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
    /// Applies a pure static `CommitKind::Relayout` with one `Scene::set_frame` per unskipped
    /// node. Returns the index where `apply`'s general loop must resume: `nodes.len()` on full
    /// completion, `0` when an outer precondition fails, or `i` on the first node that fails
    /// [`is_plain_relayout_node`].
    #[inline(never)]
    pub(super) fn apply_pure_static_relayout(
        &mut self,
        nodes: &[Node],
        geom: cold::GeomRefs<'_>,
        skip_spans: &[memo_reuse::CleanApplySpan],
        prev_summary: &scan::TreeScanSummary,
        next_summary: &scan::TreeScanSummary,
    ) -> usize {
        if nodes.is_empty()
            || self.tree.nodes.len() != nodes.len()
            || !self.tree.exiting_boxes.is_empty()
            || !self.tree.aspect_snap.is_empty()
            || self.tree.has_secure_nodes
            || self.scene.store().track_len() != 0
            || self.scene.materialized_len() != 0
            || self.motion.has_matched()
            || !self.motion.loops_is_empty()
            || !self.motion.stacks.is_empty()
            || !prev_summary.flags.inputs.is_empty()
            || !next_summary.flags.inputs.is_empty()
            || !prev_summary.scale_track.is_empty()
            || !next_summary.scale_track.is_empty()
            || !next_summary.matched_or_loop.is_empty()
            || !next_summary.node_lists.live.is_empty()
        {
            return 0;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        if FORCE_GENERAL_RELAYOUT.with(std::cell::Cell::get) {
            return 0;
        }
        let Self { tree, scene, .. } = self;
        let n_len = nodes.len();
        let old_nodes = &tree.nodes[..n_len];
        let curr_geom = types::NodeGeom::curr(
            geom.taffy,
            geom.overrides,
            &tree.exiting_boxes,
            &[],
            geom.origins,
        );
        let mut skip_cursor = 0usize;
        let mut i = 0usize;
        while i < n_len {
            while skip_cursor < skip_spans.len()
                && skip_spans[skip_cursor].new_start + skip_spans[skip_cursor].len <= i
            {
                skip_cursor += 1;
            }
            if let Some(span) = skip_spans.get(skip_cursor).filter(|s| s.new_start == i) {
                debug_assert!(span.old_start + span.len <= n_len);
                i = (span.new_start + span.len).min(n_len);
                skip_cursor += 1;
                continue;
            }
            let n = &nodes[i];
            let old = &old_nodes[i];
            if !is_plain_relayout_node(n, old) {
                #[cfg(any(test, feature = "test-helpers"))]
                PURE_STATIC_RELAYOUT_FALLBACKS.with(|c| c.set(c.get().saturating_add(1)));
                return i;
            }
            debug_assert!(n.text().is_none_or(|t| t.reveal < 0.0));
            let scene_rect = curr_geom.local(nodes, i);
            scene.set_frame(n.id, scene_rect, LayoutAnim::INSTANT);
            i += 1;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        PURE_STATIC_RELAYOUT_HITS.with(|c| c.set(c.get().saturating_add(1)));
        n_len
    }
}
