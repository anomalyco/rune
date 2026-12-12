//! Display selection and window geometry in AppKit and Rune coordinates.

use crate::{DisplayTarget, OverlayOptions};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{NSEvent, NSScreen};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use super::ns_window;

#[link(name = "CoreGraphics", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" { fn CGDisplayBounds(display: u32) -> NSRect; }

/// CoreGraphics queries are thread-safe; snapshot the display before queuing a UI request.
#[allow(unsafe_code)]
pub(crate) fn pointer_display() -> Option<u32> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *const std::ffi::c_void) -> *const std::ffi::c_void;
        fn CGEventGetLocation(event: *const std::ffi::c_void) -> NSPoint;
        fn CGGetDisplaysWithPoint(point: NSPoint, max: u32, displays: *mut u32, count: *mut u32) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" { fn CFRelease(object: *const std::ffi::c_void); }
    // SAFETY: the created event is released exactly once; output buffers live through the call.
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        if event.is_null() { return None; }
        let point = CGEventGetLocation(event);
        CFRelease(event);
        let (mut id, mut count) = (0, 0);
        (CGGetDisplaysWithPoint(point, 1, &mut id, &mut count) == 0 && count > 0).then_some(id)
    }
}

pub(crate) fn place_window(window: &winit::window::Window, size: (f32, f32), request: &crate::windows::PlaceRequest) {
    let placement = match request.placement {
        crate::OverlayPlacement::FollowPointer { offset } => crate::OverlayPlacement::AtPointer { offset },
        other => other,
    };
    let options = OverlayOptions { display: request.display.clone(), placement: Some(placement), ..Default::default() };
    if let (Some(window), Some(rect)) = (ns_window(window), overlay_rect(crate::windows::PlaceRequest::at(size), &options))
        && window.frame() != rect {
        window.setFrame_display(rect, true);
    }
}

/// Primary screen height in AppKit logical points (`NSScreen::screens()[0].frame().size.height`),
/// used to flip bottom-up AppKit coordinates into top-down global Rune points.
pub(crate) fn primary_screen_height(mtm: MainThreadMarker) -> Option<f64> {
    NSScreen::screens(mtm).iter().next().map(|s| s.frame().size.height)
}

/// A window's outer frame, the visible area of its screen and its backing scale, in
/// top-down global points (AppKit's are bottom-up from the primary screen).
pub(crate) fn window_geometry(window: &winit::window::Window) -> Option<([f32; 4], [f32; 4], f32)> {
    let mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    let screens = NSScreen::screens(mtm);
    let primary = screens.iter().next()?.frame().size.height;
    let screen = ns.screen().or_else(|| NSScreen::mainScreen(mtm))?;
    let flip = |r: NSRect| [r.origin.x as f32, (primary - r.origin.y - r.size.height) as f32, r.size.width as f32, r.size.height as f32];
    Some((flip(ns.frame()), flip(screen.visibleFrame()), ns.backingScaleFactor() as f32))
}

/// A window's content top-left in top-down global points: the panel's once one adopts it.
pub(crate) fn content_origin(window: &winit::window::Window) -> Option<(f32, f32)> {
    let mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    let primary = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let r = ns.contentRectForFrameRect(ns.frame());
    Some((r.origin.x as f32, (primary - r.origin.y - r.size.height) as f32))
}

/// The backing scale `window` draws at: its screen's while it's on one, else that of the screen
/// holding most of its frame, where ordering it in will put it.
pub(crate) fn backing_scale(window: &winit::window::Window) -> Option<f32> {
    let mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    if ns.isVisible() { return Some(ns.backingScaleFactor() as f32); }
    let f = ns.frame();
    let screens: Vec<_> = NSScreen::screens(mtm).iter().map(|s| {
        let r = s.frame();
        ([r.origin.x, r.origin.y, r.size.width, r.size.height], s.backingScaleFactor())
    }).collect();
    let scale = crate::overlay::options::scale_under([f.origin.x, f.origin.y, f.size.width, f.size.height], &screens);
    Some(scale.unwrap_or_else(|| ns.backingScaleFactor()) as f32)
}

/// The outer size of a window whose content is `content` points.
pub(crate) fn outer_size(window: &winit::window::Window, (w, h): (f32, f32)) -> Option<(f32, f32)> {
    let _mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    let frame = ns.frameRectForContentRect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(f64::from(w), f64::from(h))));
    Some((frame.size.width as f32, frame.size.height as f32))
}

/// Converts a content rect `[x, y, w, h]` in top-down global points to its `NSWindow` outer
/// frame rect in top-down global points via `frameRectForContentRect:`.
pub(crate) fn outer_rect_for_content(window: &winit::window::Window, [x, y, w, h]: [f32; 4]) -> Option<[f32; 4]> {
    let mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    let primary = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let content = NSRect::new(
        NSPoint::new(f64::from(x), primary - f64::from(y) - f64::from(h)),
        NSSize::new(f64::from(w), f64::from(h)),
    );
    let outer = ns.frameRectForContentRect(content);
    Some([
        outer.origin.x as f32,
        (primary - outer.origin.y - outer.size.height) as f32,
        outer.size.width as f32,
        outer.size.height as f32,
    ])
}

/// Converts an `NSWindow` outer frame rect `[x, y, w, h]` in top-down global points to its
/// content rect in top-down global points via `contentRectForFrameRect:`.
pub(crate) fn content_rect_for_outer(window: &winit::window::Window, [x, y, w, h]: [f32; 4]) -> Option<[f32; 4]> {
    let mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    let primary = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let outer = NSRect::new(
        NSPoint::new(f64::from(x), primary - f64::from(y) - f64::from(h)),
        NSSize::new(f64::from(w), f64::from(h)),
    );
    let content = ns.contentRectForFrameRect(outer);
    Some([
        content.origin.x as f32,
        (primary - content.origin.y - content.size.height) as f32,
        content.size.width as f32,
        content.size.height as f32,
    ])
}

/// Usable work area (`NSScreen.visibleFrame`) in top-down global points for the screen best
/// matching `rect` (largest intersection, else nearest center).
pub(crate) fn visible_area_for_rect(rect: [f32; 4]) -> Option<[f32; 4]> {
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let primary = screens.iter().next()?.frame().size.height;
    let flip = |r: NSRect| [
        r.origin.x as f32,
        (primary - r.origin.y - r.size.height) as f32,
        r.size.width as f32,
        r.size.height as f32,
    ];
    let rects: Vec<([f32; 4], [f32; 4])> = screens.iter().map(|s| (flip(s.frame()), flip(s.visibleFrame()))).collect();
    crate::window::frame::pick_visible_area(rect, &rects)
}

/// The window's current outer frame size in AppKit logical points (`NSWindow.frame.size`),
/// following any adopting `NSPanel`. Returns `None` off the main thread or when no native
/// window is attached.
pub(crate) fn current_outer_size(window: &winit::window::Window) -> Option<(f32, f32)> {
    let _mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    let size = ns.frame().size;
    (size.width.is_finite() && size.height.is_finite()).then_some((size.width as f32, size.height as f32))
}

/// Moves a window's outer frame to `rect` (top-down global points) without drawing: the
/// caller draws its content at the new size in the same frame.
pub(crate) fn set_window_frame(window: &winit::window::Window, [x, y, w, h]: [f32; 4]) {
    let (Some(mtm), Some(ns)) = (MainThreadMarker::new(), ns_window(window)) else { return };
    let Some(primary) = NSScreen::screens(mtm).iter().next().map(|s| s.frame().size.height) else { return };
    let rect = NSRect::new(NSPoint::new(f64::from(x), primary - f64::from(y) - f64::from(h)), NSSize::new(f64::from(w), f64::from(h)));
    if ns.frame() != rect { ns.setFrame_display(rect, false); }
}

/// Moves and resizes `window`'s outer frame (or its adopting `NSPanel`) atomically in top-down
/// global desktop points via `NSWindow::setFrame:display:`, returning the resulting logical
/// content size.
pub(crate) fn set_outer_frame(
    window: &winit::window::Window,
    position: (f64, f64),
    size: (f32, f32),
) -> Option<(f32, f32)> {
    let mtm = MainThreadMarker::new()?;
    let ns = ns_window(window)?;
    let primary = NSScreen::screens(mtm).iter().next()?.frame().size.height;
    let [x, y, w, h] = crate::window::handle::top_down_to_appkit_rect(primary, position, size);
    let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    if ns.frame() != rect {
        ns.setFrame_display(rect, true);
    }
    let content = ns.contentRectForFrameRect(ns.frame()).size;
    Some((content.width.max(1.0) as f32, content.height.max(1.0) as f32))
}

#[allow(unsafe_code)]
pub(crate) fn display_bounds(id: u32) -> [f64; 4] {
    // SAFETY: `CGDisplayBounds` is a pure CoreGraphics query accepting any `CGDirectDisplayID` (zero rect if invalid).
    let r = unsafe { CGDisplayBounds(id) };
    [r.origin.x, r.origin.y, r.size.width, r.size.height]
}

/// Whether the connected macOS screen matching `id` can represent Display P3.
pub(crate) fn display_wide_color(id: u32) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    NSScreen::screens(mtm)
        .iter()
        .find(|s| screen_id(s) == id)
        .is_some_and(|s| s.canRepresentDisplayGamut(objc2_app_kit::NSDisplayGamut::P3))
}

/// The usable work area (`NSScreen.visibleFrame`, excluding the menu bar and Dock) of the
/// connected macOS screen matching `id`, in top-down physical desktop pixels matching
/// `Display::position` and `Display::size`.
pub(crate) fn display_work_area(id: u32) -> Option<((i32, i32), (u32, u32))> {
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let primary_height = screens.iter().next()?.frame().size.height;
    let screen = screens.iter().find(|s| screen_id(s) == id)?;
    let vf = screen.visibleFrame();
    Some(crate::window::spec::macos_visible_frame_to_work_area(
        primary_height,
        [vf.origin.x, vf.origin.y, vf.size.width, vf.size.height],
        screen.backingScaleFactor(),
    ))
}

/// Connected macOS displays' global top-left point bounds (`CGDisplayBounds`) and backing scale
/// factors, plus `NSScreen::mainScreen`'s backing scale as the fallback scale.
pub(crate) fn screen_bounds() -> (Vec<crate::window::placement::MacScreenBounds>, f64) {
    let Some(mtm) = MainThreadMarker::new() else { return (Vec::new(), 1.0); };
    let fallback = NSScreen::mainScreen(mtm)
        .map(|s| s.backingScaleFactor())
        .filter(|s| *s > 0.0 && s.is_finite())
        .unwrap_or(1.0);
    let screens = NSScreen::screens(mtm)
        .iter()
        .map(|s| {
            let [x, y, w, h] = display_bounds(screen_id(&s));
            crate::window::placement::MacScreenBounds {
                origin_pt: (x, y),
                size_pt: (w, h),
                scale: s.backingScaleFactor(),
            }
        })
        .collect();
    (screens, fallback)
}

pub(crate) fn overlay_rect(at: crate::overlay::Placement, options: &OverlayOptions) -> Option<NSRect> {
    overlay_rect_on(at, options, None)
}

#[allow(unsafe_code)]
pub(super) fn screen_id(screen: &NSScreen) -> u32 {
    // SAFETY: `screen` is a live `NSScreen` on the main thread; `deviceDescription` returns an `NSDictionary`,
    // and messaging a possibly-nil `NSNumber` with `unsignedIntValue` returns 0 in ObjC.
    unsafe {
        let description: *mut objc2::runtime::AnyObject = msg_send![screen, deviceDescription];
        let key = objc2_foundation::NSString::from_str("NSScreenNumber");
        let number: *mut objc2::runtime::AnyObject = msg_send![description, objectForKey: &*key];
        msg_send![number, unsignedIntValue]
    }
}

pub(super) fn contains_pointer(screen: &NSScreen, pointer: NSPoint) -> bool {
    contains_appkit_rect(screen.frame(), pointer)
}

fn contains_appkit_rect(r: NSRect, pointer: NSPoint) -> bool {
    pointer.x >= r.origin.x && pointer.x < r.origin.x + r.size.width
        && pointer.y > r.origin.y && pointer.y <= r.origin.y + r.size.height
}

/// Computes the AppKit bottom-up `NSRect` for a `FollowPointer` overlay of logical `size`
/// inside `screen_frame` for an event-time AppKit screen pointer `pt` under `policy`. Projects
/// points from adjacent screens into `screen_frame` before applying `policy` so crossing monitors
/// pins smoothly against the nearest edge instead of centering.
/// Selects the screen id for a live `FollowPointer` event: prefers `pinned_id` while still
/// present (independent of AppKit's `panel.screen()`, which shifts onto an adjacent monitor when
/// `AllowOverflow` extends >50% across the border), falling back on display topology changes.
pub(super) fn resolve_follow_screen_id(
    screen_ids: &[u32],
    pinned_id: Option<u32>,
    panel_screen_id: Option<u32>,
) -> Option<u32> {
    pinned_id
        .filter(|id| screen_ids.contains(id))
        .or_else(|| panel_screen_id.filter(|id| screen_ids.contains(id)))
        .or_else(|| screen_ids.first().copied())
}

pub(super) fn follow_rect_in_appkit_screen(
    screen_frame: NSRect,
    size: NSSize,
    offset: (f32, f32),
    pt: NSPoint,
    policy: crate::PointerEdgePolicy,
) -> NSRect {
    let local = (
        (pt.x - screen_frame.origin.x) as f32,
        (screen_frame.origin.y + screen_frame.size.height - pt.y) as f32,
    );
    let (lx, ly) = crate::overlay::options::place_at_pointer(
        (size.width as f32, size.height as f32),
        offset,
        Some(local),
        (screen_frame.size.width as f32, screen_frame.size.height as f32),
        policy,
    );
    NSRect::new(
        NSPoint::new(
            screen_frame.origin.x + f64::from(lx),
            screen_frame.origin.y + screen_frame.size.height - f64::from(ly) - size.height,
        ),
        size,
    )
}

fn target_screen(options: &OverlayOptions, previous: Option<u32>, prefer_previous: bool) -> Option<objc2::rc::Retained<NSScreen>> {
    use winit::platform::macos::MonitorHandleExtMacOS;
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let found = match &options.display {
        DisplayTarget::Primary => None,
        DisplayTarget::UnderPointer => {
            if prefer_previous
                && let Some(prev) = previous
                && let Some(screen) = screens.iter().find(|s| screen_id(s) == prev)
            {
                Some(screen)
            } else {
                let pointer = NSEvent::mouseLocation();
                screens
                    .iter()
                    .find(|screen| contains_pointer(screen, pointer))
                    .or_else(|| previous.and_then(|prev| screens.iter().find(|s| screen_id(s) == prev)))
            }
        }
        DisplayTarget::Id(id) => id.monitor().and_then(|m| {
            let want = m.native_id();
            screens.iter().find(|screen| screen_id(screen) == want)
        }),
        DisplayTarget::Native(crate::NativeDisplayId::MacOS(want)) => {
            screens.iter().find(|screen| screen_id(screen) == *want)
        }
        DisplayTarget::Native(_) => None,
    };
    found.or_else(|| screens.iter().next())
}

pub(crate) fn overlay_screen_area(options: &OverlayOptions) -> Option<(f32, f32)> {
    overlay_screen_area_on(options, None)
}

pub(super) fn overlay_screen_area_on(options: &OverlayOptions, previous: Option<u32>) -> Option<(f32, f32)> {
    let prefer_previous = !options.follow_pointer
        && options.placement.is_some_and(|p| p.pointer_offset().is_some());
    let frame = target_screen(options, previous, prefer_previous)?.frame();
    Some((frame.size.width as f32, frame.size.height as f32))
}

pub(super) fn overlay_rect_on(at: crate::overlay::Placement, options: &OverlayOptions, previous: Option<u32>) -> Option<NSRect> {
    overlay_rect_on_sized(at, options, previous, crate::ContentSizing::Fixed, crate::PointerEdgePolicy::Clamp).map(|(r, _)| r)
}

pub(super) fn overlay_rect_on_sized(at: crate::overlay::Placement, options: &OverlayOptions, previous: Option<u32>, sizing: crate::ContentSizing, policy: crate::PointerEdgePolicy) -> Option<(NSRect, u32)> {
    overlay_rect_on_sized_with(at, options, previous, sizing, false, policy)
}

pub(super) fn overlay_rect_on_sized_with(
    at: crate::overlay::Placement,
    options: &OverlayOptions,
    previous: Option<u32>,
    sizing: crate::ContentSizing,
    prefer_previous: bool,
    policy: crate::PointerEdgePolicy,
) -> Option<(NSRect, u32)> {
    let screen = target_screen(options, previous, prefer_previous)?;
    let sid = screen_id(&screen);
    let frame = screen.frame();
    let pointer = match options.placement {
        Some(crate::OverlayPlacement::AtPointer { .. }) => {
            let p = NSEvent::mouseLocation();
            contains_appkit_rect(frame, p).then_some((
                (p.x - frame.origin.x) as f32,
                (frame.origin.y + frame.size.height - p.y) as f32,
            ))
        }
        Some(crate::OverlayPlacement::FollowPointer { .. }) => {
            let p = NSEvent::mouseLocation();
            Some((
                (p.x - frame.origin.x) as f32,
                (frame.origin.y + frame.size.height - p.y) as f32,
            ))
        }
        _ => None,
    };
    let [x, y, w, h] = crate::overlay::sizing::local_rect_for_pointer_with_policy(
        at,
        options.placement,
        (frame.size.width as f32, frame.size.height as f32),
        sizing,
        pointer,
        policy,
    );
    Some((NSRect::new(NSPoint::new(frame.origin.x + x as f64, frame.origin.y + frame.size.height - (y + h) as f64), NSSize::new(w as f64, h as f64)), sid))
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;
