//! Initial macOS `NSWindow` frame resolution and multi-monitor fullscreen placement helpers.

#![allow(unsafe_code)]

use rune_objc::app_kit::{NSScreen, NSWindowStyleMask};
use rune_objc::core_graphics::{CGDisplayBounds, CGMainDisplayID};
use rune_objc::{NSPoint, NSRect, NSSize};

use super::MainThreadMarker;
use super::monitor::ns_screen_for_display_id;
use super::window::clamp_initial_content_size;
use super::window_delegate::RuneWindowDelegate;
use crate::dpi::Position;
use crate::event::WindowEvent;
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::window::{Fullscreen, WindowAttributes};

/// One `NSScreen`'s AppKit bottom-left global frame and backing scale factor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScreenSnapshot {
    pub(crate) frame: NSRect,
    pub(crate) scale: f64,
}

/// Resolved initial `NSWindow` content rect and creation flags.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InitialWindowFrame {
    pub(crate) frame: NSRect,
    pub(crate) is_fullscreen: bool,
    pub(crate) should_center: bool,
}

#[inline]
fn valid_scale(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

/// Converts a top-left global rect (relative to `CGMainDisplayID`) to an AppKit bottom-left origin.
#[inline]
pub(crate) fn flip_rect_origin(frame: NSRect, main_screen_height: f64) -> NSPoint {
    NSPoint::new(frame.origin.x, main_screen_height - frame.size.height - frame.origin.y)
}

/// Returns the positive overlap area of two AppKit rects, or `0.0` when disjoint or invalid.
pub(crate) fn intersection_area(a: NSRect, b: NSRect) -> f64 {
    let x = (a.origin.x + a.size.width).min(b.origin.x + b.size.width)
        - a.origin.x.max(b.origin.x);
    let y = (a.origin.y + a.size.height).min(b.origin.y + b.size.height)
        - a.origin.y.max(b.origin.y);
    if x.is_finite() && y.is_finite() && x > 0.0 && y > 0.0 {
        x * y
    } else {
        0.0
    }
}

/// Returns the index of the screen with the largest positive overlap with `rect`.
pub(crate) fn screen_index_for_rect(rect: NSRect, screens: &[ScreenSnapshot]) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (i, s) in screens.iter().enumerate() {
        let area = intersection_area(rect, s.frame);
        if area > 0.0 && best.is_none_or(|(_, prev)| area > prev) {
            best = Some((i, area));
        }
    }
    best.map(|(i, _)| i)
}

/// Picks the backing scale factor of the screen containing a logical top-left `position`, falling
/// back to `fallback_scale` (or `1.0` when invalid).
pub(crate) fn scale_for_position(
    position: Option<Position>,
    screens: &[ScreenSnapshot],
    main_screen_height: f64,
    fallback_scale: f64,
) -> f64 {
    let fallback = valid_scale(fallback_scale).unwrap_or(1.0);
    let Some(Position::Logical(pos)) = position else {
        return fallback;
    };
    if !pos.x.is_finite() || !pos.y.is_finite() || !main_screen_height.is_finite() {
        return fallback;
    }
    let ay = main_screen_height - pos.y;
    screens
        .iter()
        .find(|s| {
            let f = s.frame;
            pos.x >= f.origin.x
                && pos.x < f.origin.x + f.size.width
                && ay <= f.origin.y + f.size.height
                && ay > f.origin.y
        })
        .and_then(|s| valid_scale(s.scale))
        .unwrap_or(fallback)
}

/// Clamps `frame` wholly inside `screen_frame` (shrinking if larger) so `NSWindow.screen` resolves
/// to that target screen before `toggleFullScreen:` runs.
pub(crate) fn fit_frame_on_screen(frame: NSRect, screen_frame: NSRect) -> NSRect {
    if !screen_frame.size.width.is_finite()
        || !screen_frame.size.height.is_finite()
        || screen_frame.size.width <= 0.0
        || screen_frame.size.height <= 0.0
    {
        return frame;
    }
    let width = if frame.size.width.is_finite() && frame.size.width > 0.0 {
        frame.size.width.min(screen_frame.size.width)
    } else {
        screen_frame.size.width
    };
    let height = if frame.size.height.is_finite() && frame.size.height > 0.0 {
        frame.size.height.min(screen_frame.size.height)
    } else {
        screen_frame.size.height
    };
    let max_x = screen_frame.origin.x + (screen_frame.size.width - width).max(0.0);
    let max_y = screen_frame.origin.y + (screen_frame.size.height - height).max(0.0);
    let x = if frame.origin.x.is_finite() {
        frame.origin.x.clamp(screen_frame.origin.x, max_x)
    } else {
        screen_frame.origin.x
    };
    let y = if frame.origin.y.is_finite() {
        frame.origin.y.clamp(screen_frame.origin.y, max_y)
    } else {
        screen_frame.origin.y
    };
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn requested_content_rect(
    attrs: &WindowAttributes,
    scale: f64,
    main_screen_height: f64,
) -> NSRect {
    let requested = match attrs.inner_size {
        Some(s) => {
            let logical = s.to_logical::<f64>(scale);
            NSSize::new(logical.width, logical.height)
        }
        None => NSSize::new(800.0, 600.0),
    };
    let size = clamp_initial_content_size(
        requested,
        attrs.min_inner_size,
        attrs.max_inner_size,
        attrs.maximized,
    );
    let origin = match attrs.position {
        Some(p) => {
            let logical = p.to_logical::<f64>(scale);
            flip_rect_origin(NSRect::new(NSPoint::new(logical.x, logical.y), size), main_screen_height)
        }
        None => NSPoint::new(0.0, 0.0),
    };
    NSRect::new(origin, size)
}

/// Pure resolver for a new `NSWindow`'s initial content rect, preserving saved `position` and
/// `inner_size` across `Fullscreen::Borderless` opens so `toggleFullScreen:` enters on the saved
/// monitor and exiting fullscreen restores the saved frame.
pub(crate) fn resolve_initial_frame(
    attrs: &WindowAttributes,
    explicit_screen: Option<ScreenSnapshot>,
    main_screen: Option<ScreenSnapshot>,
    screens: &[ScreenSnapshot],
    main_screen_height: f64,
) -> InitialWindowFrame {
    let fallback_scale = explicit_screen
        .or(main_screen)
        .and_then(|s| valid_scale(s.scale))
        .unwrap_or(1.0);
    match &attrs.fullscreen {
        None => {
            let scale = scale_for_position(attrs.position, screens, main_screen_height, fallback_scale);
            InitialWindowFrame {
                frame: requested_content_rect(attrs, scale, main_screen_height),
                is_fullscreen: false,
                should_center: attrs.position.is_none(),
            }
        }
        Some(Fullscreen::Borderless(None)) => {
            if attrs.position.is_some() {
                let scale =
                    scale_for_position(attrs.position, screens, main_screen_height, fallback_scale);
                let rect = requested_content_rect(attrs, scale, main_screen_height);
                let frame = match screen_index_for_rect(rect, screens) {
                    Some(idx) => fit_frame_on_screen(rect, screens[idx].frame),
                    None => main_screen.map_or(rect, |s| s.frame),
                };
                InitialWindowFrame { frame, is_fullscreen: true, should_center: false }
            } else {
                let frame = main_screen
                    .map_or_else(|| requested_content_rect(attrs, fallback_scale, main_screen_height), |s| s.frame);
                InitialWindowFrame {
                    frame,
                    is_fullscreen: true,
                    should_center: main_screen.is_none(),
                }
            }
        }
        Some(Fullscreen::Borderless(Some(_))) => {
            let target = explicit_screen.or(main_screen);
            let frame = match (target, attrs.position.is_some()) {
                (Some(target), true) => {
                    let scale = valid_scale(target.scale).unwrap_or(fallback_scale);
                    let rect = requested_content_rect(attrs, scale, main_screen_height);
                    if intersection_area(rect, target.frame) > 0.0 {
                        fit_frame_on_screen(rect, target.frame)
                    } else {
                        target.frame
                    }
                }
                (Some(target), false) => target.frame,
                (None, _) => requested_content_rect(attrs, fallback_scale, main_screen_height),
            };
            InitialWindowFrame { frame, is_fullscreen: true, should_center: false }
        }
        Some(Fullscreen::Exclusive(_)) => {
            let frame = explicit_screen
                .or(main_screen)
                .map_or_else(|| requested_content_rect(attrs, fallback_scale, main_screen_height), |s| s.frame);
            InitialWindowFrame { frame, is_fullscreen: true, should_center: false }
        }
    }
}

fn snapshot_screen(screen: &NSScreen) -> ScreenSnapshot {
    ScreenSnapshot { frame: screen.frame(), scale: screen.backing_scale_factor() }
}

/// Samples live `NSScreen`s and resolves `attrs` into an [`InitialWindowFrame`] on the main thread.
pub(crate) fn compute_initial_frame(
    attrs: &WindowAttributes,
    mtm: MainThreadMarker,
) -> InitialWindowFrame {
    // SAFETY: `mtm` proves main-thread execution.
    let main_screen = unsafe { NSScreen::main_screen() }.map(|s| snapshot_screen(&s));
    let explicit_monitor = match &attrs.fullscreen {
        Some(Fullscreen::Borderless(Some(monitor))) => Some(monitor.clone()),
        Some(Fullscreen::Exclusive(mode)) => Some(mode.monitor()),
        _ => None,
    };
    let explicit_screen = explicit_monitor.and_then(|monitor| match *monitor.native_id_info() {
        MonitorNativeId::MacOS { display_id } => {
            ns_screen_for_display_id(display_id, mtm).map(|s| snapshot_screen(&s))
        }
        _ => None,
    });
    // SAFETY: `mtm` proves main-thread execution; every element of `NSScreen.screens` is an `NSScreen`.
    let ns_screens = unsafe { NSScreen::screens() };
    let screens: Vec<ScreenSnapshot> = (0..ns_screens.count())
        .filter_map(|i| {
            let obj = ns_screens.object_at_index(i)?;
            // SAFETY: `NSScreen.screens` contains `NSScreen` instances.
            let screen = unsafe { obj.cast::<NSScreen>() };
            Some(snapshot_screen(&screen))
        })
        .collect();
    // SAFETY: Stateless CoreGraphics query on the primary display (AppKit's global origin).
    let main_screen_height = unsafe { CGDisplayBounds(CGMainDisplayID()).size.height };
    resolve_initial_frame(attrs, explicit_screen, main_screen, &screens, main_screen_height)
}

/// Updates a stored borderless-fullscreen monitor when a settled fullscreen window moves to
/// another display (for example, dragging a fullscreen Space in Mission Control).
pub(crate) fn sync_borderless_fullscreen_monitor(
    slot: &mut Option<Fullscreen>,
    in_transition: bool,
    style_fullscreen: bool,
    current: Option<MonitorHandle>,
) {
    if in_transition || !style_fullscreen {
        return;
    }
    if let Some(Fullscreen::Borderless(stored)) = slot {
        *stored = current;
    }
}

/// Handles `windowDidChangeScreen:` for a [`RuneWindowDelegate`].
pub(crate) fn on_screen_changed(delegate: &RuneWindowDelegate) {
    if delegate.state().is_simple_fullscreen.get()
        && let Some(screen) = delegate.window().screen()
    {
        delegate.window().set_frame(screen.frame(), true);
    }
    let in_transition = delegate.state().in_fullscreen_transition.get();
    let style_fullscreen = delegate.window().style_mask().contains(NSWindowStyleMask::FullScreen);
    if !in_transition && style_fullscreen {
        let current = delegate.current_monitor();
        sync_borderless_fullscreen_monitor(
            &mut delegate.state().fullscreen.borrow_mut(),
            in_transition,
            style_fullscreen,
            current,
        );
    }
    delegate.queue_event(WindowEvent::ScreenChanged);
}
