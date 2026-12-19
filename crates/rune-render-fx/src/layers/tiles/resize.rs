//! Resize-flight tracking for tiled `El::cache` layers.
//!
//! When a tiled layer's `layer_size` changes repeatedly across consecutive frames (such as an
//! animated sidebar width toggle or interactive window drag), every 1-px change invalidates all
//! retained tiles (`rt.layer_size != cand.grid.layer_size`) and would otherwise encode a
//! single-use offscreen `"tiled cache"` pass with zero tile reuse. Tracking recent `layer_size`
//! changes per node demotes inline-safe layers to `Disposition::Inline` for the rest of the
//! flight, while keeping single-frame one-shot resizes tiled and restoring `Disposition::Tiled`
//! once `layer_size` settles.

use super::super::plan::{Layer, is_scissor_clip};
use crate::Blend;

/// Maximum frames between two `layer_size` changes (i.e. `>= 2` changes within
/// `RESIZE_CHANGE_WINDOW + 1` = 3 frames) that activates resize-flight auto-inlining.
/// A lone single-frame resize stays tiled.
pub(super) const RESIZE_CHANGE_WINDOW: u8 = 2;
/// Cooldown assigned on resize-flight changes: the layer stays inline on the first
/// `RESIZE_COOL_FRAMES - 1` steady frames and promotes back to `Disposition::Tiled` on the
/// `RESIZE_COOL_FRAMES`-th steady frame with unchanged `layer_size`.
pub(super) const RESIZE_COOL_FRAMES: u8 = 2;
/// Warm capacity floor kept in [`TileResizeTracker::entries`] across `shrink_scratch`.
const MAX_WARM_RESIZE_ENTRIES: usize = 8;

/// Returns `true` when `l` carries no filter, shader, mask, transform, or non-normal blend that
/// disqualifies `Disposition::Tiled` backing.
pub(super) fn layer_is_plain_tileable(l: &Layer) -> bool {
    l.blur == 0.0
        && l.shader.is_none()
        && l.mask.is_none()
        && l.motion_blur.is_none()
        && l.scroll_fade_blur.is_none()
        && l.drop_shadow.is_none()
        && l.turn.is_none()
        && !l.free
        && l.blend == Blend::SourceOver
        && l.blend_mode.is_normal()
}

/// Returns `true` when `l` requires no offscreen isolation beyond caching (matching
/// `Planner::decide_with_target_cap`'s inline condition), so skipping tiling during a resize
/// flight draws `l` straight into its parent pass without losing opacity, fade, rounded-clip,
/// cutout-hole, explicit isolation, custom `fade_stops`, or additive-parent semantics.
///
/// Callers must also have verified `scope_is_tileable` so every non-hidden descendant is
/// inline-only (no non-normal `BlendMode` children, effects/backdrop blurs, or native surfaces).
#[inline]
pub(super) fn layer_can_inline_on_resize(l: &Layer, plan: &[Layer]) -> bool {
    let additive_parent = l
        .parent
        .is_some_and(|p| plan[p].blend == Blend::PlusLighter);
    layer_is_plain_tileable(l)
        && l.opacity == 1.0
        && !l.isolated
        && !additive_parent
        && !l.blur_atlas
        && l.fade == [0; 4]
        && l.fade_stops.is_none()
        && is_scissor_clip(l.clip, l.fade)
        && l.hole[3] == 0.0
}

#[derive(Clone, Copy, Debug)]
struct TileResizeEntry {
    node: u64,
    seen_gen: u64,
    last_size: [u32; 2],
    change_window: u8,
    cool_frames: u8,
}

/// Per-node `layer_size` history driving resize-flight auto-inlining of tiled `El::cache` layers.
#[derive(Default)]
pub(super) struct TileResizeTracker {
    entries: Vec<TileResizeEntry>,
    frame_gen: u64,
    deferred: bool,
    active_timers: bool,
}

impl TileResizeTracker {
    /// Whether any tiled layer was deferred to `Disposition::Inline` in the most recent prepared
    /// frame because of an active resize flight or cooldown.
    #[inline]
    pub(super) fn has_deferred(&self) -> bool {
        self.deferred
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(std::mem::size_of::<TileResizeEntry>())
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.deferred = false;
        self.active_timers = false;
    }

    pub(super) fn shrink(&mut self) {
        let keep = self.entries.len().max(MAX_WARM_RESIZE_ENTRIES);
        if self.entries.capacity() > keep * 2 {
            self.entries.shrink_to(keep);
        }
    }

    /// Starts a new prepared frame, pruning nodes absent from the previous prepared frame and
    /// clearing [`Self::has_deferred`].
    pub(super) fn begin_frame(&mut self) {
        let prev = self.frame_gen;
        self.frame_gen = self.frame_gen.wrapping_add(1);
        self.deferred = false;
        if self.entries.is_empty() {
            return;
        }
        let before = self.entries.len();
        self.entries.retain(|e| e.seen_gen == prev);
        if self.entries.len() != before {
            self.active_timers = self
                .entries
                .iter()
                .any(|e| e.change_window > 0 || e.cool_frames > 0);
        }
    }

    /// Advances resize-window and cooldown timers on a frame that reused its prior layer plan
    /// (including `PoseOnly` and loop-patched frames). Keeps `deferred` intact so the next full
    /// prepare can promote any cooled-down layer back to `Disposition::Tiled`.
    pub(super) fn tick_kept_frame(&mut self) {
        if !self.active_timers {
            return;
        }
        let mut any = false;
        for entry in &mut self.entries {
            entry.change_window = entry.change_window.saturating_sub(1);
            entry.cool_frames = entry.cool_frames.saturating_sub(1);
            any |= entry.change_window > 0 || entry.cool_frames > 0;
        }
        self.active_timers = any;
    }

    /// Observes `layer_size` for `node` during the current prepared frame and returns `true` when
    /// tiling should be skipped so `Planner` inlines `node` for the active resize flight.
    ///
    /// Repeat calls for the same `node` within a single prepared frame reuse the updated state
    /// without double-counting size changes or cooldown ticks.
    pub(super) fn should_inline(
        &mut self,
        node: u64,
        layer_size: [u32; 2],
        allow_inline: bool,
    ) -> bool {
        let frame_gen = self.frame_gen;
        let mut recompute_timers = false;
        let in_flight = if let Some(entry) = self.entries.iter_mut().find(|e| e.node == node) {
            if entry.seen_gen != frame_gen {
                entry.seen_gen = frame_gen;
                if entry.last_size != layer_size {
                    entry.last_size = layer_size;
                    if entry.change_window > 0 || entry.cool_frames > 0 {
                        entry.cool_frames = RESIZE_COOL_FRAMES;
                    }
                    entry.change_window = RESIZE_CHANGE_WINDOW;
                    self.active_timers = true;
                } else if entry.change_window > 0 || entry.cool_frames > 0 {
                    entry.change_window = entry.change_window.saturating_sub(1);
                    entry.cool_frames = entry.cool_frames.saturating_sub(1);
                    recompute_timers = entry.change_window == 0 && entry.cool_frames == 0;
                }
            }
            entry.cool_frames > 0
        } else {
            self.entries.push(TileResizeEntry {
                node,
                seen_gen: frame_gen,
                last_size: layer_size,
                change_window: 0,
                cool_frames: 0,
            });
            false
        };
        if recompute_timers {
            self.active_timers = self
                .entries
                .iter()
                .any(|e| e.change_window > 0 || e.cool_frames > 0);
        }
        let defer = allow_inline && in_flight;
        if defer {
            self.deferred = true;
        }
        defer
    }
}
