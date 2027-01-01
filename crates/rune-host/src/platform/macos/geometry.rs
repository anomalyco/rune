//! Display selection and window geometry in AppKit and Rune coordinates.

use crate::{DisplayTarget, OverlayOptions};
use rune_objc::app_kit::{NSDisplayGamut, NSEvent, NSScreen, NSView, NSWindow};
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, NSPoint, NSRect, NSSize, NSString, Retained, autoreleasepool, msg_send};

#[doc(hidden)] pub fn rune_ns_window(window: &winit::window::Window) -> Option<Retained<NSWindow>> {
    super::ns_window(window)
}

#[doc(hidden)] pub fn rune_content_view(window: &winit::window::Window) -> Option<Retained<NSView>> {
    super::content_view(window)
}

/// Returns all connected screens on the main thread, retaining each `NSScreen`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn rune_screens() -> Vec<Retained<NSScreen>> {
    if !NSThread::is_main_thread() {
        return Vec::new();
    }
    // SAFETY: Main thread verified above; every entry in `NSScreen.screens` is an `NSScreen`.
    unsafe {
        NSScreen::screens()
            .to_vec()
            .into_iter()
            .map(|obj| obj.cast::<NSScreen>())
            .collect()
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" { fn CGDisplayBounds(display: u32) -> NSRect; }

/// CoreGraphics queries are thread-safe; snapshot the display before queuing a UI request.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn pointer_display() -> Option<u32> {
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

#[doc(hidden)] pub fn place_window(window: &winit::window::Window, size: (f32, f32), request: &crate::windows::PlaceRequest) {
    let placement = match request.placement {
        crate::OverlayPlacement::FollowPointer { offset } => crate::OverlayPlacement::AtPointer { offset },
        other => other,
    };
    let options = OverlayOptions { display: request.display.clone(), placement: Some(placement), ..Default::default() };
    let rect = overlay_rect_on_sized_with(
        crate::windows::PlaceRequest::at(size),
        &options,
        None,
        crate::ContentSizing::Fixed,
        false,
        crate::PointerEdgePolicy::Clamp,
    )
    .map(|(r, _)| r);
    if let (Some(window), Some(rect)) = (rune_ns_window(window), rect)
        && window.frame() != rect
    {
        window.set_frame(rect, true);
    }
}

/// Primary screen height in AppKit logical points (`NSScreen::screens()[0].frame().size.height`),
/// used to flip bottom-up AppKit coordinates into top-down global Rune points.
#[doc(hidden)] pub fn primary_screen_height() -> Option<f64> {
    if !NSThread::is_main_thread() {
        return None;
    }
    autoreleasepool(|| rune_screens().first().map(|s| s.frame().size.height))
}

/// A window's outer frame, the visible area of its screen and its backing scale, in
/// top-down global points (AppKit's are bottom-up from the primary screen).
#[allow(unsafe_code)]
#[doc(hidden)] pub fn window_geometry(window: &winit::window::Window) -> Option<([f32; 4], [f32; 4], f32)> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = rune_ns_window(window)?;
    autoreleasepool(|| {
        let screens = rune_screens();
        let primary = screens.first()?.frame().size.height;
        let screen = ns.screen().or_else(|| {
            // SAFETY: Main thread verified via `NSThread::is_main_thread()` above.
            unsafe { NSScreen::main_screen() }
        })?;
        let flip = |r: NSRect| [r.origin.x as f32, (primary - r.origin.y - r.size.height) as f32, r.size.width as f32, r.size.height as f32];
        Some((flip(ns.frame()), flip(screen.visible_frame()), ns.backing_scale_factor() as f32))
    })
}

/// A window's content top-left in top-down global points: the panel's once one adopts it.
#[doc(hidden)] pub fn content_origin(window: &winit::window::Window) -> Option<(f32, f32)> {
    let primary = primary_screen_height()?;
    let ns = rune_ns_window(window)?;
    let r = ns.content_rect_for_frame_rect(ns.frame());
    Some((r.origin.x as f32, (primary - r.origin.y - r.size.height) as f32))
}

/// The backing scale `window` draws at: its screen's while it's on one, else that of the screen
/// holding most of its frame, where ordering it in will put it.
#[doc(hidden)] pub fn backing_scale(window: &winit::window::Window) -> Option<f32> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = rune_ns_window(window)?;
    if ns.is_visible() { return Some(ns.backing_scale_factor() as f32); }
    let f = ns.frame();
    let screens: Vec<_> = autoreleasepool(|| {
        rune_screens().iter().map(|s| {
            let r = s.frame();
            ([r.origin.x, r.origin.y, r.size.width, r.size.height], s.backing_scale_factor())
        }).collect()
    });
    let scale = crate::overlay::options::scale_under([f.origin.x, f.origin.y, f.size.width, f.size.height], &screens);
    Some(scale.unwrap_or_else(|| ns.backing_scale_factor()) as f32)
}

/// The outer size of a window whose content is `content` points.
#[doc(hidden)] pub fn outer_size(window: &winit::window::Window, (w, h): (f32, f32)) -> Option<(f32, f32)> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = rune_ns_window(window)?;
    let frame = ns.frame_rect_for_content_rect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(f64::from(w), f64::from(h))));
    Some((frame.size.width as f32, frame.size.height as f32))
}

/// Converts a content rect `[x, y, w, h]` in top-down global points to its `NSWindow` outer
/// frame rect in top-down global points via `frameRectForContentRect:`.
#[doc(hidden)] pub fn outer_rect_for_content(window: &winit::window::Window, [x, y, w, h]: [f32; 4]) -> Option<[f32; 4]> {
    let primary = primary_screen_height()?;
    let ns = rune_ns_window(window)?;
    let content = NSRect::new(
        NSPoint::new(f64::from(x), primary - f64::from(y) - f64::from(h)),
        NSSize::new(f64::from(w), f64::from(h)),
    );
    let outer = ns.frame_rect_for_content_rect(content);
    Some([
        outer.origin.x as f32,
        (primary - outer.origin.y - outer.size.height) as f32,
        outer.size.width as f32,
        outer.size.height as f32,
    ])
}

/// Converts an `NSWindow` outer frame rect `[x, y, w, h]` in top-down global points to its
/// content rect in top-down global points via `contentRectForFrameRect:`.
#[doc(hidden)] pub fn content_rect_for_outer(window: &winit::window::Window, [x, y, w, h]: [f32; 4]) -> Option<[f32; 4]> {
    let primary = primary_screen_height()?;
    let ns = rune_ns_window(window)?;
    let outer = NSRect::new(
        NSPoint::new(f64::from(x), primary - f64::from(y) - f64::from(h)),
        NSSize::new(f64::from(w), f64::from(h)),
    );
    let content = ns.content_rect_for_frame_rect(outer);
    Some([
        content.origin.x as f32,
        (primary - content.origin.y - content.size.height) as f32,
        content.size.width as f32,
        content.size.height as f32,
    ])
}

/// Usable work area (`NSScreen.visibleFrame`) in top-down global points for the screen best
/// matching `rect` (largest intersection, else nearest center).
#[doc(hidden)] pub fn visible_area_for_rect(rect: [f32; 4]) -> Option<[f32; 4]> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let rects = autoreleasepool(|| {
        let screens = rune_screens();
        let primary = screens.first()?.frame().size.height;
        let flip = |r: NSRect| [
            r.origin.x as f32,
            (primary - r.origin.y - r.size.height) as f32,
            r.size.width as f32,
            r.size.height as f32,
        ];
        Some(screens.iter().map(|s| (flip(s.frame()), flip(s.visible_frame()))).collect::<Vec<_>>())
    })?;
    crate::window::frame::pick_visible_area(rect, &rects)
}

/// The window's current outer frame size in AppKit logical points (`NSWindow.frame.size`),
/// following any adopting `NSPanel`. Returns `None` off the main thread or when no native
/// window is attached.
#[doc(hidden)] pub fn current_outer_size(window: &winit::window::Window) -> Option<(f32, f32)> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = rune_ns_window(window)?;
    let size = ns.frame().size;
    (size.width.is_finite() && size.height.is_finite()).then_some((size.width as f32, size.height as f32))
}

/// The window's current logical content size (in AppKit points) and backing scale factor, sampled
/// together from the same `NSWindow` (or adopting `NSPanel`) so callers never pair a physical size
/// from one display scale with a stale scale factor from another.
#[doc(hidden)] pub fn current_content_metrics(window: &winit::window::Window) -> Option<((f64, f64), f64)> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = rune_ns_window(window)?;
    let size = ns.content_rect_for_frame_rect(ns.frame()).size;
    let scale = ns.backing_scale_factor();
    (size.width.is_finite() && size.height.is_finite() && scale.is_finite() && scale > 0.0)
        .then_some(((size.width.max(0.0), size.height.max(0.0)), scale))
}

/// Moves a window's outer frame to `rect` (top-down global points) without drawing: the
/// caller draws its content at the new size in the same frame.
#[doc(hidden)] pub fn set_window_frame(window: &winit::window::Window, [x, y, w, h]: [f32; 4]) {
    let (Some(primary), Some(ns)) = (primary_screen_height(), rune_ns_window(window)) else { return };
    let rect = NSRect::new(NSPoint::new(f64::from(x), primary - f64::from(y) - f64::from(h)), NSSize::new(f64::from(w), f64::from(h)));
    if ns.frame() != rect { ns.set_frame(rect, false); }
}

/// Moves and resizes `window`'s outer frame (or its adopting `NSPanel`) atomically in top-down
/// global desktop points via `NSWindow::setFrame:display:`, returning the resulting logical
/// content size.
#[doc(hidden)] pub fn set_outer_frame(
    window: &winit::window::Window,
    position: (f64, f64),
    size: (f32, f32),
) -> Option<(f32, f32)> {
    let primary = primary_screen_height()?;
    let ns = rune_ns_window(window)?;
    let [x, y, w, h] = crate::window::handle::top_down_to_appkit_rect(primary, position, size);
    let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    if ns.frame() != rect {
        ns.set_frame(rect, true);
    }
    let content = ns.content_rect_for_frame_rect(ns.frame()).size;
    Some((content.width.max(1.0) as f32, content.height.max(1.0) as f32))
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn display_bounds(id: u32) -> [f64; 4] {
    // SAFETY: `CGDisplayBounds` is a pure CoreGraphics query accepting any `CGDirectDisplayID` (zero rect if invalid).
    let r = unsafe { CGDisplayBounds(id) };
    [r.origin.x, r.origin.y, r.size.width, r.size.height]
}

/// Whether the connected macOS screen matching `id` can represent Display P3.
#[doc(hidden)] pub fn display_wide_color(id: u32) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    autoreleasepool(|| {
        rune_screens()
            .into_iter()
            .find(|s| rune_screen_id(s) == id)
            .is_some_and(|s| s.can_represent_display_gamut(NSDisplayGamut::P3))
    })
}

/// The usable work area (`NSScreen.visibleFrame`, excluding the menu bar and Dock) of the
/// connected macOS screen matching `id`, in top-down physical desktop pixels matching
/// `Display::position` and `Display::size`.
#[doc(hidden)] pub fn display_work_area(id: u32) -> Option<((i32, i32), (u32, u32))> {
    if !NSThread::is_main_thread() {
        return None;
    }
    autoreleasepool(|| {
        let screens = rune_screens();
        let primary_height = screens.first()?.frame().size.height;
        let screen = screens.iter().find(|s| rune_screen_id(s) == id)?;
        let vf = screen.visible_frame();
        Some(crate::window::spec::macos_visible_frame_to_work_area(
            primary_height,
            [vf.origin.x, vf.origin.y, vf.size.width, vf.size.height],
            screen.backing_scale_factor(),
        ))
    })
}

/// Safe-area insets (`NSScreen.safeAreaInsets`, macOS 12+) of the connected macOS screen matching
/// `id`, in `[top, right, bottom, left]` logical points.
#[doc(hidden)] pub fn display_safe_area(id: u32) -> [f32; 4] {
    if !NSThread::is_main_thread() {
        return [0.0; 4];
    }
    autoreleasepool(|| {
        rune_screens()
            .into_iter()
            .find(|s| rune_screen_id(s) == id)
            .and_then(|s| s.safe_area_insets())
            .map_or([0.0; 4], |i| {
                crate::window::spec::macos_safe_area_insets(i.top, i.left, i.bottom, i.right)
            })
    })
}

fn display_auxiliary_area(id: u32, read: fn(&NSScreen) -> Option<NSRect>) -> Option<[f64; 4]> {
    if !NSThread::is_main_thread() {
        return None;
    }
    autoreleasepool(|| {
        let screens = rune_screens();
        let primary_height = screens.first()?.frame().size.height;
        let screen = screens.iter().find(|s| rune_screen_id(s) == id)?;
        let rect = read(screen)?;
        crate::window::spec::macos_appkit_rect_to_top_down_points(
            primary_height,
            [rect.origin.x, rect.origin.y, rect.size.width, rect.size.height],
        )
    })
}

/// Unobstructed top-left area beside the camera housing (`NSScreen.auxiliaryTopLeftArea`,
/// macOS 12+) in global top-down logical points, or `None` when absent.
#[doc(hidden)] pub fn display_auxiliary_top_left_area(id: u32) -> Option<[f64; 4]> {
    display_auxiliary_area(id, NSScreen::auxiliary_top_left_area)
}

/// Unobstructed top-right area beside the camera housing (`NSScreen.auxiliaryTopRightArea`,
/// macOS 12+) in global top-down logical points, or `None` when absent.
#[doc(hidden)] pub fn display_auxiliary_top_right_area(id: u32) -> Option<[f64; 4]> {
    display_auxiliary_area(id, NSScreen::auxiliary_top_right_area)
}

/// Connected macOS displays' global top-left point bounds (`CGDisplayBounds`) and backing scale
/// factors, plus `NSScreen::mainScreen`'s backing scale as the fallback scale.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn screen_bounds() -> (Vec<crate::window::placement::MacScreenBounds>, f64) {
    if !NSThread::is_main_thread() {
        return (Vec::new(), 1.0);
    }
    autoreleasepool(|| {
        // SAFETY: Main thread verified via `NSThread::is_main_thread()` above.
        let fallback = unsafe { NSScreen::main_screen() }
            .map(|s| s.backing_scale_factor())
            .filter(|s| *s > 0.0 && s.is_finite())
            .unwrap_or(1.0);
        let screens = rune_screens()
            .iter()
            .map(|s| {
                let [x, y, w, h] = display_bounds(rune_screen_id(s));
                crate::window::placement::MacScreenBounds {
                    origin_pt: (x, y),
                    size_pt: (w, h),
                    scale: s.backing_scale_factor(),
                }
            })
            .collect();
        (screens, fallback)
    })
}

#[doc(hidden)] pub fn overlay_rect(
    at: crate::overlay::Placement,
    options: &OverlayOptions,
) -> Option<NSRect> {
    overlay_rect_on(at, options, None)
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn rune_screen_id(screen: &NSScreen) -> u32 {
    let description = screen.device_description();
    let key = NSString::from_str("NSScreenNumber");
    // SAFETY: `description` is a live `NSDictionary` and `key` is a valid `NSString *`;
    // `objectForKey:` returns null or a borrowed `NSNumber *`.
    let number: *mut AnyObject = unsafe { msg_send![&*description, objectForKey: key.as_objc_ptr()] };
    if number.is_null() {
        0
    } else {
        // SAFETY: `NSScreenNumber` maps to an `NSNumber` answering `unsignedIntValue`.
        unsafe { msg_send![number, unsignedIntValue] }
    }
}


#[doc(hidden)] pub fn contains_pointer(screen: &NSScreen, pointer: NSPoint) -> bool {
    contains_appkit_rect(screen.frame(), pointer)
}

#[doc(hidden)] pub fn contains_appkit_rect(r: NSRect, pointer: NSPoint) -> bool {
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
#[doc(hidden)] pub fn resolve_follow_screen_id(
    screen_ids: &[u32],
    pinned_id: Option<u32>,
    panel_screen_id: Option<u32>,
) -> Option<u32> {
    pinned_id
        .filter(|id| screen_ids.contains(id))
        .or_else(|| panel_screen_id.filter(|id| screen_ids.contains(id)))
        .or_else(|| screen_ids.first().copied())
}

#[doc(hidden)] pub fn follow_rect_in_appkit_screen(
    screen_frame: NSRect,
    size: NSSize,
    offset: (f32, f32),
    pt: NSPoint,
    policy: crate::PointerEdgePolicy,
) -> NSRect {
    follow_rect_in_appkit_screen_with_insets(screen_frame, size, offset, pt, policy, [0.0; 4])
}

#[doc(hidden)] pub fn follow_rect_in_appkit_screen_with_insets(
    screen_frame: NSRect,
    size: NSSize,
    offset: (f32, f32),
    pt: NSPoint,
    policy: crate::PointerEdgePolicy,
    insets: [f32; 4],
) -> NSRect {
    let local = (
        (pt.x - screen_frame.origin.x) as f32,
        (screen_frame.origin.y + screen_frame.size.height - pt.y) as f32,
    );
    let (lx, ly) = crate::overlay::options::place_at_pointer_with_insets(
        (size.width as f32, size.height as f32),
        offset,
        Some(local),
        (screen_frame.size.width as f32, screen_frame.size.height as f32),
        policy,
        insets,
    );
    NSRect::new(
        NSPoint::new(
            screen_frame.origin.x + f64::from(lx),
            screen_frame.origin.y + screen_frame.size.height - f64::from(ly) - size.height,
        ),
        size,
    )
}

fn target_screen(options: &OverlayOptions, previous: Option<u32>, prefer_previous: bool) -> Option<Retained<NSScreen>> {
    use winit::platform::macos::MonitorHandleExtMacOS;
    if !NSThread::is_main_thread() {
        return None;
    }
    autoreleasepool(|| {
        let screens = rune_screens();
        let found = match &options.display {
            DisplayTarget::Primary => None,
            DisplayTarget::UnderPointer => {
                if prefer_previous
                    && let Some(prev) = previous
                    && let Some(screen) = screens.iter().find(|s| rune_screen_id(s) == prev)
                {
                    Some(screen.clone())
                } else {
                    let pointer = NSEvent::mouse_location();
                    screens
                        .iter()
                        .find(|screen| contains_pointer(screen, pointer))
                        .or_else(|| previous.and_then(|prev| screens.iter().find(|s| rune_screen_id(s) == prev)))
                        .cloned()
                }
            }
            DisplayTarget::Id(id) => id.monitor().and_then(|m| {
                let want = m.native_id();
                screens.iter().find(|screen| rune_screen_id(screen) == want).cloned()
            }),
            DisplayTarget::Native(crate::NativeDisplayId::MacOS(want)) => {
                screens.iter().find(|screen| rune_screen_id(screen) == *want).cloned()
            }
            DisplayTarget::Native(_) => None,
        };
        found.or_else(|| screens.into_iter().next())
    })
}

#[doc(hidden)] pub fn overlay_screen_area(options: &OverlayOptions) -> Option<(f32, f32)> {
    overlay_screen_area_on(options, None)
}

#[doc(hidden)] pub fn overlay_screen_area_on(options: &OverlayOptions, previous: Option<u32>) -> Option<(f32, f32)> {
    let prefer_previous = !options.follow_pointer
        && options.placement.is_some_and(|p| p.pointer_offset().is_some());
    let frame = target_screen(options, previous, prefer_previous)?.frame();
    Some((frame.size.width as f32, frame.size.height as f32))
}

#[doc(hidden)] pub fn overlay_screen_scale_on(options: &OverlayOptions, previous: Option<u32>) -> Option<f32> {
    let prefer_previous = !options.follow_pointer
        && options.placement.is_some_and(|p| p.pointer_offset().is_some());
    let scale = target_screen(options, previous, prefer_previous)?.backing_scale_factor() as f32;
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

#[doc(hidden)] pub fn overlay_rect_on(at: crate::overlay::Placement, options: &OverlayOptions, previous: Option<u32>) -> Option<NSRect> {
    overlay_rect_on_sized(at, options, previous, crate::ContentSizing::Fixed, crate::PointerEdgePolicy::Clamp).map(|(r, _)| r)
}

#[doc(hidden)] pub fn overlay_rect_on_sized(at: crate::overlay::Placement, options: &OverlayOptions, previous: Option<u32>, sizing: crate::ContentSizing, policy: crate::PointerEdgePolicy) -> Option<(NSRect, u32)> {
    overlay_rect_on_sized_with(at, options, previous, sizing, false, policy)
}

#[doc(hidden)] pub fn overlay_rect_on_sized_with(
    at: crate::overlay::Placement,
    options: &OverlayOptions,
    previous: Option<u32>,
    sizing: crate::ContentSizing,
    prefer_previous: bool,
    policy: crate::PointerEdgePolicy,
) -> Option<(NSRect, u32)> {
    let screen = target_screen(options, previous, prefer_previous)?;
    let sid = rune_screen_id(&screen);
    let frame = screen.frame();
    let pointer = match options.placement {
        Some(crate::OverlayPlacement::AtPointer { .. }) => {
            let p = NSEvent::mouse_location();
            contains_appkit_rect(frame, p).then_some((
                (p.x - frame.origin.x) as f32,
                (frame.origin.y + frame.size.height - p.y) as f32,
            ))
        }
        Some(crate::OverlayPlacement::FollowPointer { .. }) => {
            let p = NSEvent::mouse_location();
            Some((
                (p.x - frame.origin.x) as f32,
                (frame.origin.y + frame.size.height - p.y) as f32,
            ))
        }
        _ => None,
    };
    let [x, y, w, h] = crate::overlay::sizing::local_rect_for_pointer_with_policy_and_insets(
        at,
        options.placement,
        (frame.size.width as f32, frame.size.height as f32),
        sizing,
        pointer,
        policy,
        options.pointer_insets,
    );
    Some((NSRect::new(NSPoint::new(frame.origin.x + x as f64, frame.origin.y + frame.size.height - (y + h) as f64), NSSize::new(w as f64, h as f64)), sid))
}
