//! Pure-Rust macOS gesture, swipe, scroll-phase, and cursor-rect inset helpers.

#![allow(unsafe_code)]

use std::cell::Cell;

use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventPhase, NSEventType, NSTrackingAreaOptions, NSWindowStyleMask,
};
use rune_objc::{NSPoint, NSRect, NSSize};

use super::MainThreadMarker;
use crate::dpi::PhysicalPosition;
use crate::event::{MouseButton, TouchPhase};

/// Width (in points) of AppKit's inner `NSThemeFrame` edge-resize hit zone on titled, resizable
/// macOS windows.
pub(crate) const MACOS_RESIZE_EDGE_INSET: f64 = 4.0;

pub(crate) const PHASE_NONE: u64 = 0;
pub(crate) const PHASE_BEGAN: u64 = 1 << 0;
pub(crate) const PHASE_STATIONARY: u64 = 1 << 1;
pub(crate) const PHASE_CHANGED: u64 = 1 << 2;
pub(crate) const PHASE_ENDED: u64 = 1 << 3;
pub(crate) const PHASE_CANCELLED: u64 = 1 << 4;
pub(crate) const PHASE_MAY_BEGIN: u64 = 1 << 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorRectKind {
    Invisible,
    Custom,
}

pub(crate) fn swipe_button(delta_x: f64, delta_y: f64, phase: u64) -> Option<MouseButton> {
    if phase != PHASE_NONE && phase != PHASE_ENDED {
        return None;
    }
    if !delta_x.is_finite() || !delta_y.is_finite() || delta_x.abs() <= delta_y.abs() {
        return None;
    }
    if delta_x > 0.0 {
        Some(MouseButton::Back)
    } else {
        Some(MouseButton::Forward)
    }
}

pub(crate) fn cursor_rect_inset_flags(mask: NSWindowStyleMask) -> (bool, bool) {
    let resizable_frame = mask.contains(NSWindowStyleMask::Titled)
        && mask.contains(NSWindowStyleMask::Resizable)
        && !mask.contains(NSWindowStyleMask::FullScreen);
    (resizable_frame, resizable_frame && mask.contains(NSWindowStyleMask::FullSizeContentView))
}

/// Computes the cursor-rect kind and rectangle in `RuneView`'s flipped local coordinates.
///
/// Hidden cursors cover the full `bounds`. All visible cursors — including the default
/// `arrowCursor` — are inset by [`MACOS_RESIZE_EDGE_INSET`] when `inset_edges` is set so
/// `NSThemeFrame`'s outer resize-edge hit zone remains unobstructed while AppKit still has an
/// interior rect to restore after leaving a non-arrow cursor (such as `iBeamCursor`).
pub(crate) fn cursor_rect_action(
    visible: bool,
    bounds: NSRect,
    inset_edges: bool,
    inset_top: bool,
) -> Option<(CursorRectKind, NSRect)> {
    if !visible {
        return Some((CursorRectKind::Invisible, bounds));
    }
    let rect = if inset_edges {
        let inset = MACOS_RESIZE_EDGE_INSET;
        let top = if inset_top { inset } else { 0.0 };
        let width = bounds.size.width - inset * 2.0;
        let height = bounds.size.height - top - inset;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        NSRect::new(
            NSPoint::new(bounds.origin.x + inset, bounds.origin.y + top),
            NSSize::new(width, height),
        )
    } else {
        bounds
    };
    Some((CursorRectKind::Custom, rect))
}

pub(crate) fn mouse_moved_tracking_options() -> NSTrackingAreaOptions {
    NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::ActiveAlways
        | NSTrackingAreaOptions::InVisibleRect
}

#[inline]
pub(crate) fn physical_position_key(position: PhysicalPosition<f64>) -> (u64, u64) {
    (position.x.to_bits(), position.y.to_bits())
}

#[inline]
pub(crate) fn should_emit_synthetic_mouse_motion(
    last_location: Option<(u64, u64)>,
    position: PhysicalPosition<f64>,
) -> bool {
    last_location != Some(physical_position_key(position))
}

pub(crate) fn scroll_wheel_phase(momentum_phase: NSEventPhase, phase: NSEventPhase) -> TouchPhase {
    match momentum_phase {
        NSEventPhase::MayBegin | NSEventPhase::Began => TouchPhase::Started,
        NSEventPhase::Ended => TouchPhase::Ended,
        NSEventPhase::Cancelled => TouchPhase::Cancelled,
        _ => match phase {
            NSEventPhase::MayBegin | NSEventPhase::Began => TouchPhase::Started,
            NSEventPhase::Ended => TouchPhase::Ended,
            NSEventPhase::Cancelled => TouchPhase::Cancelled,
            _ => TouchPhase::Moved,
        },
    }
}

/// Maps AppKit's `NSEvent.momentumPhase` and `NSEvent.phase` to a [`TouchPhase`] and an explicit
/// momentum flag (`Some(true)` while coasting, `Some(false)` for direct contact or unphased wheel
/// ticks, `None` when `momentumPhase` is unavailable).
pub(crate) fn scroll_wheel_step(
    momentum_phase: Option<NSEventPhase>,
    phase: Option<NSEventPhase>,
) -> (TouchPhase, Option<bool>) {
    let touch_phase = scroll_wheel_phase(
        momentum_phase.unwrap_or(NSEventPhase::None),
        phase.unwrap_or(NSEventPhase::None),
    );
    (touch_phase, momentum_phase.map(|m| m != NSEventPhase::None))
}

pub(crate) fn gesture_phase(phase: NSEventPhase) -> Option<TouchPhase> {
    match phase {
        NSEventPhase::Began => Some(TouchPhase::Started),
        NSEventPhase::Changed => Some(TouchPhase::Moved),
        NSEventPhase::Cancelled => Some(TouchPhase::Cancelled),
        NSEventPhase::Ended => Some(TouchPhase::Ended),
        _ => None,
    }
}

thread_local! {
    /// Mouse-down event `(type, windowNumber, timestamp_bits)` accepted by `acceptsFirstMouse:`.
    static FIRST_MOUSE: Cell<Option<(NSEventType, isize, u64)>> = const { Cell::new(None) };
}

fn first_mouse_key(event: &NSEvent) -> Option<(NSEventType, isize, u64)> {
    let ty = event.event_type();
    matches!(
        ty,
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
    )
    .then(|| (ty, event.window_number(), event.timestamp().to_bits()))
}

pub(crate) fn current_event_is_first_mouse() -> bool {
    if MainThreadMarker::new().is_none() {
        return false;
    }
    // SAFETY: `MainThreadMarker::new()` confirmed main-thread execution above.
    let app = unsafe { NSApplication::shared_application() };
    let Some(event) = app.current_event() else {
        return false;
    };
    let Some(key) = first_mouse_key(&event) else {
        return false;
    };
    FIRST_MOUSE.get() == Some(key)
}

pub(crate) fn record_first_mouse(event: Option<&NSEvent>) {
    FIRST_MOUSE.set(event.and_then(first_mouse_key));
}
