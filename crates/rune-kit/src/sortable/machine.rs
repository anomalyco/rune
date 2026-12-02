//! Explicit state machine (`rune::machine::Effects`) driving [`SortableList`](super::SortableList):
//! `Idle -> Pressed -> PointerDragging -> Idle` for pointer drags with edge auto-scroll, and
//! `Idle -> KeyboardLifted -> Idle` (plus direct `Alt+Arrow` / assistive-action steps) with live
//! screen-reader announcements.

use std::time::Duration;

use rune::machine::Effects;

use super::auto_scroll::{AutoScrollConfig, compute_auto_scroll};
use super::layout::{KeyboardStep, SortableLayout, resolve_pointer_target, step_keyboard_target};

/// Points the pointer travels before a press on a sortable item becomes a drag.
const SLOP: f32 = 4.0;

/// How keyboard reordering behaves on focused items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SortableKeyboardMode {
    /// `Space`/`Enter` enters lift-move-drop mode (`ArrowUp`/`ArrowDown`/`Home`/`End` to move,
    /// `Enter`/`Space` to drop, `Escape` to cancel), `Alt+ArrowUp`/`Alt+ArrowDown` moves
    /// immediately by one slot, and AccessKit exposes `"Move up"` / `"Move down"` custom actions.
    #[default]
    Standard,
    /// Leaves bare `Space`/`Enter` untouched for item activation; `Alt+ArrowUp`/`Alt+ArrowDown`
    /// and AccessKit `"Move up"` / `"Move down"` actions reorder items directly.
    AltArrowsOnly,
    /// Disables keyboard reordering (pointer drag only).
    Disabled,
}

/// A committed reorder within one list/group or across two groups.
///
/// `to_index` is the post-removal destination index in `to_group`, matching:
/// `let item = from.remove(mv.from_index); to.insert(mv.to_index, item);`
/// for both same-group and cross-group moves (including `to_index == 0` into an empty group and
/// `to_index == to.len()` when appending via a group header).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SortableMove {
    pub item_id: String,
    pub from_group: Option<String>,
    pub from_index: usize,
    pub to_group: Option<String>,
    pub to_index: usize,
}

impl SortableMove {
    /// Returns `true` when source and destination are identical.
    pub fn is_noop(&self) -> bool {
        self.from_group == self.to_group && self.from_index == self.to_index
    }
}

/// Where an active pointer drag or keyboard lift will land if dropped now.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SortableTarget {
    /// Target group id (`None` in a flat, ungrouped list).
    pub group: Option<String>,
    /// Post-removal destination index in `group`.
    pub index: usize,
    /// Visual insertion gap in the current (pre-removal) layout of `group` (`0..=group_len`).
    pub gap: usize,
    /// `true` when targeting a group header (which appends to that group on drop).
    pub on_header: bool,
}

/// Which element a scroll-into-view effect asks to reveal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SortableReveal {
    Item(String),
    Group(String),
}

/// Tracks lost pointer releases while an item is held (`Pressed` or `PointerDragging`), mirroring
/// `crate::grip::Grip`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ReleaseGuard {
    heard: Option<[f32; 2]>,
    unheard: Option<[f32; 2]>,
}

impl ReleaseGuard {
    fn new(at: [f32; 2]) -> Self {
        Self { heard: Some(at), unheard: None }
    }

    fn drag_heard(&mut self, at: [f32; 2]) {
        self.heard = Some(at);
        self.unheard = None;
    }

    /// Returns `true` when a second distinct pointer move went unheard by the drag handler,
    /// proving the release was lost.
    fn observe(&mut self, at: [f32; 2]) -> bool {
        if self.heard == Some(at) {
            return false;
        }
        match self.unheard {
            Some(prev) if prev != at => true,
            _ => {
                self.unheard = Some(at);
                false
            }
        }
    }
}

/// Active phase of a [`SortableState`] machine. Each variant holds only the data valid in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SortablePhase {
    #[default]
    Idle,
    /// The primary button went down on an item and has not yet travelled past the drag slop.
    Pressed {
        item_id: String,
        item_label: String,
        from_group: Option<String>,
        from_index: usize,
        start_point: [f32; 2],
        grab_offset: [f32; 2],
    },
    /// Active pointer drag.
    PointerDragging {
        item_id: String,
        item_label: String,
        from_group: Option<String>,
        from_index: usize,
        start_point: [f32; 2],
        pointer: [f32; 2],
        grab_offset: [f32; 2],
        target: Option<SortableTarget>,
    },
    /// Active keyboard lift-move-drop session.
    KeyboardLifted {
        item_id: String,
        item_label: String,
        from_group: Option<String>,
        from_index: usize,
        target: SortableTarget,
    },
}

/// Inputs fed into [`SortableState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEvent {
    PointerDown {
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        point: [f32; 2],
        grab_offset: [f32; 2],
    },
    PointerMove {
        point: [f32; 2],
        /// Seconds elapsed for edge auto-scroll (`0.0` skips auto-scroll, e.g. final pre-drop sync).
        dt_secs: f32,
        /// `true` when triggered by `Tx::drag_repeat_after` while the pointer is held still.
        repeat: bool,
    },
    PointerUp {
        cancelled: bool,
    },
    /// Pointer move observed by any item while held, for lost-release recovery.
    ObservePointer {
        point: [f32; 2],
    },
    /// Enter keyboard lift-move-drop mode for the focused item.
    KeyboardLift {
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
    },
    /// Move the keyboard-lifted target slot (`ArrowUp`/`ArrowDown`/`Home`/`End`).
    KeyboardStep(KeyboardStep),
    /// Immediately move an item one step (`Alt+ArrowUp`/`Alt+ArrowDown` or AccessKit action).
    KeyboardDirectMove {
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        step: KeyboardStep,
    },
    /// Commit a keyboard-lifted reorder (`Enter`/`Space`).
    KeyboardCommit,
    /// Cancel any active pointer drag or keyboard lift (`Escape`, blur, or programmatic cancel).
    Cancel,
}

/// Side effects requested by [`SortableState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEffect {
    /// Apply this move to the app's data model.
    Commit(SortableMove),
    /// Scroll the enclosing viewport instantly to vertical offset `y`.
    ScrollTo(f32),
    /// Schedule the next drag-repeat tick for smooth edge auto-scroll.
    DragRepeatAfter(Duration),
    /// Reveal an item or group during/after keyboard reordering.
    ScrollIntoView(SortableReveal),
    /// Keep keyboard focus on the moved item (`item_id`).
    Focus(String),
    /// Live ARIA announcement text (`Tx::announce(..., LiveRegion::Polite)`).
    Announce(String),
}

/// App-owned sortable list state (`SortableState::new()`), driven by an explicit state machine.
#[derive(Clone, Debug, PartialEq)]
pub struct SortableState {
    phase: SortablePhase,
    guard: ReleaseGuard,
    auto_scroll: AutoScrollConfig,
    cancel_x: Option<f32>,
    last_announcement: Option<String>,
}

impl Default for SortableState {
    fn default() -> Self {
        Self::new()
    }
}

impl SortableState {
    /// Creates an idle [`SortableState`] with default edge auto-scroll settings.
    pub fn new() -> Self {
        Self {
            phase: SortablePhase::Idle,
            guard: ReleaseGuard::default(),
            auto_scroll: AutoScrollConfig::default(),
            cancel_x: None,
            last_announcement: None,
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

    /// Current auto-scroll configuration.
    pub fn auto_scroll_config(&self) -> &AutoScrollConfig {
        &self.auto_scroll
    }

    /// Current state-machine phase.
    pub fn phase(&self) -> &SortablePhase {
        &self.phase
    }

    /// Whether a pointer drag or keyboard lift is currently active.
    pub fn is_active(&self) -> bool {
        matches!(self.phase, SortablePhase::PointerDragging { .. } | SortablePhase::KeyboardLifted { .. })
    }

    /// Whether a pointer button is currently held (`Pressed` or `PointerDragging`).
    pub fn is_held(&self) -> bool {
        matches!(self.phase, SortablePhase::Pressed { .. } | SortablePhase::PointerDragging { .. })
    }

    /// The id of the item currently being dragged or keyboard-lifted, if any.
    pub fn dragging_id(&self) -> Option<&str> {
        match &self.phase {
            SortablePhase::PointerDragging { item_id, .. }
            | SortablePhase::KeyboardLifted { item_id, .. } => Some(item_id),
            SortablePhase::Idle | SortablePhase::Pressed { .. } => None,
        }
    }

    /// The id of the item currently lifted via keyboard mode, if any.
    pub fn keyboard_lifted_id(&self) -> Option<&str> {
        match &self.phase {
            SortablePhase::KeyboardLifted { item_id, .. } => Some(item_id),
            _ => None,
        }
    }

    /// Where the active drag or keyboard lift would land if dropped now.
    pub fn target(&self) -> Option<&SortableTarget> {
        match &self.phase {
            SortablePhase::PointerDragging { target, .. } => target.as_ref(),
            SortablePhase::KeyboardLifted { target, .. } => Some(target),
            SortablePhase::Idle | SortablePhase::Pressed { .. } => None,
        }
    }

    /// Pointer travel `[dx, dy]` from the press point while pointer-dragging.
    pub fn pointer_delta(&self) -> Option<[f32; 2]> {
        match &self.phase {
            SortablePhase::PointerDragging { start_point, pointer, .. } => {
                Some([pointer[0] - start_point[0], pointer[1] - start_point[1]])
            }
            _ => None,
        }
    }

    /// The most recent ARIA announcement text emitted by the state machine.
    pub fn announcement(&self) -> Option<&str> {
        self.last_announcement.as_deref()
    }

    /// Cancels any active pointer drag or keyboard lift.
    pub fn cancel(&mut self) -> Effects<SortableEffect> {
        self.step(SortableEvent::Cancel, &SortableLayout::default())
    }

    /// Advances the state machine by one event against the current measured `layout`, returning
    /// the effects the caller should carry out.
    pub fn step(&mut self, event: SortableEvent, layout: &SortableLayout) -> Effects<SortableEffect> {
        match event {
            SortableEvent::PointerDown { item_id, item_label, group, index, point, grab_offset } => {
                self.guard = ReleaseGuard::new(point);
                self.phase = SortablePhase::Pressed {
                    item_id,
                    item_label,
                    from_group: group,
                    from_index: index,
                    start_point: point,
                    grab_offset,
                };
                Effects::none()
            }

            SortableEvent::PointerMove { point, dt_secs, repeat } => {
                self.step_pointer_move(point, dt_secs, repeat, layout)
            }

            SortableEvent::PointerUp { cancelled } => self.step_pointer_up(cancelled),

            SortableEvent::ObservePointer { point } => {
                let lost = self.is_held() && self.guard.observe(point);
                if lost {
                    self.phase = SortablePhase::Idle;
                    self.guard = ReleaseGuard::default();
                }
                Effects::none()
            }

            SortableEvent::KeyboardLift { item_id, item_label, group, index } => {
                let target = SortableTarget {
                    group: group.clone(),
                    index,
                    gap: index,
                    on_header: false,
                };
                let msg = format_lift_announcement(&item_label, &target, layout, group.as_deref());
                self.last_announcement = Some(msg.clone());
                self.phase = SortablePhase::KeyboardLifted {
                    item_id,
                    item_label,
                    from_group: group,
                    from_index: index,
                    target,
                };
                Effects::one(SortableEffect::Announce(msg))
            }

            SortableEvent::KeyboardStep(step) => self.step_keyboard_move(step, layout),

            SortableEvent::KeyboardDirectMove { item_id, item_label, group, index, step } => {
                self.step_keyboard_direct(item_id, item_label, group, index, step, layout)
            }

            SortableEvent::KeyboardCommit => self.step_keyboard_commit(layout),

            SortableEvent::Cancel => self.step_cancel(),
        }
    }

    fn step_pointer_move(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        layout: &SortableLayout,
    ) -> Effects<SortableEffect> {
        if !point[0].is_finite() || !point[1].is_finite() {
            return Effects::none();
        }

        // Promote Pressed -> PointerDragging once past slop.
        if let SortablePhase::Pressed {
            item_id,
            item_label,
            from_group,
            from_index,
            start_point,
            grab_offset,
        } = &mut self.phase
        {
            self.guard.drag_heard(point);
            let dx = point[0] - start_point[0];
            let dy = point[1] - start_point[1];
            if dx.hypot(dy) < SLOP {
                return Effects::none();
            }
            let outside = self.cancel_x.is_some_and(|max| dx.abs() > max);
            let target = if outside {
                None
            } else {
                resolve_pointer_target(layout, from_group.as_deref(), *from_index, point[1])
            };
            self.phase = SortablePhase::PointerDragging {
                item_id: item_id.clone(),
                item_label: item_label.clone(),
                from_group: from_group.clone(),
                from_index: *from_index,
                start_point: *start_point,
                pointer: point,
                grab_offset: *grab_offset,
                target,
            };
        }

        let SortablePhase::PointerDragging {
            from_group,
            from_index,
            start_point,
            pointer,
            target,
            ..
        } = &mut self.phase
        else {
            return Effects::none();
        };

        if !repeat {
            self.guard.drag_heard(point);
        }
        *pointer = point;

        let dx = point[0] - start_point[0];
        let outside = self.cancel_x.is_some_and(|max| dx.abs() > max);
        *target = if outside {
            None
        } else {
            resolve_pointer_target(layout, from_group.as_deref(), *from_index, point[1])
        };

        if outside || dt_secs <= 0.0 {
            return Effects::none();
        }

        let Some(viewport_rect) = layout.viewport_rect else {
            return Effects::none();
        };
        if let Some(step) = compute_auto_scroll(
            &self.auto_scroll,
            point[1],
            viewport_rect,
            layout.scroll_offset,
            layout.max_scroll,
            dt_secs,
        ) {
            return Effects::two(
                SortableEffect::ScrollTo(step.next_offset),
                SortableEffect::DragRepeatAfter(step.repeat_after),
            );
        }

        Effects::none()
    }

    fn step_pointer_up(&mut self, cancelled: bool) -> Effects<SortableEffect> {
        self.guard = ReleaseGuard::default();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        match prev {
            SortablePhase::PointerDragging {
                item_id,
                from_group,
                from_index,
                target: Some(target),
                ..
            } if !cancelled => {
                let mv = SortableMove {
                    item_id,
                    from_group,
                    from_index,
                    to_group: target.group,
                    to_index: target.index,
                };
                if mv.is_noop() { Effects::none() } else { Effects::one(SortableEffect::Commit(mv)) }
            }
            _ => Effects::none(),
        }
    }

    fn step_keyboard_move(
        &mut self,
        step: KeyboardStep,
        layout: &SortableLayout,
    ) -> Effects<SortableEffect> {
        let SortablePhase::KeyboardLifted {
            item_label,
            from_group,
            from_index,
            target,
            ..
        } = &mut self.phase
        else {
            return Effects::none();
        };

        let Some(next) = step_keyboard_target(layout, from_group.as_deref(), *from_index, target, step) else {
            return Effects::none();
        };
        if next == *target {
            return Effects::none();
        }
        *target = next.clone();

        let msg = format_move_preview_announcement(item_label, &next, layout, from_group.as_deref());
        self.last_announcement = Some(msg.clone());
        let mut effects = Effects::one(SortableEffect::Announce(msg));
        if let Some(reveal) = reveal_for_target(&next, layout) {
            effects.push(SortableEffect::ScrollIntoView(reveal));
        }
        effects
    }

    fn step_keyboard_direct(
        &mut self,
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        step: KeyboardStep,
        layout: &SortableLayout,
    ) -> Effects<SortableEffect> {
        let current = SortableTarget {
            group: group.clone(),
            index,
            gap: index,
            on_header: false,
        };
        let Some(next) = step_keyboard_target(layout, group.as_deref(), index, &current, step) else {
            return Effects::none();
        };
        let mv = SortableMove {
            item_id: item_id.clone(),
            from_group: group.clone(),
            from_index: index,
            to_group: next.group.clone(),
            to_index: next.index,
        };
        if mv.is_noop() {
            return Effects::none();
        }
        self.phase = SortablePhase::Idle;
        let msg = format_direct_move_announcement(&item_label, &next, layout, group.as_deref());
        self.last_announcement = Some(msg.clone());
        let mut effects = Effects::one(SortableEffect::Commit(mv));
        effects.push(SortableEffect::Focus(item_id.clone()));
        effects.push(SortableEffect::ScrollIntoView(SortableReveal::Item(item_id)));
        effects.push(SortableEffect::Announce(msg));
        effects
    }

    fn step_keyboard_commit(&mut self, layout: &SortableLayout) -> Effects<SortableEffect> {
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        let SortablePhase::KeyboardLifted {
            item_id,
            item_label,
            from_group,
            from_index,
            target,
        } = prev
        else {
            return Effects::none();
        };

        let mv = SortableMove {
            item_id: item_id.clone(),
            from_group: from_group.clone(),
            from_index,
            to_group: target.group.clone(),
            to_index: target.index,
        };
        if mv.is_noop() {
            let msg = format_kept_announcement(&item_label, &target, layout, from_group.as_deref());
            self.last_announcement = Some(msg.clone());
            return Effects::one(SortableEffect::Announce(msg));
        }

        let msg = format_drop_announcement(&item_label, &target, layout, from_group.as_deref());
        self.last_announcement = Some(msg.clone());
        let mut effects = Effects::one(SortableEffect::Commit(mv));
        effects.push(SortableEffect::Focus(item_id.clone()));
        effects.push(SortableEffect::ScrollIntoView(SortableReveal::Item(item_id)));
        effects.push(SortableEffect::Announce(msg));
        effects
    }

    fn step_cancel(&mut self) -> Effects<SortableEffect> {
        self.guard = ReleaseGuard::default();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        match prev {
            SortablePhase::KeyboardLifted { item_label, .. } => {
                let msg = format!("Reorder cancelled. {item_label} returned to original position.");
                self.last_announcement = Some(msg.clone());
                Effects::one(SortableEffect::Announce(msg))
            }
            SortablePhase::Pressed { .. } | SortablePhase::PointerDragging { .. } | SortablePhase::Idle => {
                Effects::none()
            }
        }
    }
}

fn reveal_for_target(target: &SortableTarget, layout: &SortableLayout) -> Option<SortableReveal> {
    let g = layout.group(target.group.as_deref())?;
    if !g.collapsed && !g.items.is_empty() {
        let idx = target.gap.min(g.items.len() - 1);
        return Some(SortableReveal::Item(g.items[idx].id.clone()));
    }
    g.id.as_ref().map(|id| SortableReveal::Group(id.clone()))
}

fn target_set_size(target: &SortableTarget, layout: &SortableLayout, from_group: Option<&str>) -> usize {
    let Some(g) = layout.group(target.group.as_deref()) else {
        return target.index + 1;
    };
    if target.group.as_deref() == from_group {
        g.items.len().max(1)
    } else {
        g.items.len() + 1
    }
}

fn group_name<'a>(target: &'a SortableTarget, layout: &'a SortableLayout) -> Option<&'a str> {
    let gid = target.group.as_deref()?;
    layout
        .group(Some(gid))
        .map(|g| if g.label.is_empty() { gid } else { g.label.as_str() })
        .or(Some(gid))
}

fn format_lift_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!(
            "Picked up {label} in {g}, position {pos} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
        ),
        None => format!(
            "Picked up {label}, position {pos} of {total}. Use Up and Down arrows to move, Enter or Space to drop, Escape to cancel."
        ),
    }
}

fn format_move_preview_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("{label}, {g}, position {pos} of {total}"),
        None => format!("{label}, position {pos} of {total}"),
    }
}

fn format_drop_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("Dropped {label} in {g}, position {pos} of {total}"),
        None => format!("Dropped {label} at position {pos} of {total}"),
    }
}

fn format_kept_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("{label} kept in {g}, position {pos} of {total}"),
        None => format!("{label} kept at position {pos} of {total}"),
    }
}

fn format_direct_move_announcement(
    label: &str,
    target: &SortableTarget,
    layout: &SortableLayout,
    from_group: Option<&str>,
) -> String {
    let pos = target.index + 1;
    let total = target_set_size(target, layout, from_group);
    match group_name(target, layout) {
        Some(g) => format!("Moved {label} to {g}, position {pos} of {total}"),
        None => format!("Moved {label} to position {pos} of {total}"),
    }
}
