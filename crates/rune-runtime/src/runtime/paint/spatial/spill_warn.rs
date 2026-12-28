//! Debug-only tracking and `perf_warn` reporting for scrollports whose spatial scroll scope
//! spilled, forcing a full repaint on scroll frames.

use rune_motion::NodeId;

use super::{SPILL_INITIAL_TTL, SpatialKind, SpatialTree};
use crate::runtime::{Node, RuntimeCore};

/// Full-repaint scroll frames (and minimum share, 1 in `SPILL_WARN_SHARE`) before warning once.
const SPILL_WARN_FRAMES: u16 = 6;
const SPILL_WARN_SHARE: u32 = 4;

/// Per-`SpilledScope` debug accounting for the scroll-spill warning.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct SpillWarnState {
    #[doc(hidden)] pub cause: Option<(NodeId, &'static str)>,
    warned_cause: Option<(NodeId, &'static str)>,
    last_offset: Option<(u64, u64)>,
    last_build_gen: u64,
    scroll_frames: u16,
    spill_frames: u16,
}

impl SpatialTree {
    /// Records `culprit` and `reason` on every currently open `Scroll` scope as it enters a spill
    /// cooldown, and marks every active non-sticky scope spilled (matching `mark_active_spilled`).
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn mark_active_spilled_for(&mut self, culprit: NodeId, reason: &'static str) {
        let mut added = false;
        for idx in 0..self.active_stack.len() {
            let sid = usize::from(self.active_stack[idx].1);
            let Some(e) = self.entries.get(sid).copied() else { continue };
            if e.is_sticky() {
                continue;
            }
            if self.record_spilled(e.node_id) {
                added = true;
                if e.kind == SpatialKind::Scroll
                    && let Some(s) = self.spilled_nodes.iter_mut().find(|s| s.id == e.node_id)
                {
                    s.warn.cause = Some((culprit, reason));
                }
            }
        }
        if added {
            self.needs_retry = true;
        }
        self.active_stack.clear();
        self.pretagged = (0, 0..0);
    }
}

/// Human-readable reason why node `n` spilled an enclosing spatial scroll scope during instance
/// tagging.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn describe_node_spill(
    n: &Node,
    blocked: bool,
    bad_contain: bool,
    clip_in_scroll: bool,
) -> &'static str {
    if n.vis.backdrop_blur > 0.0 {
        return "`backdrop_blur`";
    }
    if n.vis.has_surface() {
        return "a native surface";
    }
    if n.vis.effect.is_some() {
        return "an effect";
    }
    if n.above.is_some() {
        return "`above`";
    }
    if bad_contain {
        return "`paint_contain`";
    }
    if let Some(reason) = describe_visual_layer(n) {
        return reason;
    }
    if clip_in_scroll {
        return "`clip_in_scroll`";
    }
    if blocked {
        return "an isolated paint layer or transform";
    }
    "an unsupported paint primitive"
}

/// Human-readable reason why a paint layer opened by node `n` spilled an enclosing spatial scroll
/// scope (either when blocking a descendant or when failing to fold away on close).
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn describe_layer_spill(n: &Node) -> &'static str {
    if n.vis.backdrop_blur > 0.0 {
        return "`backdrop_blur`";
    }
    if n.vis.has_surface() {
        return "a native surface";
    }
    if n.vis.effect.is_some() {
        return "an effect";
    }
    if let Some(reason) = describe_visual_layer(n) {
        return reason;
    }
    if n.vis.opacity < 1.0 {
        return "an unfolded opacity layer";
    }
    "an unfolded paint layer"
}

fn describe_visual_layer(n: &Node) -> Option<&'static str> {
    let c = n.vis.cold.get()?;
    if c.shader.is_some() {
        return Some("a custom shader");
    }
    if c.render_effect.is_some() {
        return Some("a render effect");
    }
    if c.mask.is_some() {
        return Some("a mask");
    }
    if c.blur > 0.0 {
        return Some("`blur`");
    }
    if c.rotate != 0.0
        || c.rotate_x != 0.0
        || c.rotate_y != 0.0
        || c.slant != 0.0
        || c.affine.is_some()
        || c.transform_3d.is_some()
    {
        return Some("a rotation or transform");
    }
    if !c.blend_mode.is_normal() {
        return Some("a blend mode");
    }
    if c.layer_isolated {
        return Some("`layer_isolated`");
    }
    None
}

impl RuntimeCore {
    /// End-of-frame debug check: warns once when a spilled scrollport keeps repainting in full on
    /// most frames of a scroll, naming the scrollport, the culprit element, and the reason.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn check_scroll_spill_warnings_cold(&mut self) {
        if self.paint.spatial.spilled_nodes.is_empty()
            || !crate::runtime::tooling_hooks::perf_warn_enabled()
        {
            return;
        }
        let build_gen = self.tree.build_gen;
        let tree = &self.tree;
        let scrolls = &self.scroll.scrolls;
        for s in &mut self.paint.spatial.spilled_nodes {
            let Some((culprit_id, reason)) = s.warn.cause else { continue };
            let Some(st) = scrolls.get(&s.id) else { continue };
            let cur_off = (st.offset.to_bits(), st.x.offset.to_bits());
            let moved = s.warn.last_offset.is_some_and(|prev| prev != cur_off);
            s.warn.last_offset = Some(cur_off);
            let full_painted = s.warn.last_build_gen != build_gen;
            s.warn.last_build_gen = build_gen;
            if !moved {
                if !st.moving() {
                    s.warn.scroll_frames = 0;
                    s.warn.spill_frames = 0;
                }
                continue;
            }
            s.warn.scroll_frames = s.warn.scroll_frames.saturating_add(1);
            if full_painted && s.ttl > 0 {
                s.warn.spill_frames = s.warn.spill_frames.saturating_add(1);
            }
            // Wait until at least one cooldown re-probe has re-spilled (`backoff > initial`) so a
            // transient element that was already removed does not warn while its cooldown drains.
            if s.warn.warned_cause == Some((culprit_id, reason))
                || s.backoff <= SPILL_INITIAL_TTL
                || s.warn.spill_frames < SPILL_WARN_FRAMES
                || u32::from(s.warn.spill_frames) * SPILL_WARN_SHARE < u32::from(s.warn.scroll_frames)
            {
                continue;
            }
            let Some(vp) = tree.iter_nodes().find(|n| n.id == s.id) else { continue };
            let Some(culprit) = tree.iter_nodes().find(|n| n.id == culprit_id) else { continue };
            s.warn.warned_cause = Some((culprit_id, reason));
            crate::runtime::tooling_hooks::scroll_spill(
                &vp.path,
                vp.scroll_source,
                &culprit.path,
                reason,
                u32::from(s.warn.spill_frames),
                u32::from(s.warn.scroll_frames),
            );
        }
    }
}
