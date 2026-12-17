//! When each window's next frame is asked for, and painted. A frame a window asks for while it
//! paints is asked for at the end of the loop's turn (`Windows::about_to_wait`); on Windows a
//! window whose asked-for paint the system keeps putting off is painted there.
//!
//! Windows makes up a `WM_PAINT` for one window at a time, the top one first, and winit ends its
//! message pass after each paint. A window in front that asks again inside its paint, or from a
//! timer or a wake each turn, is painted every turn, and one behind it, its frame asked for by
//! the same stream event, waited until the front one rested: a second and a half after a short
//! reply, the whole reply while one streams.

use crate::time::Instant;
use std::time::Duration;

/// How long a window's asked-for paint may wait while the loop turns before the loop paints it
/// itself: about a frame.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[doc(hidden)] pub const STARVE: Duration = Duration::from_millis(16);

/// One window's next frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Redraw {
    /// No frame is on its way, and none is wanted.
    Idle,
    /// The system was asked for a paint at `at`, which hasn't come yet.
    Asked { at: Instant },
    /// The system was asked for a paint, and a display tick or synchronous draw already drew
    /// that work before `RedrawRequested` arrived (macOS).
    Satisfied,
    /// The window paints, and nothing has asked for another frame since it started.
    Painting,
    /// The window paints, and wants the next frame.
    PaintingAgain,
    /// The window painted and wants the next frame, which the turn's end asks for.
    #[cfg(any(not(target_os = "macos"), test, feature = "test-hooks"))]
    Wants,
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum RedrawEvent {
    /// Something asks for a frame: an input, a wake, a timer, the frame that just drew.
    Ask(Instant),
    /// A frame drew outside `RedrawRequested` (macOS/Win11 `DisplayTick` or synchronous resize): an
    /// already-queued `RedrawRequested` (`Asked`) is stale unless something asks again.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows")), allow(dead_code))]
    DrewOutsidePaint,
    /// The macOS launch frame drew synchronously outside `RedrawRequested` while `Idle`, ahead of
    /// AppKit's initial `WinitView::drawRect:` (`RedrawRequested`): satisfies that impending
    /// initial paint without affecting post-launch unsolicited OS exposes.
    #[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
    DrewLaunchOutsidePaint,
    /// A frame finished drawing inside `RedrawRequested` (`Host::paint`) on macOS: leaves `Idle`
    /// as `Idle` so subsequent unsolicited OS exposes always draw and preserves any `Asked`
    /// requested during the paint.
    #[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
    DrewInPaint,
    /// A paint starts.
    #[cfg(not(target_os = "macos"))]
    Paint,
    /// The paint ends.
    #[cfg(not(target_os = "macos"))]
    Painted,
    /// The loop's turn ends. `paints`: the window is on screen, and Windows puts its paint off
    /// behind the others'.
    TurnEnds { now: Instant, paints: bool },
}

/// What the window does for a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RedrawEffect {
    None,
    /// `Window::request_redraw`.
    Request,
    /// Paint now, and drop the system's paint still on its way.
    PaintNow,
}

impl Redraw {
    #[doc(hidden)] pub fn step(self, event: RedrawEvent) -> (Redraw, RedrawEffect) {
        use {Redraw::*, RedrawEffect as E, RedrawEvent::*};
        match (self, event) {
            // Asked inside the paint: winit would ask the system again before the paint returns.
            (Painting | PaintingAgain, Ask(_)) => (PaintingAgain, E::None),
            // The first ask's time is how long it has waited.
            (Asked { at }, Ask(_)) => (Asked { at }, E::Request),
            (Idle | Satisfied, Ask(now)) => (Asked { at: now }, E::Request),
            #[cfg(any(not(target_os = "macos"), test, feature = "test-hooks"))]
            (Wants, Ask(now)) => (Asked { at: now }, E::Request),
            (Asked { .. }, DrewOutsidePaint) => (Satisfied, E::None),
            (state, DrewOutsidePaint) => (state, E::None),
            #[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
            (Idle | Asked { .. }, DrewLaunchOutsidePaint) => (Satisfied, E::None),
            #[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
            (state, DrewLaunchOutsidePaint) => (state, E::None),
            #[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
            (state, DrewInPaint) => (state, E::None),
            #[cfg(not(target_os = "macos"))]
            (_, Paint) => (Painting, E::None),
            #[cfg(not(target_os = "macos"))]
            (Painting, Painted) => (Idle, E::None),
            #[cfg(not(target_os = "macos"))]
            (PaintingAgain, Painted) => (Wants, E::None),
            #[cfg(not(target_os = "macos"))]
            (state, Painted) => (state, E::None),
            #[cfg(any(not(target_os = "macos"), test, feature = "test-hooks"))]
            (Wants, TurnEnds { now, .. }) => (Asked { at: now }, E::Request),
            (Asked { at }, TurnEnds { now, paints: true }) if now >= at + STARVE => (Painting, E::PaintNow),
            (state, TurnEnds { .. }) => (state, E::None),
        }
    }

    /// Consumes a macOS `RedrawRequested` on entry to `paint`, returning `true` when that
    /// `RedrawRequested` was already satisfied by a prior `DisplayTick` or synchronous draw.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    #[doc(hidden)] pub fn take_on_paint(self) -> (Redraw, bool) {
        match self {
            Redraw::Satisfied => (Redraw::Idle, true),
            Redraw::Asked { .. } | Redraw::Idle => (Redraw::Idle, false),
            other => (other, false),
        }
    }
}

/// Chooses the macOS [`RedrawEvent`] after a frame finishes presenting.
///
/// - Inside `RedrawRequested` (`in_paint == true`): [`RedrawEvent::DrewInPaint`], leaving `Idle`
///   as `Idle` so subsequent unsolicited OS exposes always draw and preserving any `Asked` queued
///   during the paint.
/// - Launch frame drawn synchronously outside `RedrawRequested` (`!in_paint && launch_frame`):
///   [`RedrawEvent::DrewLaunchOutsidePaint`], satisfying AppKit's impending initial
///   `WinitView::drawRect:` (`RedrawRequested`) without re-encoding a redundant Frame 2.
/// - Post-launch out-of-paint draws (`DisplayTick`, synchronous resize):
///   [`RedrawEvent::DrewOutsidePaint`], satisfying an already-queued `Asked` without turning
///   `Idle` into a dangling `Satisfied`.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[inline]
#[doc(hidden)] pub const fn macos_draw_redraw_event(
    in_paint: bool,
    launch_frame: bool,
) -> RedrawEvent {
    if in_paint {
        RedrawEvent::DrewInPaint
    } else if launch_frame {
        RedrawEvent::DrewLaunchOutsidePaint
    } else {
        RedrawEvent::DrewOutsidePaint
    }
}
