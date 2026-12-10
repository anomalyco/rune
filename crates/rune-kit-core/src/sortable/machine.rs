//! Explicit state machine (`rune::machine::Effects`) driving [`SortableList`](super::SortableList):
//! `Idle -> Pressed -> PointerDragging -> Idle` for pointer drags with edge auto-scroll, and
//! `Idle -> KeyboardLifted -> Idle` (plus direct `Alt+Arrow` / assistive-action steps) with live
//! screen-reader announcements.

use rune::machine::Effects;

use super::announce::format_lift_announcement;
use super::auto_scroll::{AutoScrollConfig, MAX_AUTO_SCROLL_DT};
use super::labels::LabelsFn;
use super::layout::{SortableLayout, find_item_rect};
pub(crate) use super::types::PointerCommit;
use super::types::{DropOntoTarget, ReleaseGuard};
pub use super::types::{
    SortableDropOnto, SortableEffect, SortableEvent, SortableKeyboardMode, SortableMove, SortableMultiMove,
    SortablePhase, SortableReveal, SortableTarget,
};

mod drag_source;
mod pointer;
mod query;

pub(crate) use drag_source::{DragSource, LayoutDragSource};

/// Points the pointer travels before a press on a sortable item becomes a drag.
pub(super) const SLOP: f32 = 4.0;

/// App-owned sortable list state (`SortableState::new()`), driven by an explicit state machine.
#[derive(Debug, PartialEq)]
pub struct SortableState {
    pub(super) phase: SortablePhase,
    pub(super) guard: ReleaseGuard,
    pub(super) auto_scroll: AutoScrollConfig,
    pub(super) cancel_x: Option<f32>,
    pub(super) last_announcement: Option<String>,
    pub(super) start_scroll_offset: f32,
    pub(super) current_scroll_offset: f32,
    pub(super) dragged_rect: Option<[f32; 4]>,
    pub(super) auto_scroll_clock: Option<f64>,
    pub(super) dragged_ids: Vec<String>,
    pub(super) target_noop: bool,
    pub(super) drop_onto: Option<DropOntoTarget>,
}

impl Clone for SortableState {
    fn clone(&self) -> Self {
        Self {
            phase: self.phase.clone(),
            guard: self.guard,
            auto_scroll: self.auto_scroll,
            cancel_x: self.cancel_x,
            last_announcement: self.last_announcement.clone(),
            start_scroll_offset: self.start_scroll_offset,
            current_scroll_offset: self.current_scroll_offset,
            dragged_rect: self.dragged_rect,
            auto_scroll_clock: self.auto_scroll_clock,
            dragged_ids: self.dragged_ids.clone(),
            target_noop: self.target_noop,
            drop_onto: self.drop_onto.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.phase.clone_from(&source.phase);
        self.guard = source.guard;
        self.auto_scroll = source.auto_scroll;
        self.cancel_x = source.cancel_x;
        match (&mut self.last_announcement, &source.last_announcement) {
            (Some(dst), Some(src)) => {
                dst.clone_from(src);
                if dst.capacity() > 1024 && dst.len() < 256 {
                    dst.shrink_to(1024);
                }
            }
            (_, Some(src)) => self.last_announcement = Some(src.clone()),
            (dst, None) => *dst = None,
        }
        self.start_scroll_offset = source.start_scroll_offset;
        self.current_scroll_offset = source.current_scroll_offset;
        self.dragged_rect = source.dragged_rect;
        self.auto_scroll_clock = source.auto_scroll_clock;
        self.dragged_ids.clone_from(&source.dragged_ids);
        self.target_noop = source.target_noop;
        match (&mut self.drop_onto, &source.drop_onto) {
            (Some(dst), Some(src)) => {
                dst.target_id.clone_from(&src.target_id);
                dst.target_group.clone_from(&src.target_group);
            }
            (_, Some(src)) => self.drop_onto = Some(src.clone()),
            (dst, None) => *dst = None,
        }
    }
}

impl Default for SortableState {
    fn default() -> Self {
        Self::new()
    }
}

impl SortableState {
    /// Creates an idle [`SortableState`] with default display-frame-paced edge auto-scroll.
    pub fn new() -> Self {
        Self {
            phase: SortablePhase::Idle,
            guard: ReleaseGuard::default(),
            auto_scroll: AutoScrollConfig::default(),
            cancel_x: None,
            last_announcement: None,
            start_scroll_offset: 0.0,
            current_scroll_offset: 0.0,
            dragged_rect: None,
            auto_scroll_clock: None,
            dragged_ids: Vec::new(),
            target_noop: false,
            drop_onto: None,
        }
    }

    /// Configures edge auto-scroll during pointer drags.
    pub fn auto_scroll(mut self, config: AutoScrollConfig) -> Self {
        self.auto_scroll = config;
        self
    }

    /// Cancels a pointer drop while the pointer is farther than `max_dx` points horizontally from
    /// where the press began. Negative values clamp to `0.0`.
    pub fn cancel_outside_x(mut self, max_dx: f32) -> Self {
        self.cancel_x = Some(if max_dx.is_finite() { max_dx.max(0.0) } else { 0.0 });
        self
    }

    /// Makes `id` the only dragged id, keeping `dragged_ids`' allocation across drags.
    fn set_single_dragged_id(&mut self, id: &str) {
        self.dragged_ids.clear();
        self.dragged_ids.push(id.to_owned());
    }
    pub(super) fn set_announcement(&mut self, msg: &str) {
        let buf = self.last_announcement.get_or_insert_with(String::new);
        buf.clear();
        buf.push_str(msg);
        if buf.capacity() > 1024 && buf.len() < 256 {
            buf.shrink_to(1024);
        }
    }

    /// Cancels any active pointer drag or keyboard lift.
    pub fn cancel(&mut self) -> Effects<SortableEffect> {
        self.step(SortableEvent::Cancel, &SortableLayout::default())
    }

    /// Returns whether `pointer_x` is outside [`Self::cancel_outside_x`] for the active drag.
    pub(crate) fn is_outside_cancel_x(&self, pointer_x: f32) -> bool {
        let Some(max) = self.cancel_x else {
            return false;
        };
        let start_x = match &self.phase {
            SortablePhase::Pressed { start_point, .. } | SortablePhase::PointerDragging { start_point, .. } => {
                start_point[0]
            }
            _ => return false,
        };
        (pointer_x - start_x).abs() > max
    }

    /// Computes elapsed seconds since the previous auto-scroll frame sample on `clock_secs`.
    pub(crate) fn step_auto_scroll_clock(&mut self, clock_secs: f64, in_edge_zone: bool) -> f32 {
        if !in_edge_zone || !clock_secs.is_finite() {
            self.auto_scroll_clock = None;
            return 0.0;
        }
        match self.auto_scroll_clock {
            None => {
                self.auto_scroll_clock = Some(clock_secs);
                0.0
            }
            Some(prev) => {
                let raw = clock_secs - prev;
                if raw <= 0.0 {
                    return 0.0;
                }
                self.auto_scroll_clock = Some(clock_secs);
                let cap = MAX_AUTO_SCROLL_DT.max(self.auto_scroll.interval.as_secs_f32());
                (raw as f32).clamp(0.0, cap)
            }
        }
    }

    pub(super) fn reset_drag_tracking(&mut self) {
        self.start_scroll_offset = 0.0;
        self.current_scroll_offset = 0.0;
        self.dragged_rect = None;
        self.auto_scroll_clock = None;
        self.dragged_ids.clear();
        self.target_noop = false;
        self.drop_onto = None;
    }

    /// Recovers back to [`SortablePhase::Idle`] if two distinct pointer moves go unheard while held.
    pub(crate) fn observe_pointer(&mut self, point: [f32; 2]) {
        if self.is_held() && self.guard.observe(point) {
            self.phase = SortablePhase::Idle;
            self.guard = ReleaseGuard::default();
            self.reset_drag_tracking();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_pointer_down(
        &mut self,
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        point: [f32; 2],
        grab_offset: [f32; 2],
        item_rect: Option<[f32; 4]>,
        scroll_offset: f32,
    ) {
        self.guard = ReleaseGuard::new(point);
        self.start_scroll_offset = scroll_offset;
        self.current_scroll_offset = scroll_offset;
        self.dragged_rect = item_rect;
        self.auto_scroll_clock = None;
        self.set_single_dragged_id(&item_id);
        self.target_noop = true;
        self.drop_onto = None;
        self.phase = SortablePhase::Pressed {
            item_id,
            item_label,
            from_group: group,
            from_index: index,
            start_point: point,
            grab_offset,
        };
    }

    /// Advances the state machine by one event against the current measured `layout`, returning
    /// the effects the caller should carry out.
    pub fn step(&mut self, event: SortableEvent, layout: &SortableLayout) -> Effects<SortableEffect> {
        self.step_with_labels(event, layout, None)
    }

    pub(crate) fn step_with_labels(
        &mut self,
        event: SortableEvent,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
    ) -> Effects<SortableEffect> {
        match event {
            SortableEvent::PointerDown { item_id, item_label, group, index, point, grab_offset } => {
                let rect = find_item_rect(layout, group.as_deref(), index, &item_id);
                self.begin_pointer_down(
                    item_id,
                    item_label,
                    group,
                    index,
                    point,
                    grab_offset,
                    rect,
                    layout.scroll_offset,
                );
                Effects::none()
            }

            SortableEvent::PointerMove { point, dt_secs, repeat } => {
                self.step_pointer_move_with_drop_onto(point, dt_secs, repeat, layout, &[])
            }

            SortableEvent::PointerUp { cancelled } => self.commit_pointer_up(cancelled, layout).0,

            SortableEvent::ObservePointer { point } => {
                self.observe_pointer(point);
                Effects::none()
            }

            SortableEvent::KeyboardLift { item_id, item_label, group, index } => {
                self.reset_drag_tracking();
                self.set_single_dragged_id(&item_id);
                self.target_noop = true;
                let target = SortableTarget { group: group.clone(), index, gap: index, on_header: false };
                let msg = format_lift_announcement(&item_label, &target, layout, group.as_deref(), labels);
                self.set_announcement(&msg);
                self.phase =
                    SortablePhase::KeyboardLifted { item_id, item_label, from_group: group, from_index: index, target };
                Effects::one(SortableEffect::Announce(msg))
            }

            SortableEvent::KeyboardStep(step) => self.step_keyboard_move(step, layout, labels),

            SortableEvent::KeyboardDirectMove { item_id, item_label, group, index, step } => {
                self.step_keyboard_direct(item_id, item_label, group, index, step, layout, labels)
            }

            SortableEvent::KeyboardCommit => self.step_keyboard_commit(layout, labels),

            SortableEvent::Cancel => self.step_cancel(labels),
        }
    }

}
