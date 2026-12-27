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

/// Minimum movement in logical points before a touch on a collapsed caret begins dragging it,
/// letting taps, double-taps, and long-presses pass through to Rune.
pub(crate) const CARET_DRAG_SLOP_PT: f32 = 4.0;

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
    },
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

/// Complete host-side selection-touch state for one `RuneView`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FieldTouchState {
    pub(crate) phase: FieldTouchPhase,
    pub(crate) snapshot: Option<TouchSelectionSnapshot>,
    touch_active: bool,
    had_range: bool,
    last_revision: u64,
}

/// Input events routed into [`FieldTouchState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FieldTouchEvent {
    /// One finger touched down at `(x, y)` in view points.
    TouchBegan { id: u64, x: f32, y: f32 },
    /// One finger moved to `(x, y)` in view points.
    TouchMoved { id: u64, x: f32, y: f32 },
    /// One finger lifted at `(x, y)` in view points.
    TouchEnded { id: u64, x: f32, y: f32 },
    /// One finger was cancelled by UIKit.
    TouchCancelled { id: u64 },
    /// UIKit started spacebar floating-cursor mode at `point`, with the current caret `caret_rect`.
    BeginFloatingCursor { point: (f32, f32), caret_rect: [f32; 4] },
    /// UIKit moved the floating cursor to `point`.
    UpdateFloatingCursor { point: (f32, f32) },
    /// UIKit ended floating-cursor mode.
    EndFloatingCursor,
    /// Post-frame synchronization with Rune's live [`TouchSelectionSnapshot`].
    Sync { snapshot: Option<TouchSelectionSnapshot> },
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
            FieldTouchPhase::Idle | FieldTouchPhase::PendingCaret { .. }
        )
    }

    /// Current loupe / magnification focal point in view points, if dragging a handle, caret, or
    /// floating cursor.
    #[inline]
    pub(crate) fn loupe_point(&self) -> Option<(f32, f32)> {
        match self.phase {
            FieldTouchPhase::Idle | FieldTouchPhase::PendingCaret { .. } => None,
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

/// Pure transition function for iOS selection handles, loupe tracking, and floating cursor.
pub(crate) fn step_field_touch(
    state: &mut FieldTouchState,
    event: FieldTouchEvent,
) -> Effects<FieldTouchEffect> {
    let mut effects = Effects::none();
    match event {
        FieldTouchEvent::TouchBegan { id, x, y } => {
            if let FieldTouchPhase::Idle = state.phase {
                if let Some(snap) = state.snapshot.as_ref()
                    && let Some(handle) = hit_test_handle(snap, x, y)
                {
                    state.phase = FieldTouchPhase::DraggingHandle {
                        touch_id: id,
                        handle,
                        loupe: (x, y),
                    };
                    effects.push(FieldTouchEffect::HideEditMenu);
                    effects.push(FieldTouchEffect::GrabHandle { handle, x, y });
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    return effects;
                }
                if state.snapshot.as_ref().is_some_and(|snap| hit_test_caret(snap, x, y)) {
                    state.phase = FieldTouchPhase::PendingCaret {
                        touch_id: id,
                        origin: (x, y),
                    };
                }
                state.touch_active = true;
            }
        }
        FieldTouchEvent::TouchMoved { id, x, y } => {
            if !x.is_finite() || !y.is_finite() {
                return effects;
            }
            match state.phase {
                FieldTouchPhase::DraggingHandle { touch_id, handle, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::DraggingHandle {
                        touch_id,
                        handle,
                        loupe: (x, y),
                    };
                    effects.push(FieldTouchEffect::DragHandle { x, y });
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                }
                FieldTouchPhase::PendingCaret { touch_id, origin } if touch_id == id => {
                    let dx = x - origin.0;
                    let dy = y - origin.1;
                    if dx * dx + dy * dy >= CARET_DRAG_SLOP_PT * CARET_DRAG_SLOP_PT {
                        state.phase = FieldTouchPhase::DraggingCaret {
                            touch_id,
                            loupe: (x, y),
                        };
                        state.touch_active = false;
                        effects.push(FieldTouchEffect::HideEditMenu);
                        effects.push(FieldTouchEffect::MoveFloatingCursor { target: (x, y) });
                        effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    }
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
        FieldTouchEvent::TouchEnded { id, x, y } => {
            match state.phase {
                FieldTouchPhase::DraggingHandle { touch_id, .. } if touch_id == id => {
                    if x.is_finite() && y.is_finite() {
                        effects.push(FieldTouchEffect::DragHandle { x, y });
                    }
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::ReleaseHandle);
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    effects.push(FieldTouchEffect::RequestEditMenu);
                    return effects;
                }
                FieldTouchPhase::DraggingCaret { touch_id, .. } if touch_id == id => {
                    if x.is_finite() && y.is_finite() {
                        effects.push(FieldTouchEffect::MoveFloatingCursor { target: (x, y) });
                    }
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    effects.push(FieldTouchEffect::RequestEditMenu);
                    return effects;
                }
                FieldTouchPhase::PendingCaret { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::Idle;
                }
                _ => {}
            }
            state.touch_active = false;
        }
        FieldTouchEvent::TouchCancelled { id } => {
            match state.phase {
                FieldTouchPhase::DraggingHandle { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::ReleaseHandle);
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    return effects;
                }
                FieldTouchPhase::DraggingCaret { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
                    return effects;
                }
                FieldTouchPhase::PendingCaret { touch_id, .. } if touch_id == id => {
                    state.phase = FieldTouchPhase::Idle;
                }
                _ => {}
            }
            state.touch_active = false;
        }
        FieldTouchEvent::BeginFloatingCursor { point, caret_rect } => {
            if !point.0.is_finite() || !point.1.is_finite() {
                return effects;
            }
            let was_dragging = matches!(state.phase, FieldTouchPhase::DraggingHandle { .. });
            if was_dragging {
                effects.push(FieldTouchEffect::ReleaseHandle);
            }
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
        FieldTouchEvent::Sync { snapshot } => {
            let now_has_range = snapshot.is_some_and(|s| {
                matches!(
                    s.kind,
                    TouchSelectionKind::FieldRange | TouchSelectionKind::SelectableRange
                )
            });
            let next_rev = snapshot.map_or(state.last_revision, |s| s.revision);
            let rev_bumped = next_rev != state.last_revision;
            state.snapshot = snapshot;
            state.last_revision = next_rev;

            // Cancel an active handle or caret drag if the underlying selection disappeared.
            if matches!(state.phase, FieldTouchPhase::DraggingHandle { .. }) && !now_has_range {
                state.phase = FieldTouchPhase::Idle;
                effects.push(FieldTouchEffect::ReleaseHandle);
            }
            let now_has_caret =
                snapshot.is_some_and(|s| s.kind == TouchSelectionKind::FieldCaret);
            if matches!(
                state.phase,
                FieldTouchPhase::PendingCaret { .. } | FieldTouchPhase::DraggingCaret { .. }
            ) && !now_has_caret
            {
                state.phase = FieldTouchPhase::Idle;
            }

            let lost_range = state.had_range && !now_has_range;
            // If a touch interaction (e.g. double-tap word selection) just created a new range
            // selection while idle, ask for the edit menu.
            let newly_selected_by_touch =
                matches!(state.phase, FieldTouchPhase::Idle)
                    && now_has_range
                    && !state.had_range
                    && (state.touch_active || rev_bumped);
            state.had_range = now_has_range;

            if lost_range {
                effects.push(FieldTouchEffect::HideEditMenu);
            }
            effects.push(FieldTouchEffect::UpdateOverlay(state.overlay_pose()));
            if newly_selected_by_touch {
                effects.push(FieldTouchEffect::RequestEditMenu);
            }
        }
        FieldTouchEvent::CancelAll => {
            state.touch_active = false;
            match state.phase {
                FieldTouchPhase::DraggingHandle { .. } => {
                    state.phase = FieldTouchPhase::Idle;
                    effects.push(FieldTouchEffect::ReleaseHandle);
                }
                FieldTouchPhase::FloatingCursor { .. }
                | FieldTouchPhase::PendingCaret { .. }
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

// ── Native tint-colored UIView selection handle indicators ──────────────────────────────────

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use rune_objc::{AnyObject, CGFloat, CGPoint, CGRect, CGSize, NO, Retained, YES, lookup_class, msg_send};

    use crate::runtime::selection::touch_ui::HandleAnchor;

    use super::{HANDLE_LOLLIPOP_DIAMETER_PT, HANDLE_STEM_WIDTH_PT, HandleOverlayPose};

    struct HandleIndicator {
        stem: Retained<AnyObject>,
        dot: Retained<AnyObject>,
    }

    impl HandleIndicator {
        unsafe fn new(parent: &AnyObject) -> Option<Self> {
            let view_cls = lookup_class(c"UIView")?;
            let zero = CGRect::default();
            let make_subview = || -> Option<Retained<AnyObject>> {
                let alloc: *mut AnyObject = unsafe { msg_send![view_cls, alloc] };
                let raw: *mut AnyObject = unsafe { msg_send![alloc, initWithFrame: zero] };
                // SAFETY: `raw` is null or a +1 owned `UIView` from `initWithFrame:`.
                let v = unsafe { Retained::from_retained(raw)? };
                unsafe {
                    let _: () = msg_send![&*v, setUserInteractionEnabled: NO];
                    let _: () = msg_send![&*v, setHidden: YES];
                    let _: () = msg_send![&*v, setIsAccessibilityElement: NO];
                    let _: () = msg_send![parent, addSubview: v.as_ptr()];
                }
                Some(v)
            };
            let stem = make_subview()?;
            let dot = make_subview()?;
            unsafe {
                let layer: *mut AnyObject = msg_send![&*dot, layer];
                if !layer.is_null() {
                    let radius = (HANDLE_LOLLIPOP_DIAMETER_PT * 0.5) as CGFloat;
                    let _: () = msg_send![layer, setCornerRadius: radius];
                }
            }
            Some(Self { stem, dot })
        }

        unsafe fn apply(&self, parent: &AnyObject, anchor: Option<HandleAnchor>, dot_at_top: bool) {
            let Some(a) = anchor.filter(|a| a.visible) else {
                unsafe {
                    let _: () = msg_send![&*self.stem, setHidden: YES];
                    let _: () = msg_send![&*self.dot, setHidden: YES];
                }
                return;
            };
            let tint: *mut AnyObject = unsafe { msg_send![parent, tintColor] };
            let h = (a.bottom - a.top).max(2.0);
            let stem_rect = CGRect {
                origin: CGPoint {
                    x: (a.x - HANDLE_STEM_WIDTH_PT * 0.5) as CGFloat,
                    y: a.top as CGFloat,
                },
                size: CGSize {
                    width: HANDLE_STEM_WIDTH_PT as CGFloat,
                    height: h as CGFloat,
                },
            };
            let dot_d = HANDLE_LOLLIPOP_DIAMETER_PT;
            let dot_y = if dot_at_top {
                a.top - dot_d * 0.85
            } else {
                a.bottom - dot_d * 0.15
            };
            let dot_rect = CGRect {
                origin: CGPoint {
                    x: (a.x - dot_d * 0.5) as CGFloat,
                    y: dot_y as CGFloat,
                },
                size: CGSize {
                    width: dot_d as CGFloat,
                    height: dot_d as CGFloat,
                },
            };
            unsafe {
                if !tint.is_null() {
                    let _: () = msg_send![&*self.stem, setBackgroundColor: tint];
                    let _: () = msg_send![&*self.dot, setBackgroundColor: tint];
                }
                let _: () = msg_send![&*self.stem, setFrame: stem_rect];
                let _: () = msg_send![&*self.dot, setFrame: dot_rect];
                let _: () = msg_send![&*self.stem, setHidden: NO];
                let _: () = msg_send![&*self.dot, setHidden: NO];
                let _: () = msg_send![parent, bringSubviewToFront: self.stem.as_ptr()];
                let _: () = msg_send![parent, bringSubviewToFront: self.dot.as_ptr()];
            }
        }

        unsafe fn remove(self) {
            unsafe {
                let _: () = msg_send![&*self.stem, removeFromSuperview];
                let _: () = msg_send![&*self.dot, removeFromSuperview];
            }
        }
    }

    /// Owns the two non-interactive native iOS selection handle indicators (`start` and `end`).
    #[derive(Default)]
    pub(in crate::platform::ios) struct SelectionHandlesOverlay {
        start: Option<HandleIndicator>,
        end: Option<HandleIndicator>,
    }

    impl SelectionHandlesOverlay {
        /// Updates handle positions and visibility from `pose`.
        ///
        /// # Safety
        /// Must be called on UIKit's main thread with a live `RuneView`.
        pub(in crate::platform::ios) unsafe fn apply(
            &mut self,
            view: &AnyObject,
            pose: HandleOverlayPose,
        ) {
            if pose.start.is_none() && pose.end.is_none() {
                if let Some(s) = self.start.as_ref() {
                    unsafe { s.apply(view, None, true) };
                }
                if let Some(e) = self.end.as_ref() {
                    unsafe { e.apply(view, None, false) };
                }
                return;
            }
            if self.start.is_none() {
                self.start = unsafe { HandleIndicator::new(view) };
            }
            if self.end.is_none() {
                self.end = unsafe { HandleIndicator::new(view) };
            }
            if let Some(s) = self.start.as_ref() {
                unsafe { s.apply(view, pose.start, true) };
            }
            if let Some(e) = self.end.as_ref() {
                unsafe { e.apply(view, pose.end, false) };
            }
        }

        /// Removes indicator subviews during detach or teardown.
        ///
        /// # Safety
        /// Must be called on UIKit's main thread.
        pub(in crate::platform::ios) unsafe fn teardown(&mut self) {
            if let Some(s) = self.start.take() {
                unsafe { s.remove() };
            }
            if let Some(e) = self.end.take() {
                unsafe { e.remove() };
            }
        }
    }
}

#[cfg(target_os = "ios")]
pub(in crate::platform::ios) use uikit::SelectionHandlesOverlay;