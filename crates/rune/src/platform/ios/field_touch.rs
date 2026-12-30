//! iOS text-selection touch routing: handle hit-testing, handle drag + loupe state machine,
//! keyboard spacebar floating-cursor state, and lightweight tint-colored native selection handles.
//!
//! Pure state transitions and handle hit-testing compile on every target so 44 pt handle hit
//! targets, tie-breaking, drag-to-loupe transitions, floating-cursor deltas, edit-menu hide/reopen
//! coordination, and background/detach cancellation are verified on host targets.

use crate::machine::Effects;
use crate::runtime::selection::touch_ui::{
    Handle, HandleAnchor, TouchSelectionKind, TouchSelectionSnapshot,
};

/// Touch hit radius around each visible selection handle in logical points (44 pt minimum HIG
/// diameter).
pub(crate) const HANDLE_HIT_RADIUS_PT: f32 = 22.0;

/// Minimum movement in logical points before a touch on a selection handle begins dragging it,
/// letting single taps and triple-taps on short words pass through to Rune while still claiming
/// drags ahead of Rune's 8 pt touch/scroll slop.
pub(crate) const HANDLE_DRAG_SLOP_PT: f32 = 4.0;

/// Minimum movement in logical points before a touch on a collapsed caret begins dragging it,
/// letting taps, double-taps, and long-presses pass through to Rune.
pub(crate) const CARET_DRAG_SLOP_PT: f32 = 4.0;

/// Maximum movement in logical points for a tap elsewhere in an empty focused field to still
/// toggle the edit menu (matches Rune's touch tap slop without claiming drags/scrolls).
pub(crate) const EMPTY_FIELD_TAP_SLOP_PT: f32 = 8.0;

/// Default maximum hold duration in seconds for a caret tap to toggle the edit menu (matches
/// Rune's default 0.5 s long-press threshold; callers pass `RuntimeCore::touch_long_press()`).
pub(crate) const CARET_TAP_MAX_SECS: f64 = 0.5;

/// Visual diameter of each selection lollipop circle in logical points.
pub(crate) const HANDLE_LOLLIPOP_DIAMETER_PT: f32 = 10.0;

/// Visual stem width of each selection handle bar in logical points.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) const HANDLE_STEM_WIDTH_PT: f32 = 2.0;

/// Visual geometry for the native selection grabber overlay and loupe anchor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct HandleOverlayPose {
    pub(crate) start: Option<HandleAnchor>,
    pub(crate) end: Option<HandleAnchor>,
    pub(crate) loupe: Option<(f32, f32)>,
}

/// Explicit mode of the iOS text-selection touch state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum FieldTouchPhase {
    /// No handle drag or floating cursor active.
    #[default]
    Idle,
    /// Finger `touch_id` touched inside a selection handle's 44 pt hit target and has not yet
    /// moved past [`HANDLE_DRAG_SLOP_PT`].
    PendingHandle {
        touch_id: u64,
        handle: Handle,
        origin: (f32, f32),
    },
    /// User grabbed a selection drag handle with finger `touch_id`.
    DraggingHandle {
        touch_id: u64,
        handle: Handle,
        loupe: (f32, f32),
    },
    /// Finger `touch_id` touched inside a collapsed caret's 44 pt hit target and has not yet
    /// moved past [`CARET_DRAG_SLOP_PT`].
    PendingCaret {
        touch_id: u64,
        origin: (f32, f32),
        started_at: f64,
        tap: Option<PendingCaretTap>,
    },
    /// Finger `touch_id` touched outside the 44 pt caret target while an empty field was focused.
    /// Never promotes to `DraggingCaret` so scrolling and drags stay unclaimed; a short lift
    /// toggles the edit menu only if Rune's post-frame sync confirms a tap on the same field.
    PendingEmptyFieldTap {
        touch_id: u64,
        origin: (f32, f32),
        started_at: f64,
        tap: PendingCaretTap,
    },
    /// A short tap on a focused caret (or empty focused field) just lifted and is waiting for the
    /// next post-frame [`FieldTouchEvent::Sync`] to confirm Rune committed a tap on the same field.
    AwaitingCaretTapSync(PendingCaretTap),
    /// User is dragging a collapsed text-field caret with finger `touch_id`.
    DraggingCaret {
        touch_id: u64,
        loupe: (f32, f32),
    },
    /// User activated keyboard trackpad floating-cursor mode (`beginFloatingCursorAtPoint:`).
    FloatingCursor {
        begin_point: (f32, f32),
        caret_origin: (f32, f32),
        current: (f32, f32),
    },
}

/// Snapshot captured when a candidate caret tap begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingCaretTap {
    /// `RuntimeCore::focus_gen()` at touch-down so tapping a different field never opens the menu.
    pub(crate) focus_gen: u64,
    /// `TouchSelectionSnapshot::revision` at touch-down; Rune bumps it in `input_tap_up` only when
    /// a touch tap actually commits on a text field (not a button, overlay, or cancelled gesture).
    pub(crate) revision: u64,
    /// Whether the native edit menu was visible at touch-down so a second tap closes it instead of
    /// reopening after `touch_down` dismissed Rune's front text menu.
    pub(crate) menu_was_visible: bool,
}

/// Complete host-side selection-touch state for one `RuneView`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FieldTouchState {
    pub(crate) phase: FieldTouchPhase,
    pub(crate) snapshot: Option<TouchSelectionSnapshot>,
    focus_gen: u64,
    /// Currently down UIKit touch IDs, bounded by [`super::touch::MAX_ACTIVE_TOUCHES`].
    active_touches: Vec<u64>,
    /// True when the native edit menu should be requested for the active range selection as soon
    /// as all fingers have lifted and no manipulation is active.
    range_menu_wanted: bool,
    had_range: bool,
    last_revision: u64,
}

/// Input events routed into [`FieldTouchState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FieldTouchEvent {
    /// One finger (or pointer) touched down at `(x, y)` in view points.
    TouchBegan {
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
        menu_visible: bool,
        allow_caret_tap: bool,
    },
    /// One finger moved to `(x, y)` in view points.
    TouchMoved { id: u64, x: f32, y: f32 },
    /// One finger lifted at `(x, y)` in view points.
    TouchEnded {
        id: u64,
        x: f32,
        y: f32,
        time_secs: f64,
        max_tap_secs: f64,
    },
    /// One finger was cancelled by UIKit.
    TouchCancelled { id: u64 },
    /// UIKit started spacebar floating-cursor mode at `point`, with the current caret `caret_rect`.
    BeginFloatingCursor { point: (f32, f32), caret_rect: [f32; 4] },
    /// UIKit moved the floating cursor to `point`.
    UpdateFloatingCursor { point: (f32, f32) },
    /// UIKit ended floating-cursor mode.
    EndFloatingCursor,
    /// Post-frame synchronization with Rune's live [`TouchSelectionSnapshot`].
    Sync {
        snapshot: Option<TouchSelectionSnapshot>,
        focus_gen: u64,
        menu_opened: bool,
    },
    /// View backgrounded, detached, destroyed, or a 3-finger gesture claimed active touches.
    CancelAll,
}

/// Declarative side effects emitted by [`step_field_touch`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FieldTouchEffect {
    /// Grab `handle` on `RuntimeCore::touch_handle_grab`.
    GrabHandle { handle: Handle, x: f32, y: f32 },
    /// Move the grabbed handle on `RuntimeCore::touch_handle_drag`.
    DragHandle { x: f32, y: f32 },
    /// Release the grabbed handle on `RuntimeCore::touch_handle_release`.
    ReleaseHandle,
    /// Move the caret to the closest position for floating-cursor view point `target`.
    MoveFloatingCursor { target: (f32, f32) },
    /// Hide the native edit menu while dragging a handle or moving the floating cursor.
    HideEditMenu,
    /// Present (or reopen) the native edit menu for the live selection.
    RequestEditMenu,
    /// Apply updated selection grabber geometry to the native overlay.
    UpdateOverlay(HandleOverlayPose),
}

/// Squared Euclidean distance from `(px, py)` to the vertical segment `(ax, y0..=y1)`.
#[inline]
fn dist_sq_to_vertical_segment(px: f32, py: f32, ax: f32, y0: f32, y1: f32) -> f32 {
    let dx = px - ax;
    let cy = py.clamp(y0.min(y1), y0.max(y1));
    let dy = py - cy;
    dx * dx + dy * dy
}

/// Tests whether `(x, y)` hits the leading or trailing handle of a range selection in `snapshot`.
///
/// Uses a generous 44 pt diameter touch zone around each visible stem + lollipop (`start` lollipop
/// sits above the stem, `end` lollipop sits below the stem), breaking overlaps by choosing the
/// closer handle. Collapsed `FieldCaret` snapshots return `None` so taps pass through to Rune's
/// normal caret placement / double-tap / long-press handling.
pub(crate) fn hit_test_handle(
    snapshot: &TouchSelectionSnapshot,
    x: f32,
    y: f32,
) -> Option<Handle> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    if !matches!(
        snapshot.kind,
        TouchSelectionKind::FieldRange | TouchSelectionKind::SelectableRange
    ) {
        return None;
    }
    let max_d2 = HANDLE_HIT_RADIUS_PT * HANDLE_HIT_RADIUS_PT;
    let half_dot = HANDLE_LOLLIPOP_DIAMETER_PT * 0.5;
    let mut best: Option<(Handle, f32)> = None;

    if snapshot.start.visible {
        let d2 = dist_sq_to_vertical_segment(
            x,
            y,
            snapshot.start.x,
            snapshot.start.top - half_dot,
            snapshot.start.bottom,
        );
        if d2 <= max_d2 {
            best = Some((Handle::Start, d2));
        }
    }

    if let Some(end) = snapshot.end
        && end.visible
    {
        let d2 = dist_sq_to_vertical_segment(
            x,
            y,
            end.x,
            end.top,
            end.bottom + half_dot,
        );
        if d2 <= max_d2 && best.is_none_or(|(_, prev)| d2 < prev) {
            best = Some((Handle::End, d2));
        }
    }

    best.map(|(h, _)| h)
}

/// Tests whether `(x, y)` lands within the 44 pt diameter touch target of a visible collapsed
/// `FieldCaret` in `snapshot`.
pub(crate) fn hit_test_caret(snapshot: &TouchSelectionSnapshot, x: f32, y: f32) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    if snapshot.kind != TouchSelectionKind::FieldCaret || !snapshot.start.visible {
        return false;
    }
    let max_d2 = HANDLE_HIT_RADIUS_PT * HANDLE_HIT_RADIUS_PT;
    dist_sq_to_vertical_segment(
        x,
        y,
        snapshot.start.x,
        snapshot.start.top,
        snapshot.start.bottom,
    ) <= max_d2
}

impl FieldTouchState {
    #[inline]
    fn record_touch(&mut self, id: u64) {
        if !self.active_touches.contains(&id)
            && self.active_touches.len() < super::touch::MAX_ACTIVE_TOUCHES
        {
            self.active_touches.push(id);
        }
    }

    #[inline]
    fn remove_touch(&mut self, id: u64) {
        if let Some(pos) = self.active_touches.iter().position(|&t| t == id) {
            self.active_touches.swap_remove(pos);
        }
    }

    /// Drops any deferred range edit-menu request (e.g. when typing explicitly hides the menu).
    #[inline]
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn clear_pending_menu(&mut self) {
        self.range_menu_wanted = false;
    }

    /// Returns `true` when `id` is currently captured by an active selection handle or caret drag
    /// so `RuneView` must NOT forward it to Rune's normal touch/scroll engine.
    #[inline]
    pub(crate) fn claims_touch(&self, id: u64) -> bool {
        matches!(
            self.phase,
            FieldTouchPhase::DraggingHandle { touch_id, .. }
                | FieldTouchPhase::DraggingCaret { touch_id, .. }
                if touch_id == id
        )
    }

    /// Returns `true` while dragging a handle, dragging a caret, or steering the floating cursor.
    #[inline]
    pub(crate) fn is_manipulating(&self) -> bool {
        !matches!(
            self.phase,
            FieldTouchPhase::Idle
                | FieldTouchPhase::PendingHandle { .. }
                | FieldTouchPhase::PendingCaret { .. }
                | FieldTouchPhase::PendingEmptyFieldTap { .. }
                | FieldTouchPhase::AwaitingCaretTapSync(_)
        )
    }

    /// Current loupe / magnification focal point in view points, if dragging a handle, caret, or
    /// floating cursor.
    #[inline]
    pub(crate) fn loupe_point(&self) -> Option<(f32, f32)> {
        match self.phase {
            FieldTouchPhase::Idle
            | FieldTouchPhase::PendingHandle { .. }
            | FieldTouchPhase::PendingCaret { .. }
            | FieldTouchPhase::PendingEmptyFieldTap { .. }
            | FieldTouchPhase::AwaitingCaretTapSync(_) => None,
            FieldTouchPhase::DraggingHandle { loupe, .. }
            | FieldTouchPhase::DraggingCaret { loupe, .. } => Some(loupe),
            FieldTouchPhase::FloatingCursor { current, .. } => Some(current),
        }
    }

    /// Computes the current native handle overlay pose from `snapshot` and `phase`.
    pub(crate) fn overlay_pose(&self) -> HandleOverlayPose {
        let (start, end) = match self.snapshot {
            Some(s)
                if matches!(
                    s.kind,
                    TouchSelectionKind::FieldRange | TouchSelectionKind::SelectableRange
                ) =>
            {
                (
                    s.start.visible.then_some(s.start),
                    s.end.filter(|e| e.visible),
                )
            }
            _ => (None, None),
        };
        HandleOverlayPose {
            start,
            end,
            loupe: self.loupe_point(),
        }
    }
}

fn caret_center(rect: [f32; 4]) -> (f32, f32) {
    let x = if rect[0].is_finite() { rect[0] } else { 0.0 };
    let y = if rect[1].is_finite() { rect[1] } else { 0.0 };
    let w = if rect[2].is_finite() && rect[2] > 0.0 {
        rect[2]
    } else {
        2.0
    };
    let h = if rect[3].is_finite() && rect[3] > 0.0 {
        rect[3]
    } else {
        18.0
    };
    (x + w * 0.5, y + h * 0.5)
}

#[inline]
fn within_slop(origin: (f32, f32), x: f32, y: f32, slop: f32) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let (dx, dy) = (x - origin.0, y - origin.1);
    dx * dx + dy * dy < slop * slop
}

#[inline]
fn is_short_tap(started_at: f64, ended_at: f64, max_tap_secs: f64) -> bool {
    let limit = if max_tap_secs.is_finite() && max_tap_secs > 0.0 {
        max_tap_secs
    } else {
        CARET_TAP_MAX_SECS
    };
    let elapsed = ended_at - started_at;
    elapsed.is_finite() && elapsed >= 0.0 && elapsed < limit
}

/// Pure transition function for iOS selection handles, loupe tracking, and floating cursor.
pub(crate) fn step_field_touch(
    state: &mut FieldTouchState,
    event: FieldTouchEvent,
) -> Effects<FieldTouchEffect> {
    let mut effects = Effects::none();
    match event {
        FieldTouchEvent::TouchBegan { id, x, y, time_secs, menu_visible, allow_caret_tap } => {
            state.record_touch(id);
            // Touch-down dismisses Rune's front text menu; remember to bring it back once every
            // finger lifts if the range selection is still present (e.g. after a scroll or cancel).
            if menu_visible && state.had_range {
                state.range_menu_wanted = true;
            }
            match state.phase {
                FieldTouchPhase::Idle | FieldTouchPhase::AwaitingCaretTapSync(_) => {
                    state.phase = FieldTouchPhase::Idle;
                    if let Some(snap) = state.snapshot.as_ref()
                        && let Some(handle) = hit_test_handle(snap, x, y)
                    {
                        state.phase = FieldTouchPhase::PendingHandle {
                            touch_id: id,
                            handle,
                            origin: (x, y),
                        };
                        return effects;
                    }
                    if let Some(snap) = state.snapshot.as_ref()
                        && snap.kind == TouchSelectionKind::FieldCaret
                        && snap.start.visible
                        && x.is_finite()
                        && y.is_finite()
                    {
                        let make_tap = || PendingCaretTap {
                            focus_gen: state.focus_gen,
                            revision: snap.revision,
                            menu_was_visible: menu_visible,
                        };
                        if hit_test_caret(snap, x, y) {
                            state.phase = FieldTouchPhase::PendingCaret {
                                touch_id: id,
                                origin: (x, y),
                                started_at: time_secs,
                                tap: allow_caret_tap.then(make_tap),
                            };
                        } else if allow_caret_tap && !snap.can_select_all {
                            state.phase = FieldTouchPhase::PendingEmptyFieldTap {
                                touch_id: id,
                                origin: (x, y),
                                started_at: time_secs,
                                tap: make_tap(),
                            };
                        }
                    }
                }
                // A second finger cancels a pending single-finger handle grab or caret tap.
                FieldTouchPhase::PendingHandle { touch_id, .. }
                | FieldTouchPhase::PendingCaret { touch_id, .. }
                | FieldTouchPhase::PendingEmptyFieldTap { touch_id, .. }
                    if touch_id != id =>
                {
                    state.phase = FieldTouchPhase::Idle;
                }
                _ => {}
            }
        }
        FieldTouchEvent::TouchMoved { id, x, y } => {
            if !x.is_finite() || !y.is_finite() {
                return effects;
            }
            match state.phase {
                FieldTouchPhase::PendingHandle { touch_id, handle, origin } if touch_id == id => {
                    if !within_slop(origin, x, y, HANDLE_DRAG_SLOP_PT) {
                        state.phase = FieldTouchPhase::DraggingHandle {
                            touch_id,
                            handle,
                            loupe: (x, y),
                        };
                        effects.push(FieldTouchEffect::HideEditMenu);
                        effects.push(FieldTouchEffect::GrabHandle {
                            handle,
                            x: origin.0,
                            y: origin.1,
                        });
                        effects.push(FieldTouchEffect::DragHandle { x, y });
                        effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    }
                }
                FieldTouchPhase::DraggingHandle { touch_id, handle, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::DraggingHandle {
                        touch_id,
                        handle,
                        loupe: (x, y),
                    };
                    effects.push(FieldTouchEffect::DragHandle { x, y });
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                }
                FieldTouchPhase::PendingCaret { touch_id, origin, .. } if touch_id == id => {
                    if !within_slop(origin, x, y, CARET_DRAG_SLOP_PT) {
                        state.phase = FieldTouchPhase::DraggingCaret {
                            touch_id,
                            loupe: (x, y),
                        };
                        effects.push(FieldTouchEffect::HideEditMenu);
                        effects.push(FieldTouchEffect::MoveFloatingCursor { target: (x, y) });
                        effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    }
                }
                FieldTouchPhase::PendingEmptyFieldTap { touch_id, origin, .. }
                    if touch_id == id && !within_slop(origin, x, y, EMPTY_FIELD_TAP_SLOP_PT) =>
                {
                    state.phase = FieldTouchPhase::Idle;
                }
                FieldTouchPhase::DraggingCaret { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::DraggingCaret {
                        touch_id,
                        loupe: (x, y),
                    };
                    effects.push(FieldTouchEffect::MoveFloatingCursor { target: (x, y) });
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                }
                _ => {}
            }
        }
        FieldTouchEvent::TouchEnded { id, x, y, time_secs, max_tap_secs } => {
            state.remove_touch(id);
            match state.phase {
                FieldTouchPhase::DraggingHandle { touch_id, .. } if touch_id == id => {
                    if x.is_finite() && y.is_finite() {
                        effects.push(FieldTouchEffect::DragHandle { x, y });
                    }
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::ReleaseHandle);
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    if state.active_touches.is_empty() {
                        state.range_menu_wanted = false;
                        effects.push(FieldTouchEffect::RequestEditMenu);
                    } else {
                        state.range_menu_wanted = true;
                    }
                    return effects;
                }
                FieldTouchPhase::DraggingCaret { touch_id, .. } if touch_id == id => {
                    if x.is_finite() && y.is_finite() {
                        effects.push(FieldTouchEffect::MoveFloatingCursor { target: (x, y) });
                    }
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    if state.active_touches.is_empty() {
                        effects.push(FieldTouchEffect::RequestEditMenu);
                    }
                    return effects;
                }
                FieldTouchPhase::PendingHandle { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::Idle;
                }
                FieldTouchPhase::PendingCaret { touch_id, origin, started_at, tap }
                    if touch_id == id =>
                {
                    state.phase = match tap {
                        Some(tap)
                            if within_slop(origin, x, y, CARET_DRAG_SLOP_PT)
                                && is_short_tap(started_at, time_secs, max_tap_secs) =>
                        {
                            FieldTouchPhase::AwaitingCaretTapSync(tap)
                        }
                        _ => FieldTouchPhase::Idle,
                    };
                }
                FieldTouchPhase::PendingEmptyFieldTap { touch_id, origin, started_at, tap }
                    if touch_id == id =>
                {
                    state.phase = if within_slop(origin, x, y, EMPTY_FIELD_TAP_SLOP_PT)
                        && is_short_tap(started_at, time_secs, max_tap_secs)
                    {
                        FieldTouchPhase::AwaitingCaretTapSync(tap)
                    } else {
                        FieldTouchPhase::Idle
                    };
                }
                _ => {}
            }
        }
        FieldTouchEvent::TouchCancelled { id } => {
            state.remove_touch(id);
            match state.phase {
                FieldTouchPhase::DraggingHandle { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::Idle;
                    state.range_menu_wanted = false;
                    effects.push(FieldTouchEffect::ReleaseHandle);
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    return effects;
                }
                FieldTouchPhase::DraggingCaret { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    return effects;
                }
                FieldTouchPhase::PendingHandle { touch_id, .. }
                | FieldTouchPhase::PendingCaret { touch_id, .. }
                | FieldTouchPhase::PendingEmptyFieldTap { touch_id, .. }
                    if touch_id == id =>
                {
                    state.phase = FieldTouchPhase::Idle;
                }
                _ => {}
            }
        }
        FieldTouchEvent::BeginFloatingCursor { point, caret_rect } => {
            if !point.0.is_finite() || !point.1.is_finite() {
                return effects;
            }
            let was_dragging = matches!(state.phase, FieldTouchPhase::DraggingHandle { .. });
            if was_dragging {
                effects.push(FieldTouchEffect::ReleaseHandle);
            }
            state.range_menu_wanted = false;
            let origin = caret_center(caret_rect);
            state.phase = FieldTouchPhase::FloatingCursor {
                begin_point: point,
                caret_origin: origin,
                current: origin,
            };
            effects.push(FieldTouchEffect::HideEditMenu);
            effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
        }
        FieldTouchEvent::UpdateFloatingCursor { point } => {
            if let FieldTouchPhase::FloatingCursor {
                begin_point,
                caret_origin,
                ..
            } = state.phase
                && point.0.is_finite()
                && point.1.is_finite()
            {
                let target = (
                    caret_origin.0 + (point.0 - begin_point.0),
                    caret_origin.1 + (point.1 - begin_point.1),
                );
                state.phase = FieldTouchPhase::FloatingCursor {
                    begin_point,
                    caret_origin,
                    current: target,
                };
                effects.push(FieldTouchEffect::MoveFloatingCursor { target });
                effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
            }
        }
        FieldTouchEvent::EndFloatingCursor => {
            if matches!(state.phase, FieldTouchPhase::FloatingCursor { .. }) {
                state.phase = FieldTouchPhase::Idle;
                effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
            }
        }
        FieldTouchEvent::Sync { snapshot, focus_gen, menu_opened } => {
            let now_has_range = snapshot.is_some_and(|s| {
                matches!(
                    s.kind,
                    TouchSelectionKind::FieldRange | TouchSelectionKind::SelectableRange
                )
            });
            let next_rev = snapshot.map_or(state.last_revision, |s| s.revision);
            let rev_bumped = next_rev != state.last_revision;
            let focus_changed = focus_gen != state.focus_gen;
            state.snapshot = snapshot;
            state.focus_gen = focus_gen;
            state.last_revision = next_rev;

            // Cancel an active handle or caret drag if the underlying selection disappeared.
            if matches!(state.phase, FieldTouchPhase::DraggingHandle { .. }) && !now_has_range {
                state.phase = FieldTouchPhase::Idle;
                effects.push(FieldTouchEffect::ReleaseHandle);
            }
            let now_has_caret =
                snapshot.is_some_and(|s| s.kind == TouchSelectionKind::FieldCaret);
            let pending_tap = match state.phase {
                FieldTouchPhase::AwaitingCaretTapSync(tap) => {
                    state.phase = FieldTouchPhase::Idle;
                    Some(tap)
                }
                FieldTouchPhase::PendingHandle { .. } if !now_has_range || focus_changed => {
                    state.phase = FieldTouchPhase::Idle;
                    None
                }
                FieldTouchPhase::DraggingCaret { .. } if !now_has_caret => {
                    state.phase = FieldTouchPhase::Idle;
                    None
                }
                FieldTouchPhase::PendingCaret { .. }
                    if !now_has_caret || focus_changed || menu_opened =>
                {
                    state.phase = FieldTouchPhase::Idle;
                    None
                }
                FieldTouchPhase::PendingEmptyFieldTap { .. }
                    if !now_has_caret
                        || focus_changed
                        || menu_opened
                        || snapshot.is_some_and(|s| s.can_select_all) =>
                {
                    state.phase = FieldTouchPhase::Idle;
                    None
                }
                _ => None,
            };

            let has_active_touch = !state.active_touches.is_empty();
            let lost_range = state.had_range && !now_has_range;
            // Remember that a range selection wants the edit menu when a touch creates or updates
            // it (or when `TouchBegan` dismissed an already-visible menu), and defer requesting it
            // until every finger has lifted so opening the menu never races an in-flight touch
            // (such as the third tap of a quick triple-tap, a button press, or a scroll).
            if !now_has_range || menu_opened {
                state.range_menu_wanted = false;
            } else if rev_bumped || (!state.had_range && has_active_touch) {
                state.range_menu_wanted = true;
            }
            let request_range_menu = state.range_menu_wanted
                && !has_active_touch
                && matches!(state.phase, FieldTouchPhase::Idle)
                && now_has_range
                && !menu_opened;
            if request_range_menu {
                state.range_menu_wanted = false;
            }
            state.had_range = now_has_range;

            if lost_range {
                effects.push(FieldTouchEffect::HideEditMenu);
            }
            effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
            if request_range_menu {
                effects.push(FieldTouchEffect::RequestEditMenu);
            } else if let Some(tap) = pending_tap
                && !has_active_touch
                && !menu_opened
                && now_has_caret
                && focus_gen == tap.focus_gen
                && snapshot.is_some_and(|s| s.start.visible && s.revision != tap.revision)
            {
                effects.push(if tap.menu_was_visible {
                    FieldTouchEffect::HideEditMenu
                } else {
                    FieldTouchEffect::RequestEditMenu
                });
            }
        }
        FieldTouchEvent::CancelAll => {
            state.active_touches.clear();
            state.range_menu_wanted = false;
            match state.phase {
                FieldTouchPhase::DraggingHandle { .. } => {
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::ReleaseHandle);
                }
                FieldTouchPhase::FloatingCursor { .. }
                | FieldTouchPhase::PendingHandle { .. }
                | FieldTouchPhase::PendingCaret { .. }
                | FieldTouchPhase::PendingEmptyFieldTap { .. }
                | FieldTouchPhase::AwaitingCaretTapSync(_)
                | FieldTouchPhase::DraggingCaret { .. } => {
                    state.phase = FieldTouchPhase::Idle;
                }
                FieldTouchPhase::Idle => {}
            }
            effects.push(FieldTouchEffect::HideEditMenu);
            effects.push(FieldTouchEffect::UpdateOverlay(HandleOverlayPose::default()));
        }
    }
    effects
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit;

#[cfg(target_os = "ios")]
pub(in crate::platform::ios) use uikit::SelectionHandlesOverlay;

#[cfg(test)]
mod menu_tests;
