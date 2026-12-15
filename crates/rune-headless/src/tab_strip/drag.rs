//! Caller-owned drag-to-reorder state machine for headless tab strips (`TabDragState`).
//!
//! Keeps all gesture state out of `thread_local!` storage, respects pin/group partition bounds via
//! [`super::partition_bounds`], enforces drag slop ([`TAB_DRAG_SLOP`]), supports optional
//! cross-axis tear-out / cancel thresholds, and shares edge auto-scroll math with
//! [`crate::sortable::compute_auto_scroll_axis`].

use std::ops::Range;

use rune::{Drag, Orientation, Phase};

use crate::sortable::{AutoScrollConfig, AutoScrollStep, compute_auto_scroll_axis};

use super::{is_over_lane, lane_delta_bounds, normalize_group_ranges, partition_bounds, resolve_reorder_slot};

/// Pointer travel in points required before a tab press promotes to a reorder drag.
pub const TAB_DRAG_SLOP: f32 = 4.0;

/// Current phase of a [`TabDragState`] gesture.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TabDragPhase {
    /// No active gesture.
    #[default]
    Idle,
    /// Primary pointer button went down on `index`; still inside [`TAB_DRAG_SLOP`].
    Pressed {
        index: usize,
        pinned: bool,
        pitch: f32,
    },
    /// Actively dragging tab `from` toward post-removal slot `to`.
    Dragging {
        from: usize,
        to: usize,
        delta: f32,
        over_lane: bool,
        pinned: bool,
    },
}

/// Outcome returned when a pointer drag ends or is stepped to completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabDragCommit {
    /// Gesture is still in progress, still inside slop, or ended as a no-op (`from == to`).
    None,
    /// Commit reordering the tab from `from` to post-removal index `to`.
    Reorder { from: usize, to: usize },
    /// Drag was cancelled (Escape, focus loss, `cancel()`, or released outside tear-out bounds).
    Cancelled { from: usize },
}

/// Active gesture lane captured when a press begins so `Phase::Move` / `Phase::Up` stay consistent.
#[derive(Clone, Debug, PartialEq)]
struct ActiveLane {
    pitches: Vec<f32>,
    lo: usize,
    hi: usize,
}

fn sanitize_slop(points: f32) -> f32 {
    if points.is_finite() && points > 0.0 { points } else { 0.0 }
}

/// App-owned gesture state for a reorderable [`super::TabStrip`].
#[derive(Clone, Debug, PartialEq)]
pub struct TabDragState {
    phase: TabDragPhase,
    lane: Option<ActiveLane>,
    /// Optional locked tab width held while closing consecutive tabs via pointer.
    pub width_lock: Option<f32>,
    hovered: Option<String>,
    swallow_click: bool,
    slop: f32,
}

impl Default for TabDragState {
    fn default() -> Self {
        Self {
            phase: TabDragPhase::Idle,
            lane: None,
            width_lock: None,
            hovered: None,
            swallow_click: false,
            slop: TAB_DRAG_SLOP,
        }
    }
}

impl TabDragState {
    /// Creates an idle [`TabDragState`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the pointer travel threshold in points before a press promotes to a drag (builder).
    /// Negative and non-finite values clamp to `0.0`.
    pub fn with_drag_threshold(mut self, points: f32) -> Self {
        self.slop = sanitize_slop(points);
        self
    }

    /// Updates the pointer travel threshold in points before a press promotes to a drag.
    /// Negative and non-finite values clamp to `0.0`.
    pub fn set_drag_threshold(&mut self, points: f32) {
        self.slop = sanitize_slop(points);
    }

    /// Active pointer drag threshold in points (default [`TAB_DRAG_SLOP`]).
    pub fn drag_threshold(&self) -> f32 {
        self.slop
    }

    /// Current drag phase.
    pub fn phase(&self) -> &TabDragPhase {
        &self.phase
    }

    /// Returns `true` while a tab is actively being dragged past [`TAB_DRAG_SLOP`].
    pub fn is_dragging(&self) -> bool {
        matches!(self.phase, TabDragPhase::Dragging { .. })
    }

    /// Index of the tab currently being dragged (`None` while idle or inside slop).
    pub fn dragged_index(&self) -> Option<usize> {
        match self.phase {
            TabDragPhase::Dragging { from, .. } => Some(from),
            _ => None,
        }
    }

    /// Current proposed destination slot while dragging over the lane.
    pub fn target_index(&self) -> Option<usize> {
        match self.phase {
            TabDragPhase::Dragging { to, over_lane: true, .. } => Some(to),
            _ => None,
        }
    }

    /// Currently hovered tab id, if tracked by the caller.
    pub fn hovered(&self) -> Option<&str> {
        self.hovered.as_deref()
    }

    /// Sets or clears the hovered tab id.
    pub fn set_hovered(&mut self, id: Option<String>) {
        self.hovered = id;
    }

    /// Consumes the post-drag click suppression flag (`true` once right after a drag finishes).
    pub fn take_swallow_click(&mut self) -> bool {
        std::mem::take(&mut self.swallow_click)
    }

    /// Peeks whether the next click on the dragged tab should be suppressed.
    pub fn should_swallow_click(&self) -> bool {
        self.swallow_click
    }

    /// Begins tracking a pointer press on tab `index` within lane `lo..hi`.
    pub fn begin_press(&mut self, index: usize, pinned: bool, pitches: Vec<f32>, lo: usize, hi: usize) {
        self.swallow_click = false;
        let len = pitches.len();
        if index >= len || lo >= hi || index < lo || index >= hi {
            self.phase = TabDragPhase::Idle;
            self.lane = None;
            return;
        }
        let pitch = pitches[index].max(1.0);
        self.phase = TabDragPhase::Pressed { index, pinned, pitch };
        self.lane = Some(ActiveLane { pitches, lo, hi: hi.min(len) });
    }

    /// Updates the gesture from signed pointer travel `(along, cross)` in points since press.
    ///
    /// When `cancel_cross` is `Some(max_cross)`, dragging farther than `max_cross` points off-axis
    /// marks `over_lane = false` so releasing cancels instead of reordering.
    pub fn update_drag(&mut self, along: f32, cross: f32, cancel_cross: Option<f32>) {
        if !along.is_finite() || !cross.is_finite() {
            return;
        }
        let Some(lane) = &self.lane else { return };
        let (index, pinned, pitch) = match self.phase {
            TabDragPhase::Pressed { index, pinned, pitch } => {
                let dist = along.hypot(cross);
                if dist <= 0.0 || dist < self.slop {
                    return;
                }
                (index, pinned, pitch)
            }
            TabDragPhase::Dragging { from, pinned, .. } => {
                let p = lane.pitches.get(from).copied().unwrap_or(1.0).max(1.0);
                (from, pinned, p)
            }
            TabDragPhase::Idle => return,
        };

        let (min_d, max_d) = lane_delta_bounds(&lane.pitches, index, lane.lo, lane.hi);
        let in_along = is_over_lane(along, min_d, max_d, pitch);
        let in_cross = cancel_cross
            .filter(|v| v.is_finite())
            .is_none_or(|max_c| cross.abs() <= max_c.max(0.0));
        let over_lane = in_along && in_cross;
        let (to, delta) = resolve_reorder_slot(&lane.pitches, index, lane.lo, lane.hi, along);
        self.phase = TabDragPhase::Dragging { from: index, to, delta, over_lane, pinned };
    }

    /// Finishes the current pointer drag (`cancelled = true` on Escape / focus loss).
    pub fn finish_drag(&mut self, cancelled: bool) -> TabDragCommit {
        self.lane = None;
        match std::mem::replace(&mut self.phase, TabDragPhase::Idle) {
            TabDragPhase::Idle | TabDragPhase::Pressed { .. } => TabDragCommit::None,
            TabDragPhase::Dragging { from, to, over_lane, .. } => {
                self.swallow_click = true;
                if cancelled || !over_lane {
                    TabDragCommit::Cancelled { from }
                } else if from == to {
                    TabDragCommit::None
                } else {
                    TabDragCommit::Reorder { from, to }
                }
            }
        }
    }

    /// Cancels any in-flight gesture and resets back to [`TabDragPhase::Idle`].
    ///
    /// Returns `true` when an active drag was aborted.
    pub fn cancel(&mut self) -> bool {
        matches!(self.finish_drag(true), TabDragCommit::Cancelled { .. })
    }

    /// Convenience helper feeding a Rune [`Drag`] event into `begin_press` / `update_drag` /
    /// `finish_drag` along `orientation`.
    #[allow(clippy::too_many_arguments)]
    pub fn step_drag(
        &mut self,
        drag: &Drag,
        index: usize,
        pinned: bool,
        pitches: &[f32],
        bounds: Range<usize>,
        orientation: Orientation,
        cancel_cross: Option<f32>,
    ) -> TabDragCommit {
        let (along, cross) = match orientation {
            Orientation::Horizontal => {
                (if drag.direction() == rune::Direction::Rtl { -drag.dx } else { drag.dx }, drag.dy)
            }
            Orientation::Vertical => (drag.dy, drag.dx),
        };
        match drag.phase {
            Phase::Down => {
                self.begin_press(index, pinned, pitches.to_vec(), bounds.start, bounds.end);
                TabDragCommit::None
            }
            Phase::Move => {
                self.update_drag(along, cross, cancel_cross);
                TabDragCommit::None
            }
            Phase::Up => {
                self.update_drag(along, cross, cancel_cross);
                self.finish_drag(drag.cancelled())
            }
        }
    }
}

/// Computes the reorder partition range `lo..hi` for tab `index` given `pinned` leading pinned
/// tabs and optional non-pinned tab `group_ranges`.
pub fn tab_partition_for_groups(
    index: usize,
    count: usize,
    pinned: usize,
    is_pinned: bool,
    group_ranges: &[Range<usize>],
) -> Range<usize> {
    if count == 0 {
        return 0..0;
    }
    let mut normalized = group_ranges.to_vec();
    normalize_group_ranges(&mut normalized, pinned, count);
    let mut barriers = vec![false; count + 1];
    for r in normalized {
        if r.start < barriers.len() {
            barriers[r.start] = true;
        }
        if r.end < barriers.len() {
            barriers[r.end] = true;
        }
    }
    partition_bounds(index, count, pinned, is_pinned, &barriers)
}

/// Computes one clamped drag auto-scroll step along a tab strip's scroll axis, delegating to
/// [`crate::sortable::compute_auto_scroll_axis`].
pub fn tab_strip_drag_auto_scroll(
    pointer_along: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
    dt: f32,
    config: AutoScrollConfig,
) -> Option<AutoScrollStep> {
    compute_auto_scroll_axis(
        pointer_along,
        viewport_start,
        viewport_extent,
        scroll_offset,
        max_scroll,
        dt,
        config,
    )
}