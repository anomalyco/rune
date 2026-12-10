//! Zero-chrome headless state machine for drag-to-reorder and accessible keyboard-reorderable
//! lists, groups, and hierarchical drop-onto targets.
//!
//! Callers own a [`SortableState`] value directly (zero `thread_local!` storage, zero
//! `Instant::now` calls) and drive transitions with [`SortableState::step`] or
//! [`SortableState::handle_key`], receiving deterministic [`Effects<SortableEffect>`] values to
//! commit moves, restore cancelled order, scroll viewports, focus items, and announce changes via
//! [`rune::Tx::announce`].

mod auto_scroll;
mod layout;

pub use auto_scroll::{
    AutoScrollConfig, AutoScrollStep, DEFAULT_EDGE_ZONE, DEFAULT_INTERVAL, DEFAULT_MAX_SPEED,
    DEFAULT_MIN_SPEED, MAX_AUTO_SCROLL_DT, compute_auto_scroll, compute_auto_scroll_axis,
};
pub use layout::{
    SortableAxis, SortableItemBounds, SortableTarget, apply_multi_move, apply_single_move,
    is_multi_move_noop, resolve_sortable_target,
};

use rune::machine::Effects;
use rune::{El, Key, KeyEvent, LiveRegion, Orientation, Tx};

use crate::nonblank;

/// Pointer travel in points required before a press transitions into an active drag.
pub const SORTABLE_DRAG_SLOP: f32 = 4.0;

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
        /// Current drop target (gap or drop-onto item).
        target: SortableTarget,
        /// Whether the pointer is outside `cancel_outside_cross` bounds.
        out_of_bounds: bool,
    },
    /// Active keyboard lift-move-drop session.
    KeyboardLifted {
        /// Lifted item identifier.
        item_id: String,
        /// Accessible label used in live-region announcements.
        label: String,
        /// Group containing the lifted item.
        group: Option<String>,
        /// Index when lifted (restored on `Escape` / `cancel()`).
        origin_index: usize,
        /// Current proposed post-removal index.
        current_index: usize,
        /// Total item count in the group.
        len: usize,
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
    PointerMove {
        pointer: [f32; 2],
        items: &'a [SortableItemBounds],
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
    /// Explicitly cancels any in-flight gesture and requests restoration to the starting order.
    Cancel,
}

/// Side effects emitted by [`SortableState::step`], [`SortableState::cancel`], and
/// [`SortableState::handle_key`].
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEffect {
    /// Apply this single- or multi-item move to the caller's list model.
    CommitMove(SortableMultiMove),
    /// Nest the dropped item(s) onto the target item.
    CommitDropOnto(SortableDropOnto),
    /// Gesture was cancelled; restore any live preview back to the original position.
    RestoreOrder {
        item_ids: Vec<String>,
        origin_group: Option<String>,
        origin_index: usize,
    },
    /// Announce a status update to assistive technologies (`LiveRegion::Polite`).
    Announce(String),
    /// Move keyboard focus to the item with this identifier.
    FocusItem(String),
    /// Set the scroll viewport offset along the sortable axis.
    ScrollTo(f32),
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
}

impl Clone for SortableState {
    fn clone(&self) -> Self {
        Self {
            phase: self.phase.clone(),
            axis: self.axis,
            keyboard_mode: self.keyboard_mode,
            auto_scroll: self.auto_scroll,
            drop_onto_fraction: self.drop_onto_fraction,
            cancel_cross: self.cancel_cross,
            scroll_offset: self.scroll_offset,
            last_scroll_clock: self.last_scroll_clock,
            last_announcement: self.last_announcement.clone(),
            swallow_click: self.swallow_click,
        }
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
        self.swallow_click = source.swallow_click;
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
        }
    }

    /// Sets the primary reorder axis.
    pub fn axis(mut self, axis: SortableAxis) -> Self {
        self.axis = axis;
        self
    }

    /// Sets the keyboard reorder mode.
    pub fn keyboard_mode(mut self, mode: SortableKeyboardMode) -> Self {
        self.keyboard_mode = mode;
        self
    }

    /// Configures edge auto-scroll during pointer drags.
    pub fn auto_scroll(mut self, config: AutoScrollConfig) -> Self {
        self.auto_scroll = config;
        self
    }

    /// Sets the fraction (`0.0..=0.8`) of an item's extent reserved for its centre `drop_onto`
    /// nesting zone (`0.0` disables drop-onto targeting).
    pub fn drop_onto_fraction(mut self, fraction: f32) -> Self {
        self.drop_onto_fraction =
            if fraction.is_finite() { fraction.clamp(0.0, 0.8) } else { 0.0 };
        self
    }

    /// Cancels a pointer drop when the pointer drifts farther than `max_delta` points along the
    /// cross axis from where the press began.
    pub fn cancel_outside_cross(mut self, max_delta: f32) -> Self {
        self.cancel_cross =
            Some(if max_delta.is_finite() { max_delta.max(0.0) } else { 0.0 });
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
            SortablePhase::KeyboardLifted { group, current_index, .. } => Some(SortableTarget {
                group: group.clone(),
                index: *current_index,
                drop_onto: None,
            }),
            _ => None,
        }
    }

    /// Last live-region announcement produced by keyboard reorder transitions.
    pub fn last_announcement(&self) -> Option<&str> {
        self.last_announcement.as_deref()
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
        self.last_scroll_clock = None;
        match std::mem::replace(&mut self.phase, SortablePhase::Idle) {
            SortablePhase::Idle => Effects::none(),
            SortablePhase::Pressed { .. } => Effects::none(),
            SortablePhase::PointerDragging {
                item_ids,
                origin_group,
                origin_index,
                ..
            } => {
                self.swallow_click = true;
                Effects::one(SortableEffect::RestoreOrder {
                    item_ids,
                    origin_group,
                    origin_index,
                })
            }
            SortablePhase::KeyboardLifted {
                item_id,
                label,
                group,
                origin_index,
                len,
                ..
            } => {
                let msg = format!(
                    "Reorder cancelled. {label} restored to position {} of {len}.",
                    origin_index + 1
                );
                self.set_announcement(&msg);
                let mut fx = Effects::none();
                fx.push(SortableEffect::RestoreOrder {
                    item_ids: vec![item_id.clone()],
                    origin_group: group,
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
                self.scroll_offset = scroll_offset;
                if item_ids.is_empty() {
                    self.phase = SortablePhase::Idle;
                    return Effects::none();
                }
                self.phase = SortablePhase::Pressed { item_ids, group, index, origin: pointer };
                Effects::none()
            }
            SortableEvent::PointerMove { pointer, items, scroll_offset } => {
                self.scroll_offset = scroll_offset;
                self.handle_pointer_move(pointer, items);
                Effects::none()
            }
            SortableEvent::PointerUp { cancelled } => {
                self.last_scroll_clock = None;
                if cancelled {
                    return self.cancel();
                }
                match std::mem::replace(&mut self.phase, SortablePhase::Idle) {
                    SortablePhase::Idle | SortablePhase::Pressed { .. } => Effects::none(),
                    SortablePhase::KeyboardLifted {
                        item_id,
                        label,
                        group,
                        origin_index,
                        current_index,
                        len,
                    } => {
                        self.phase = SortablePhase::KeyboardLifted {
                            item_id,
                            label,
                            group,
                            origin_index,
                            current_index,
                            len,
                        };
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
                                SortableDropOnto {
                                    item_ids,
                                    target_id,
                                    target_group: target.group,
                                },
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
            } => {
                let pointer = match &self.phase {
                    SortablePhase::PointerDragging { pointer, out_of_bounds: false, .. } => {
                        *pointer
                    }
                    _ => {
                        self.last_scroll_clock = None;
                        return Effects::none();
                    }
                };
                let prev = self.last_scroll_clock.replace(now);
                let Some(prev_t) = prev else {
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
                    self.scroll_offset = step.next_offset;
                    self.handle_pointer_move(pointer, items);
                    return Effects::one(SortableEffect::ScrollTo(step.next_offset));
                }
                Effects::none()
            }
        }
    }

    fn handle_pointer_move(&mut self, pointer: [f32; 2], items: &[SortableItemBounds]) {
        match &mut self.phase {
            SortablePhase::Pressed { item_ids, group, index, origin } => {
                let dx = pointer[0] - origin[0];
                let dy = pointer[1] - origin[1];
                if dx.hypot(dy) < SORTABLE_DRAG_SLOP {
                    return;
                }
                let origin_pt = *origin;
                let origin_group = group.take();
                let origin_index = *index;
                let ids = std::mem::take(item_ids);
                let out_of_bounds = self.is_out_of_bounds(origin_pt, pointer);
                let target = resolve_sortable_target(
                    items,
                    &ids,
                    pointer,
                    self.axis,
                    self.drop_onto_fraction,
                )
                .unwrap_or_else(|| SortableTarget {
                    group: origin_group.clone(),
                    index: origin_index,
                    drop_onto: None,
                });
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
                pointer: cur_ptr,
                origin,
                target,
                out_of_bounds,
                ..
            } => {
                *cur_ptr = pointer;
                let oob = self
                    .cancel_cross
                    .is_some_and(|max| (self.axis.cross(pointer) - self.axis.cross(*origin)).abs() > max);
                *out_of_bounds = oob;
                if !oob
                    && let Some(resolved) = resolve_sortable_target(
                        items,
                        item_ids,
                        pointer,
                        self.axis,
                        self.drop_onto_fraction,
                    )
                {
                    *target = resolved;
                }
            }
            SortablePhase::Idle | SortablePhase::KeyboardLifted { .. } => {}
        }
    }

    fn is_out_of_bounds(&self, origin: [f32; 2], pointer: [f32; 2]) -> bool {
        self.cancel_cross
            .is_some_and(|max| (self.axis.cross(pointer) - self.axis.cross(origin)).abs() > max)
    }

    /// Handles a keyboard event for the currently focused item `(item_id, label, group, index, len)`.
    ///
    /// Returns `(handled, effects)`:
    /// - In [`SortableKeyboardMode::Standard`]: bare `Space`/`Enter` lifts/drops; while lifted,
    ///   arrows (`Up`/`Down` for vertical, `Left`/`Right` for horizontal), `Home`, and `End` move
    ///   the item and emit live-region announcements; `Escape` cancels and restores original order.
    /// - In both `Standard` and `AltArrowsOnly`: `Alt+Arrow` moves immediately by one slot.
    pub fn handle_key(
        &mut self,
        ev: &KeyEvent,
        item_id: &str,
        label: &str,
        group: Option<&str>,
        index: usize,
        len: usize,
    ) -> (bool, Effects<SortableEffect>) {
        if self.keyboard_mode == SortableKeyboardMode::Disabled || len == 0 || index >= len {
            return (false, Effects::none());
        }
        let no_mods = !ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
        let alt_only = ev.mods.alt && !ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.logo;
        let is_prev = match self.axis {
            SortableAxis::Vertical => matches!(ev.key, Key::Up),
            SortableAxis::Horizontal => matches!(ev.key, Key::Left),
        };
        let is_next = match self.axis {
            SortableAxis::Vertical => matches!(ev.key, Key::Down),
            SortableAxis::Horizontal => matches!(ev.key, Key::Right),
        };
        let is_space_or_enter = matches!(&ev.key, Key::Enter)
            || matches!(&ev.key, Key::Text(s) if s == " ");

        // Active keyboard lift session.
        if matches!(self.phase, SortablePhase::KeyboardLifted { .. }) {
            if matches!(ev.key, Key::Escape) {
                return (true, self.cancel());
            }
            if is_space_or_enter
                && no_mods
                && let SortablePhase::KeyboardLifted {
                    item_id,
                    label,
                    group,
                    origin_index,
                    current_index,
                    len,
                } = std::mem::replace(&mut self.phase, SortablePhase::Idle)
            {
                let msg = format!(
                    "Dropped {label} at position {} of {len}.",
                    current_index + 1
                );
                self.set_announcement(&msg);
                let mut fx = Effects::none();
                if current_index != origin_index {
                    fx.push(SortableEffect::CommitMove(SortableMultiMove {
                        item_ids: vec![item_id.clone()],
                        to_group: group,
                        to_index: current_index,
                    }));
                }
                fx.push(SortableEffect::FocusItem(item_id));
                fx.push(SortableEffect::Announce(msg));
                return (true, fx);
            }
            if let SortablePhase::KeyboardLifted { label, current_index, len, .. } = &mut self.phase
            {
                let max_idx = (*len).saturating_sub(1);
                let next_idx = if is_prev && no_mods {
                    Some(current_index.saturating_sub(1))
                } else if is_next && no_mods {
                    Some((*current_index + 1).min(max_idx))
                } else if matches!(ev.key, Key::Home) && no_mods {
                    Some(0)
                } else if matches!(ev.key, Key::End) && no_mods {
                    Some(max_idx)
                } else {
                    None
                };
                if let Some(next_idx) = next_idx {
                    if next_idx != *current_index {
                        *current_index = next_idx;
                        let msg = format!(
                            "Moved {label} to position {} of {len}.",
                            next_idx + 1
                        );
                        self.set_announcement(&msg);
                        return (true, Effects::one(SortableEffect::Announce(msg)));
                    }
                    return (true, Effects::none());
                }
            }
            return (false, Effects::none());
        }

        // Immediate Alt+Arrow single-slot reorder.
        if alt_only && (is_prev || is_next) {
            let max_idx = len - 1;
            let dst = if is_prev {
                index.saturating_sub(1)
            } else {
                (index + 1).min(max_idx)
            };
            if dst == index {
                return (true, Effects::none());
            }
            let msg = format!("Moved {label} to position {} of {len}.", dst + 1);
            self.set_announcement(&msg);
            let mut fx = Effects::none();
            fx.push(SortableEffect::CommitMove(SortableMultiMove {
                item_ids: vec![item_id.to_owned()],
                to_group: group.map(str::to_owned),
                to_index: dst,
            }));
            fx.push(SortableEffect::FocusItem(item_id.to_owned()));
            fx.push(SortableEffect::Announce(msg));
            return (true, fx);
        }

        // Lift with Space / Enter in Standard mode.
        if self.keyboard_mode == SortableKeyboardMode::Standard && is_space_or_enter && no_mods {
            let msg = format!(
                "Picked up {label}, position {} of {len}. Use arrow keys to move, Space or Enter to drop, Escape to cancel.",
                index + 1
            );
            self.set_announcement(&msg);
            self.phase = SortablePhase::KeyboardLifted {
                item_id: item_id.to_owned(),
                label: label.to_owned(),
                group: group.map(str::to_owned),
                origin_index: index,
                current_index: index,
                len,
            };
            return (true, Effects::one(SortableEffect::Announce(msg)));
        }

        (false, Effects::none())
    }
}

/// Applies `Announce` effects emitted by [`SortableState`] directly onto `tx` using
/// [`LiveRegion::Polite`].
pub fn announce_sortable(tx: &mut Tx, message: impl Into<String>) {
    tx.announce(message, LiveRegion::Polite);
}

/// Decorates `el` as a WAI-ARIA `list` container for a sortable collection.
pub fn aria_sortable_list(
    el: El,
    label: Option<&str>,
    orientation: Option<Orientation>,
) -> El {
    let mut e = el.role("list");
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    if let Some(o) = orientation {
        e = e.orientation(o);
    }
    e
}

/// Decorates `el` as a focusable WAI-ARIA `listitem` with 1-based position in set (`index + 1` of
/// `count`), accessible `label`, and `focus_selected(grabbed)` while lifted/dragged.
pub fn aria_sortable_item(
    el: El,
    label: impl Into<String>,
    index: usize,
    count: usize,
    grabbed: bool,
) -> El {
    let mut e = el
        .role("listitem")
        .label(label)
        .focusable(true)
        .position_in_set(index + 1, count)
        .focus_selected(grabbed);
    if grabbed {
        e = e.role_description_static("reorderable item, grabbed");
    }
    e
}

#[cfg(test)]
mod tests;