//! Zero-chrome headless state machine for drag-to-reorder and accessible keyboard-reorderable
//! lists, groups, and hierarchical drop-onto targets.
//!
//! Callers own a [`SortableState`] value directly (zero `thread_local!` storage, zero
//! `Instant::now` calls) and drive transitions with [`SortableState::step`],
//! [`SortableState::handle_key`], or [`SortableState::handle_key_in_groups`], receiving
//! deterministic [`Effects<SortableEffect>`] values to commit moves, restore cancelled order,
//! scroll viewports, focus items, and announce changes via [`rune::Tx::announce`].

mod announce;
mod auto_scroll;
mod layout;

pub use announce::{
    SortableAnnounceFn, SortableAnnouncement, announce_sortable, aria_sortable_item,
    aria_sortable_list, default_sortable_announcement,
};
pub use auto_scroll::{
    AutoScrollConfig, AutoScrollStep, DEFAULT_EDGE_ZONE, DEFAULT_INTERVAL, DEFAULT_MAX_SPEED,
    DEFAULT_MIN_SPEED, MAX_AUTO_SCROLL_DT, compute_auto_scroll, compute_auto_scroll_axis,
};
pub use layout::{
    SortableAxis, SortableGroupBounds, SortableItemBounds, SortableTarget, apply_multi_move,
    apply_single_move, is_multi_move_noop, resolve_sortable_target,
    resolve_sortable_target_in_groups, step_keyboard_in_groups,
};

use std::rc::Rc;

use rune::machine::Effects;

use announce::{AnnouncementFormatter, CanDropOntoPredicate};
use layout::{any_dragged_in_locked_group, is_group_locked};

/// Pointer travel in points required before a press transitions into an active drag.
pub const SORTABLE_DRAG_SLOP: f32 = 4.0;

fn is_finite_point(pointer: [f32; 2]) -> bool {
    pointer[0].is_finite() && pointer[1].is_finite()
}

fn sanitize_scroll_offset(offset: f32) -> f32 {
    if offset.is_finite() && offset > 0.0 { offset } else { 0.0 }
}

/// How keyboard reordering behaves on focused sortable items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SortableKeyboardMode {
    /// `Space`/`Enter` toggles lift-move-drop (`Arrow`/`Home`/`End` to move, `Space`/`Enter` to
    /// drop, `Escape` to cancel), and `Alt+Arrow` reorders immediately by one slot.
    #[default]
    Standard,
    /// Leaves bare `Space`/`Enter` untouched for item activation; `Alt+Arrow` reorders directly.
    AltArrowsOnly,
    /// Disables keyboard reordering (pointer drag only).
    Disabled,
}

/// A committed single-item reorder within one list/group or across two groups.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SortableMove {
    /// Moved item identifier.
    pub item_id: String,
    /// Source group identifier (`None` for a flat list).
    pub from_group: Option<String>,
    /// Original 0-based index in `from_group`.
    pub from_index: usize,
    /// Destination group identifier (`None` for a flat list).
    pub to_group: Option<String>,
    /// Post-removal 0-based destination index in `to_group`.
    pub to_index: usize,
}

impl SortableMove {
    /// Returns `true` when source and destination are identical.
    pub fn is_noop(&self) -> bool {
        self.from_group == self.to_group && self.from_index == self.to_index
    }
}

/// A committed single- or multi-item reorder within one list/group or across groups.
///
/// `to_index` is the post-removal destination index in `to_group`: remove every id in `item_ids`
/// from its source group, preserving original order, then splice starting at `to_index`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SortableMultiMove {
    /// Moved item identifiers in original list order.
    pub item_ids: Vec<String>,
    /// Destination group identifier (`None` in a flat list).
    pub to_group: Option<String>,
    /// Post-removal insertion index in `to_group`.
    pub to_index: usize,
}

/// A committed single- or multi-item drop onto another item (for nesting or group creation).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SortableDropOnto {
    /// Dropped item identifiers in original list order.
    pub item_ids: Vec<String>,
    /// Identifier of the target item dropped onto.
    pub target_id: String,
    /// Group containing `target_id` (`None` in a flat list).
    pub target_group: Option<String>,
}

/// Current phase of a [`SortableState`] gesture.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SortablePhase {
    /// No active pointer or keyboard reorder gesture.
    #[default]
    Idle,
    /// Pointer button pressed on an item; waiting for travel beyond [`SORTABLE_DRAG_SLOP`].
    Pressed {
        /// All items carried if this press promotes to a drag (single item or multi-selection).
        item_ids: Vec<String>,
        /// Group of the pressed anchor item.
        group: Option<String>,
        /// Index of the pressed anchor item.
        index: usize,
        /// Pointer origin in layout/window points.
        origin: [f32; 2],
    },
    /// Active pointer drag.
    PointerDragging {
        /// Dragged item identifiers in original order.
        item_ids: Vec<String>,
        /// Original group of the anchor item (for cancellation restoration).
        origin_group: Option<String>,
        /// Original index of the anchor item (for cancellation restoration).
        origin_index: usize,
        /// Latest pointer coordinate.
        pointer: [f32; 2],
        /// Pointer coordinate where the gesture began.
        origin: [f32; 2],
        /// Current drop target (gap, group header, or drop-onto item).
        target: SortableTarget,
        /// Whether the pointer is outside `cancel_outside_cross` bounds or over a locked group.
        out_of_bounds: bool,
    },
    /// Active keyboard lift-move-drop session.
    KeyboardLifted {
        /// Lifted item identifier.
        item_id: String,
        /// Accessible label used in live-region announcements.
        label: String,
        /// Current target group containing the lifted item.
        group: Option<String>,
        /// Group when lifted (restored on `Escape` / `cancel()`).
        origin_group: Option<String>,
        /// Index when lifted (restored on `Escape` / `cancel()`).
        origin_index: usize,
        /// Total item count in `origin_group` when lifted.
        origin_len: usize,
        /// Current proposed post-removal index.
        current_index: usize,
        /// Total item count in the current target `group`.
        len: usize,
        /// Whether the current keyboard target sits on a collapsed group header.
        on_header: bool,
    },
}

/// Input events accepted by [`SortableState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEvent<'a> {
    /// Pointer press on a sortable item (pass multiple `item_ids` for multi-item drag).
    PointerDown {
        item_ids: Vec<String>,
        group: Option<String>,
        index: usize,
        pointer: [f32; 2],
        scroll_offset: f32,
    },
    /// Pointer movement with the latest item layout snapshot.
    PointerMove { pointer: [f32; 2], items: &'a [SortableItemBounds], scroll_offset: f32 },
    /// Pointer movement with item and group container bounds (empty, collapsed, locked groups).
    PointerMoveInGroups {
        pointer: [f32; 2],
        items: &'a [SortableItemBounds],
        groups: &'a [SortableGroupBounds],
        scroll_offset: f32,
    },
    /// Pointer release (set `cancelled = true` when Escape/focus-loss cancelled the drag).
    PointerUp { cancelled: bool },
    /// Advances frame-paced edge auto-scroll using caller-supplied monotonic time `now` (seconds).
    AutoScrollTick {
        now: f64,
        viewport_start: f32,
        viewport_extent: f32,
        max_scroll: f32,
        items: &'a [SortableItemBounds],
    },
    /// Advances frame-paced edge auto-scroll in a grouped sortable board.
    AutoScrollTickInGroups {
        now: f64,
        viewport_start: f32,
        viewport_extent: f32,
        max_scroll: f32,
        items: &'a [SortableItemBounds],
        groups: &'a [SortableGroupBounds],
    },
    /// Explicitly cancels any in-flight gesture and requests restoration to the starting order.
    Cancel,
}

/// Side effects emitted by [`SortableState::step`], [`SortableState::cancel`],
/// [`SortableState::handle_key`], and [`SortableState::handle_key_in_groups`].
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEffect {
    /// Apply this single- or multi-item move to the caller's list model.
    CommitMove(SortableMultiMove),
    /// Nest the dropped item(s) onto the target item.
    CommitDropOnto(SortableDropOnto),
    /// Gesture was cancelled; restore any live preview back to the original position.
    RestoreOrder { item_ids: Vec<String>, origin_group: Option<String>, origin_index: usize },
    /// Announce a status update to assistive technologies (`LiveRegion::Polite`).
    Announce(String),
    /// Move keyboard focus to the item with this identifier.
    FocusItem(String),
    /// Set the scroll viewport offset along the sortable axis.
    ScrollTo(f32),
}

/// Generates `self`-consuming builder setters, each keeping its own docs.
macro_rules! setters {
    ($($(#[$m:meta])* $name:ident($v:ident: $ty:ty) => $field:ident = $rhs:expr;)*) => {
        $($(#[$m])* pub fn $name(mut self, $v: $ty) -> Self { self.$field = $rhs; self })*
    };
}

/// Explicit caller-owned state machine for a sortable list or group set.
#[derive(Debug, PartialEq)]
pub struct SortableState {
    phase: SortablePhase,
    axis: SortableAxis,
    keyboard_mode: SortableKeyboardMode,
    auto_scroll: AutoScrollConfig,
    drop_onto_fraction: f32,
    cancel_cross: Option<f32>,
    scroll_offset: f32,
    last_scroll_clock: Option<f64>,
    last_announcement: Option<String>,
    swallow_click: bool,
    can_drop_onto: Option<CanDropOntoPredicate>,
    announcement_formatter: Option<AnnouncementFormatter>,
}

impl Clone for SortableState {
    fn clone(&self) -> Self {
        let mut state = Self::new();
        state.clone_from(self);
        state
    }

    fn clone_from(&mut self, source: &Self) {
        self.phase.clone_from(&source.phase);
        self.axis = source.axis;
        self.keyboard_mode = source.keyboard_mode;
        self.auto_scroll = source.auto_scroll;
        self.drop_onto_fraction = source.drop_onto_fraction;
        self.cancel_cross = source.cancel_cross;
        self.scroll_offset = source.scroll_offset;
        self.last_scroll_clock = source.last_scroll_clock;
        match &source.last_announcement {
            Some(src) => self.set_announcement(src),
            None => self.last_announcement = None,
        }
        self.swallow_click = source.swallow_click;
        self.can_drop_onto.clone_from(&source.can_drop_onto);
        self.announcement_formatter.clone_from(&source.announcement_formatter);
    }
}

impl Default for SortableState {
    fn default() -> Self {
        Self::new()
    }
}

impl SortableState {
    /// Creates an idle vertical [`SortableState`] with standard keyboard mode and default edge
    /// auto-scroll.
    pub fn new() -> Self {
        Self {
            phase: SortablePhase::Idle,
            axis: SortableAxis::Vertical,
            keyboard_mode: SortableKeyboardMode::Standard,
            auto_scroll: AutoScrollConfig::default(),
            drop_onto_fraction: 0.0,
            cancel_cross: None,
            scroll_offset: 0.0,
            last_scroll_clock: None,
            last_announcement: None,
            swallow_click: false,
            can_drop_onto: None,
            announcement_formatter: None,
        }
    }

    setters! {
        /// Sets the primary reorder axis.
        axis(axis: SortableAxis) => axis = axis;
        /// Sets the keyboard reorder mode.
        keyboard_mode(mode: SortableKeyboardMode) => keyboard_mode = mode;
        /// Configures edge auto-scroll during pointer drags.
        auto_scroll(config: AutoScrollConfig) => auto_scroll = config;
        /// Sets the fraction (`0.0..=0.8`) of an item's extent reserved for its centre `drop_onto`
        /// nesting zone (`0.0` disables drop-onto targeting).
        drop_onto_fraction(fraction: f32) => drop_onto_fraction =
            if fraction.is_finite() { fraction.clamp(0.0, 0.8) } else { 0.0 };
        /// Cancels a pointer drop when the pointer drifts farther than `max_delta` points along
        /// the cross axis from where the press began.
        cancel_outside_cross(max_delta: f32) => cancel_cross =
            Some(if max_delta.is_finite() { max_delta.max(0.0) } else { 0.0 });
    }

    /// Installs a dynamic `can_drop_onto(dragged_id, target_id) -> bool` cycle/compatibility guard.
    /// Every dragged id must satisfy the predicate; otherwise targeting falls back to midpoint gap.
    pub fn can_drop_onto(mut self, predicate: impl Fn(&str, &str) -> bool + 'static) -> Self {
        self.can_drop_onto = Some(CanDropOntoPredicate(Rc::new(predicate)));
        self
    }

    /// Installs a custom live-region announcement formatter (e.g. for localization).
    pub fn announcement_formatter(
        mut self,
        formatter: impl Fn(SortableAnnouncement<'_>) -> String + 'static,
    ) -> Self {
        self.announcement_formatter = Some(AnnouncementFormatter(Rc::new(formatter)));
        self
    }

    /// Installs a shared [`SortableAnnounceFn`] formatter (preserving `Rc::ptr_eq` equality).
    pub fn announcement_formatter_fn(mut self, formatter: SortableAnnounceFn) -> Self {
        self.announcement_formatter = Some(AnnouncementFormatter(formatter));
        self
    }

    /// Current gesture phase.
    pub fn phase(&self) -> &SortablePhase {
        &self.phase
    }

    /// Returns `true` during an active pointer drag.
    pub fn is_dragging(&self) -> bool {
        matches!(self.phase, SortablePhase::PointerDragging { .. })
    }

    /// Returns `true` during an active keyboard lift-move-drop session.
    pub fn is_keyboard_lifted(&self) -> bool {
        matches!(self.phase, SortablePhase::KeyboardLifted { .. })
    }

    /// Identifiers of the currently dragged item(s), or empty when idle / not yet past slop.
    pub fn dragged_ids(&self) -> &[String] {
        match &self.phase {
            SortablePhase::PointerDragging { item_ids, .. } => item_ids,
            SortablePhase::KeyboardLifted { item_id, .. } => std::slice::from_ref(item_id),
            SortablePhase::Idle | SortablePhase::Pressed { .. } => &[],
        }
    }

    /// Active drop target while dragging or keyboard-lifted.
    pub fn target(&self) -> Option<SortableTarget> {
        match &self.phase {
            SortablePhase::PointerDragging { target, out_of_bounds: false, .. } => {
                Some(target.clone())
            }
            SortablePhase::KeyboardLifted { group, current_index, on_header, .. } => {
                Some(SortableTarget {
                    group: group.clone(),
                    index: *current_index,
                    drop_onto: None,
                    on_header: *on_header,
                })
            }
            _ => None,
        }
    }

    /// Last live-region announcement produced by keyboard reorder transitions.
    pub fn last_announcement(&self) -> Option<&str> {
        self.last_announcement.as_deref()
    }

    fn format_announcement(&self, event: SortableAnnouncement<'_>) -> String {
        match &self.announcement_formatter {
            Some(fmt) => (fmt.0)(event),
            None => default_sortable_announcement(event),
        }
    }

    fn set_announcement(&mut self, msg: &str) {
        let buf = self.last_announcement.get_or_insert_with(String::new);
        buf.clear();
        buf.push_str(msg);
        if buf.capacity() > 1024 && buf.len() < 256 {
            buf.shrink_to(1024);
        }
    }

    /// Consumes the post-drag click suppression flag (`true` once immediately after a drag ends).
    pub fn take_swallow_click(&mut self) -> bool {
        std::mem::take(&mut self.swallow_click)
    }

    /// Current auto-scroll configuration.
    pub fn auto_scroll_config(&self) -> AutoScrollConfig {
        self.auto_scroll
    }

    /// Cancels any active pointer drag or keyboard lift and returns restoration / announcement
    /// effects.
    pub fn cancel(&mut self) -> Effects<SortableEffect> {
        self.cancel_with_group_label(None)
    }

    fn cancel_with_group_label(&mut self, origin_group_label: Option<&str>) -> Effects<SortableEffect> {
        self.last_scroll_clock = None;
        match std::mem::replace(&mut self.phase, SortablePhase::Idle) {
            SortablePhase::Idle | SortablePhase::Pressed { .. } => Effects::none(),
            SortablePhase::PointerDragging { item_ids, origin_group, origin_index, .. } => {
                self.swallow_click = true;
                Effects::one(SortableEffect::RestoreOrder { item_ids, origin_group, origin_index })
            }
            SortablePhase::KeyboardLifted {
                item_id,
                label,
                origin_group,
                origin_index,
                origin_len,
                ..
            } => {
                let msg = self.format_announcement(SortableAnnouncement::Cancelled {
                    label: &label,
                    group: origin_group_label.or(origin_group.as_deref()),
                    position: origin_index + 1,
                    total: origin_len,
                });
                self.set_announcement(&msg);
                let mut fx = Effects::none();
                fx.push(SortableEffect::RestoreOrder {
                    item_ids: vec![item_id.clone()],
                    origin_group,
                    origin_index,
                });
                fx.push(SortableEffect::FocusItem(item_id));
                fx.push(SortableEffect::Announce(msg));
                fx
            }
        }
    }

    /// Advances the state machine by one event and returns deterministic side effects.
    pub fn step(&mut self, event: SortableEvent<'_>) -> Effects<SortableEffect> {
        match event {
            SortableEvent::Cancel => self.cancel(),
            SortableEvent::PointerDown { item_ids, group, index, pointer, scroll_offset } => {
                self.swallow_click = false;
                self.last_scroll_clock = None;
                self.scroll_offset = sanitize_scroll_offset(scroll_offset);
                if item_ids.is_empty() || !is_finite_point(pointer) {
                    self.phase = SortablePhase::Idle;
                    return Effects::none();
                }
                self.phase = SortablePhase::Pressed { item_ids, group, index, origin: pointer };
                Effects::none()
            }
            SortableEvent::PointerMove { pointer, items, scroll_offset } => {
                self.scroll_offset = sanitize_scroll_offset(scroll_offset);
                self.handle_pointer_move(pointer, items, &[]);
                Effects::none()
            }
            SortableEvent::PointerMoveInGroups { pointer, items, groups, scroll_offset } => {
                self.scroll_offset = sanitize_scroll_offset(scroll_offset);
                self.handle_pointer_move(pointer, items, groups);
                Effects::none()
            }
            SortableEvent::PointerUp { cancelled } => {
                self.last_scroll_clock = None;
                if cancelled {
                    return self.cancel();
                }
                match std::mem::replace(&mut self.phase, SortablePhase::Idle) {
                    SortablePhase::Idle | SortablePhase::Pressed { .. } => Effects::none(),
                    lifted @ SortablePhase::KeyboardLifted { .. } => {
                        self.phase = lifted;
                        Effects::none()
                    }
                    SortablePhase::PointerDragging {
                        item_ids,
                        origin_group,
                        origin_index,
                        target,
                        out_of_bounds,
                        ..
                    } => {
                        self.swallow_click = true;
                        if out_of_bounds {
                            return Effects::one(SortableEffect::RestoreOrder {
                                item_ids,
                                origin_group,
                                origin_index,
                            });
                        }
                        if let Some(target_id) = target.drop_onto {
                            return Effects::one(SortableEffect::CommitDropOnto(
                                SortableDropOnto { item_ids, target_id, target_group: target.group },
                            ));
                        }
                        if item_ids.len() == 1
                            && target.group == origin_group
                            && target.index == origin_index
                        {
                            return Effects::none();
                        }
                        Effects::one(SortableEffect::CommitMove(SortableMultiMove {
                            item_ids,
                            to_group: target.group,
                            to_index: target.index,
                        }))
                    }
                }
            }
            SortableEvent::AutoScrollTick {
                now,
                viewport_start,
                viewport_extent,
                max_scroll,
                items,
            } => self.handle_auto_scroll_tick(now, viewport_start, viewport_extent, max_scroll, items, &[]),
            SortableEvent::AutoScrollTickInGroups {
                now,
                viewport_start,
                viewport_extent,
                max_scroll,
                items,
                groups,
            } => self.handle_auto_scroll_tick(
                now,
                viewport_start,
                viewport_extent,
                max_scroll,
                items,
                groups,
            ),
        }
    }

    fn handle_auto_scroll_tick(
        &mut self,
        now: f64,
        viewport_start: f32,
        viewport_extent: f32,
        max_scroll: f32,
        items: &[SortableItemBounds],
        groups: &[SortableGroupBounds],
    ) -> Effects<SortableEffect> {
        if !now.is_finite() {
            return Effects::none();
        }
        let pointer = match &mut self.phase {
            SortablePhase::PointerDragging {
                item_ids,
                origin_group,
                pointer,
                target,
                out_of_bounds,
                ..
            } => {
                if !groups.is_empty()
                    && (any_dragged_in_locked_group(
                        items,
                        groups,
                        item_ids,
                        origin_group.as_deref(),
                    ) || is_group_locked(groups, target.group.as_deref()))
                {
                    *out_of_bounds = true;
                    self.last_scroll_clock = None;
                    return Effects::none();
                }
                if *out_of_bounds {
                    self.last_scroll_clock = None;
                    return Effects::none();
                }
                *pointer
            }
            _ => {
                self.last_scroll_clock = None;
                return Effects::none();
            }
        };
        let Some(prev_t) = self.last_scroll_clock.replace(now) else {
            return Effects::none();
        };
        let dt = (now - prev_t) as f32;
        if let Some(step) = compute_auto_scroll_axis(
            self.axis.along(pointer),
            viewport_start,
            viewport_extent,
            self.scroll_offset,
            max_scroll,
            dt,
            self.auto_scroll,
        ) {
            self.scroll_offset = sanitize_scroll_offset(step.next_offset);
            self.handle_pointer_move(pointer, items, groups);
            return Effects::one(SortableEffect::ScrollTo(step.next_offset));
        }
        Effects::none()
    }

    fn handle_pointer_move(
        &mut self,
        pointer: [f32; 2],
        items: &[SortableItemBounds],
        groups: &[SortableGroupBounds],
    ) {
        if !is_finite_point(pointer) {
            return;
        }
        let (axis, fraction, cancel_cross) =
            (self.axis, self.drop_onto_fraction, self.cancel_cross);
        let pred: Option<&dyn Fn(&str, &str) -> bool> =
            self.can_drop_onto.as_ref().map(|p| &*p.0 as _);
        let resolve = |ids: &[String]| {
            resolve_sortable_target_in_groups(items, groups, ids, pointer, axis, fraction, pred)
        };
        let crossed = |origin: [f32; 2]| {
            cancel_cross.is_some_and(|max| (axis.cross(pointer) - axis.cross(origin)).abs() > max)
        };

        match &mut self.phase {
            SortablePhase::Pressed { item_ids, group, index, origin } => {
                if any_dragged_in_locked_group(items, groups, item_ids, group.as_deref()) {
                    self.phase = SortablePhase::Idle;
                    return;
                }
                if (pointer[0] - origin[0]).hypot(pointer[1] - origin[1]) < SORTABLE_DRAG_SLOP {
                    return;
                }
                let (origin_pt, origin_group, origin_index) = (*origin, group.take(), *index);
                let ids = std::mem::take(item_ids);
                let crossed_out = crossed(origin_pt);
                let resolved = if crossed_out { None } else { resolve(&ids) };
                let out_of_bounds = crossed_out || (!groups.is_empty() && resolved.is_none());
                let target = resolved
                    .unwrap_or_else(|| SortableTarget::gap(origin_group.clone(), origin_index));
                self.phase = SortablePhase::PointerDragging {
                    item_ids: ids,
                    origin_group,
                    origin_index,
                    pointer,
                    origin: origin_pt,
                    target,
                    out_of_bounds,
                };
            }
            SortablePhase::PointerDragging {
                item_ids,
                origin_group,
                pointer: cur_ptr,
                origin,
                target,
                out_of_bounds,
                ..
            } => {
                *cur_ptr = pointer;
                if any_dragged_in_locked_group(items, groups, item_ids, origin_group.as_deref())
                    || crossed(*origin)
                {
                    *out_of_bounds = true;
                    return;
                }
                if let Some(resolved) = resolve(item_ids) {
                    *out_of_bounds = false;
                    *target = resolved;
                } else {
                    *out_of_bounds = !groups.is_empty();
                }
            }
            SortablePhase::Idle | SortablePhase::KeyboardLifted { .. } => {}
        }
    }

}

#[cfg(test)]
mod tests;
