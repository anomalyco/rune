//! Caller-owned drag-to-reorder state machine for headless tab strips (`TabDragState`).
//!
//! Keeps all gesture state out of `thread_local!` storage, respects pin/group partition bounds via
//! [`super::partition_bounds`], enforces drag slop ([`TAB_DRAG_SLOP`]), supports optional
//! cross-axis tear-out / cancel thresholds, and shares edge auto-scroll math with
//! [`crate::sortable::compute_auto_scroll_axis`].

use std::ops::Range;
use std::rc::Rc;

use rune::{Drag, Orientation, Phase, StateAccess, Tx};

use crate::ItemHandler;
use crate::sortable::{AutoScrollConfig, AutoScrollStep, compute_auto_scroll_axis};

use super::{
    is_over_lane, lane_delta_bounds, normalize_group_ranges, partition_bounds,
    resolve_drop_onto_slot, resolve_reorder_slot,
};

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

/// A drop that landed tab `id` onto another tab `target_id`'s middle 50% band.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabDropOnto {
    pub id: String,
    pub index: usize,
    pub target_id: String,
    pub target_index: usize,
}

/// A tab dragged off the strip and released so the caller can open it in its own window.
#[derive(Clone, Debug, PartialEq)]
pub struct TabTearOut {
    pub id: String,
    pub index: usize,
    /// Pointer travel since the press, in points.
    pub offset: [f32; 2],
    /// Where it was released, in window points.
    pub window_point: Option<[f32; 2]>,
    /// The same point on the desktop in physical pixels (`Drag::screen_point`), or `None` headless.
    pub screen_point: Option<(i32, i32)>,
}

/// Pointer motion for a torn-out tab (or reattaching back onto the strip when `torn` is `false`).
#[derive(Clone, Debug, PartialEq)]
pub struct TabTearMove {
    pub id: String,
    pub index: usize,
    /// Off the strip; `false` once the tab came back within `reattach_distance`.
    pub torn: bool,
    /// Where the press landed in the tab, in points from its top-left.
    pub grab: [f32; 2],
    /// The pointer in window points.
    pub window_point: [f32; 2],
    /// The pointer on the desktop in physical pixels, or `None` headless.
    pub screen_point: Option<(i32, i32)>,
}

/// A strip's tear-out gesture: dragging a tab or group this far across the strip detaches it, and
/// bringing it back within `reattach_distance` docks it again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TearOutSpec {
    /// Points across the strip before a drag detaches (default `36.0`).
    pub detach_distance: f32,
    /// Points across the strip within which a torn-out tab rejoins the reorder (default `24.0`).
    pub reattach_distance: f32,
    /// Whether the strip's only tab (or only group) tears out too (default `false`).
    pub lone: bool,
}

impl Default for TearOutSpec {
    fn default() -> Self {
        Self {
            detach_distance: 36.0,
            reattach_distance: 24.0,
            lone: false,
        }
    }
}

/// Optional drop-onto and tear-out behavior passed to [`TabDragState::step_drag_with_options`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TabDragOptions {
    pub cancel_cross: Option<f32>,
    pub tear_out: Option<TearOutSpec>,
    pub allow_drop_onto: bool,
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

/// Extended outcome returned by [`TabDragState::finish_drag_outcome`] and
/// [`TabDragState::step_drag_with_options`], preserving the exhaustive `Eq` [`TabDragCommit`]
/// contract on [`TabDragState::finish_drag`] and [`TabDragState::step_drag`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum TabDragOutcome {
    /// No-op, still in progress, reorder, or cancel ([`TabDragCommit`]).
    Commit(TabDragCommit),
    /// Commit dropping tab `from` onto tab `to`'s middle 50% band.
    DropOnto { from: usize, to: usize },
    /// Commit tearing tab `from` out of the strip.
    TearOut {
        from: usize,
        offset: [f32; 2],
        window_point: Option<[f32; 2]>,
        screen_point: Option<(i32, i32)>,
    },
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
    grab: [f32; 2],
    grab_along: f32,
    allow_drop_onto: Vec<bool>,
    drop_onto_target: Option<usize>,
    torn: bool,
    last_offset: [f32; 2],
    last_window: Option<[f32; 2]>,
    last_screen: Option<(i32, i32)>,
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
            grab: [0.0, 0.0],
            grab_along: 0.0,
            allow_drop_onto: Vec::new(),
            drop_onto_target: None,
            torn: false,
            last_offset: [0.0, 0.0],
            last_window: None,
            last_screen: None,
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

    /// Current proposed destination slot while dragging over the lane (suppressed while targeting
    /// another tab for drop-onto).
    pub fn target_index(&self) -> Option<usize> {
        if self.drop_onto_target.is_some() {
            return None;
        }
        match self.phase {
            TabDragPhase::Dragging { to, over_lane: true, .. } => Some(to),
            _ => None,
        }
    }

    /// Index of the tab currently targeted for a drop-onto gesture, if any.
    pub fn drop_onto_target(&self) -> Option<usize> {
        self.drop_onto_target
    }

    /// Whether the active drag is currently torn out of the strip.
    pub fn is_torn_out(&self) -> bool {
        self.torn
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
        self.drop_onto_target = None;
        self.torn = false;
        self.allow_drop_onto.clear();
        self.last_offset = [0.0, 0.0];
        self.last_window = None;
        self.last_screen = None;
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
        self.update_drag_with_options(
            along,
            cross,
            TabDragOptions {
                cancel_cross,
                tear_out: None,
                allow_drop_onto: false,
            },
        );
    }

    fn update_drag_with_options(&mut self, along: f32, cross: f32, opts: TabDragOptions) {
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
        if let Some(spec) = opts.tear_out
            && (spec.lone || lane.pitches.len() > 1)
        {
            let detach = if spec.detach_distance.is_finite() {
                spec.detach_distance.max(0.0)
            } else {
                0.0
            };
            let reattach = if spec.reattach_distance.is_finite() {
                spec.reattach_distance.max(0.0).min(detach)
            } else {
                0.0
            };
            if !self.torn && cross.abs() >= detach {
                self.torn = true;
            } else if self.torn && in_along && cross.abs() <= reattach {
                self.torn = false;
            }
        } else {
            self.torn = false;
        }
        let in_cross = opts
            .cancel_cross
            .filter(|v| v.is_finite())
            .is_none_or(|max_c| cross.abs() <= max_c.max(0.0));
        let over_lane = !self.torn && in_along && in_cross;
        self.drop_onto_target = if opts.allow_drop_onto && over_lane {
            resolve_drop_onto_slot(
                &lane.pitches,
                &self.allow_drop_onto,
                index,
                lane.lo,
                lane.hi,
                self.grab_along,
                along,
            )
        } else {
            None
        };
        let (to, delta) = resolve_reorder_slot(&lane.pitches, index, lane.lo, lane.hi, along);
        self.phase = TabDragPhase::Dragging { from: index, to, delta, over_lane, pinned };
    }

    /// Finishes the current pointer drag (`cancelled = true` on Escape / focus loss), mapping any
    /// drop-onto or tear-out gesture (only produced via [`Self::step_drag_with_options`]) to
    /// [`TabDragCommit::Cancelled`]. Use [`Self::finish_drag_outcome`] to observe drop-onto and
    /// tear-out outcomes.
    pub fn finish_drag(&mut self, cancelled: bool) -> TabDragCommit {
        match self.finish_drag_outcome(cancelled) {
            TabDragOutcome::Commit(commit) => commit,
            TabDragOutcome::DropOnto { from, .. } | TabDragOutcome::TearOut { from, .. } => {
                TabDragCommit::Cancelled { from }
            }
        }
    }

    /// Finishes the current pointer drag (`cancelled = true` on Escape / focus loss), returning a
    /// [`TabDragOutcome`] that distinguishes drop-onto and tear-out gestures from [`TabDragCommit`].
    pub fn finish_drag_outcome(&mut self, cancelled: bool) -> TabDragOutcome {
        self.lane = None;
        self.allow_drop_onto.clear();
        let was_torn = std::mem::take(&mut self.torn);
        let drop_onto = self.drop_onto_target.take();
        let offset = std::mem::take(&mut self.last_offset);
        let window_point = self.last_window.take();
        let screen_point = self.last_screen.take();
        match std::mem::replace(&mut self.phase, TabDragPhase::Idle) {
            TabDragPhase::Idle | TabDragPhase::Pressed { .. } => {
                TabDragOutcome::Commit(TabDragCommit::None)
            }
            TabDragPhase::Dragging { from, to, over_lane, .. } => {
                self.swallow_click = true;
                if cancelled {
                    TabDragOutcome::Commit(TabDragCommit::Cancelled { from })
                } else if was_torn {
                    TabDragOutcome::TearOut {
                        from,
                        offset,
                        window_point,
                        screen_point,
                    }
                } else if !over_lane {
                    TabDragOutcome::Commit(TabDragCommit::Cancelled { from })
                } else if let Some(target) = drop_onto {
                    TabDragOutcome::DropOnto { from, to: target }
                } else if from == to {
                    TabDragOutcome::Commit(TabDragCommit::None)
                } else {
                    TabDragOutcome::Commit(TabDragCommit::Reorder { from, to })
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

    /// Extended [`Self::step_drag`] supporting drop-onto middle-band targeting and tear-out
    /// hysteresis. Returns `(outcome, tear_move_state)`, where `tear_move_state` is `Some(torn)` on
    /// `Phase::Move` while detached or on the frame a torn-out tab reattaches.
    #[allow(clippy::too_many_arguments)]
    pub fn step_drag_with_options(
        &mut self,
        drag: &Drag,
        index: usize,
        pinned: bool,
        pitches: &[f32],
        allow_drop_onto: &[bool],
        bounds: Range<usize>,
        orientation: Orientation,
        opts: TabDragOptions,
    ) -> (TabDragOutcome, Option<bool>) {
        let rtl =
            orientation == Orientation::Horizontal && drag.direction() == rune::Direction::Rtl;
        let (along, cross) = match orientation {
            Orientation::Horizontal => (if rtl { -drag.dx } else { drag.dx }, drag.dy),
            Orientation::Vertical => (drag.dy, drag.dx),
        };
        match drag.phase {
            Phase::Down => {
                self.begin_press(index, pinned, pitches.to_vec(), bounds.start, bounds.end);
                self.grab = [drag.x, drag.y];
                self.grab_along = match orientation {
                    Orientation::Horizontal => {
                        if rtl {
                            drag.w - drag.x
                        } else {
                            drag.x
                        }
                    }
                    Orientation::Vertical => drag.y,
                };
                if opts.allow_drop_onto {
                    self.allow_drop_onto = allow_drop_onto.to_vec();
                }
                (TabDragOutcome::Commit(TabDragCommit::None), None)
            }
            Phase::Move => {
                let was_torn = self.torn;
                self.update_drag_with_options(along, cross, opts);
                if self.is_dragging() {
                    self.last_offset = [drag.dx, drag.dy];
                    self.last_window = Some(drag.window_point());
                    self.last_screen = drag.screen_point();
                }
                let tear_move =
                    (opts.tear_out.is_some() && (self.torn || was_torn)).then_some(self.torn);
                (TabDragOutcome::Commit(TabDragCommit::None), tear_move)
            }
            Phase::Up => {
                self.update_drag_with_options(along, cross, opts);
                if self.is_dragging() {
                    self.last_offset = [drag.dx, drag.dy];
                    self.last_window = Some(drag.window_point());
                    self.last_screen = drag.screen_point();
                }
                (self.finish_drag_outcome(drag.cancelled()), None)
            }
        }
    }

    pub(super) fn grab_point(&self) -> [f32; 2] {
        self.grab
    }
}

/// Type-erased reorder callback invoked with `(state, from_index, to_index, tx)`.
pub type TabReorderHandler = Rc<dyn Fn(StateAccess<'_>, usize, usize, &mut Tx)>;
/// Type-erased drop-onto callback invoked with `(state, event, tx)`.
pub type TabDropOntoHandler = Rc<dyn Fn(StateAccess<'_>, TabDropOnto, &mut Tx)>;
/// Type-erased tear-out callback invoked with `(state, event, tx)`.
pub type TabTearOutHandler = Rc<dyn Fn(StateAccess<'_>, TabTearOut, &mut Tx)>;
/// Type-erased tear-move callback invoked with `(state, event, tx)`.
pub type TabTearMoveHandler = Rc<dyn Fn(StateAccess<'_>, TabTearMove, &mut Tx)>;

#[derive(Clone)]
pub(super) struct DragCallbacks {
    pub(super) on_reorder: Option<TabReorderHandler>,
    pub(super) on_cancel: Option<ItemHandler>,
    pub(super) on_drop: Option<TabDropOntoHandler>,
    pub(super) on_tear: Option<TabTearOutHandler>,
    pub(super) on_tear_move: Option<TabTearMoveHandler>,
}

impl DragCallbacks {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch(
        &self,
        mut s: StateAccess<'_>,
        drag: &Drag,
        tx: &mut Tx,
        index: usize,
        id: &str,
        ids: &[String],
        grab: [f32; 2],
        outcome: TabDragOutcome,
        tear_move: Option<bool>,
    ) {
        if let (Some(torn), Some(cb)) = (tear_move, &self.on_tear_move) {
            let ev = TabTearMove {
                id: ids.get(index).cloned().unwrap_or_else(|| id.to_owned()),
                index,
                torn,
                grab,
                window_point: drag.window_point(),
                screen_point: drag.screen_point(),
            };
            cb(s.reborrow(), ev, tx);
        }
        match outcome {
            TabDragOutcome::Commit(TabDragCommit::Reorder { from, to }) => {
                if let Some(cb) = &self.on_reorder {
                    cb(s, from, to, tx);
                }
            }
            TabDragOutcome::DropOnto { from, to } => {
                if let Some(cb) = &self.on_drop {
                    let ev = TabDropOnto {
                        id: ids.get(from).cloned().unwrap_or_else(|| id.to_owned()),
                        index: from,
                        target_id: ids.get(to).cloned().unwrap_or_default(),
                        target_index: to,
                    };
                    cb(s, ev, tx);
                }
            }
            TabDragOutcome::TearOut {
                from,
                offset,
                window_point,
                screen_point,
            } => {
                if let Some(cb) = &self.on_tear {
                    let ev = TabTearOut {
                        id: ids.get(from).cloned().unwrap_or_else(|| id.to_owned()),
                        index: from,
                        offset,
                        window_point,
                        screen_point,
                    };
                    cb(s, ev, tx);
                }
            }
            TabDragOutcome::Commit(TabDragCommit::Cancelled { from }) => {
                if let Some(cb) = &self.on_cancel {
                    cb(s, from, id, tx);
                }
            }
            TabDragOutcome::Commit(TabDragCommit::None) => {}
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