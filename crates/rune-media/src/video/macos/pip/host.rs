//! Invisible AppKit `NSView` anchor giving macOS `AVPictureInPictureController` a live
//! `sourceWindow` so `stopPictureInPicture` enters AVKit's stop-and-restore path (#4477).

#![allow(unsafe_code)]

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{MainThreadMarker, msg_send};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    static NSApp: *mut AnyObject;
}

/// `NSWindowOrderingMode::NSWindowBelow` places the anchor view behind sibling subviews.
const NS_WINDOW_BELOW: isize = -1;

/// Attaches `layer` inside an invisible, non-interactive `NSView` anchored to a live app
/// `NSWindow`, returning the retained anchor view if one was attached.
pub(super) fn attach_host_view(layer: &AnyObject, mtm: MainThreadMarker) -> Option<Retained<AnyObject>> {
    let content_view = find_host_content_view(mtm)?;
    let view_cls = AnyClass::get(c"NSView")?;
    // Positioned outside `[0..w, 0..h]` at zero alpha and clipped to 1x1 so it never paints over
    // the Metal canvas or intercepts hit-testing, while still giving `AVPlayerLayer` a non-empty,
    // non-hidden `NSView` attached to a live `NSWindow`.
    let frame = CGRect::new(CGPoint::new(-1.0, -1.0), CGSize::new(1.0, 1.0));
    let alpha: CGFloat = 0.0;
    // SAFETY: main thread (`mtm`); `view_cls` is `NSView`, `content_view` is a live window
    // `contentView`, and `layer` is our unattached `AVPlayerLayer`.
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![view_cls, alloc];
        let view: Option<Retained<AnyObject>> = msg_send![alloc, initWithFrame: frame];
        let view = view?;
        let _: () = msg_send![&*view, setWantsLayer: Bool::YES];
        let _: () = msg_send![&*view, setAlphaValue: alpha];
        let _: () = msg_send![
            &*content_view,
            addSubview: &*view,
            positioned: NS_WINDOW_BELOW,
            relativeTo: std::ptr::null::<AnyObject>()
        ];
        let Some(root_layer) = view_layer(&view) else {
            let _: () = msg_send![&*view, removeFromSuperview];
            return None;
        };
        let _: () = msg_send![&*root_layer, setMasksToBounds: Bool::YES];
        let _: () = msg_send![&*root_layer, addSublayer: layer];
        Some(view)
    }
}

/// Keeps `host_view` attached to a live app `NSWindow` without disturbing `layer` if AVKit has
/// already reparented it into an active floating PiP panel.
pub(super) fn ensure_host_window(
    host_view: &mut Option<Retained<AnyObject>>,
    layer: &AnyObject,
    is_active: bool,
    mtm: MainThreadMarker,
) {
    if let Some(view) = host_view.as_deref() {
        // SAFETY: main thread (`mtm`); `view` and `layer` are live AppKit/CoreAnimation objects.
        unsafe {
            let win: *mut AnyObject = msg_send![view, window];
            if win.is_null()
                && let Some(content_view) = find_host_content_view(mtm)
            {
                let _: () = msg_send![view, removeFromSuperview];
                let _: () = msg_send![
                    &*content_view,
                    addSubview: view,
                    positioned: NS_WINDOW_BELOW,
                    relativeTo: std::ptr::null::<AnyObject>()
                ];
            }
            if !is_active {
                let sup: *mut AnyObject = msg_send![layer, superlayer];
                if sup.is_null()
                    && let Some(root_layer) = view_layer(view)
                {
                    let _: () = msg_send![&*root_layer, setMasksToBounds: Bool::YES];
                    let _: () = msg_send![&*root_layer, addSublayer: layer];
                }
            }
        }
        return;
    }
    // Only attach when `layer` has no superlayer so we never steal it from a live PiP panel.
    // SAFETY: `layer` is a live `AVPlayerLayer` on the main thread.
    let sup: *mut AnyObject = unsafe { msg_send![layer, superlayer] };
    if sup.is_null() {
        *host_view = attach_host_view(layer, mtm);
    }
}

/// Removes `layer` from its superlayer and `host_view` (if any) from its superview.
pub(super) fn detach_layer_and_host(layer: &AnyObject, host_view: Option<&AnyObject>) {
    // SAFETY: main-thread teardown of our owned `AVPlayerLayer` and optional anchor `NSView`.
    unsafe {
        let _: () = msg_send![layer, removeFromSuperlayer];
        if let Some(view) = host_view {
            let _: () = msg_send![view, removeFromSuperview];
        }
    }
}

/// # Safety
/// `view` must be a live layer-backed `NSView` on the main thread.
unsafe fn view_layer(view: &AnyObject) -> Option<Retained<AnyObject>> {
    // SAFETY: caller guarantees `view` is a live `NSView` on the main thread.
    unsafe { msg_send![view, layer] }
}

/// Returns the `contentView` of a live non-panel `NSWindow` without initializing `NSApplication`.
pub(super) fn find_host_content_view(_mtm: MainThreadMarker) -> Option<Retained<AnyObject>> {
    // SAFETY: main thread (`_mtm`); `NSApp` is AppKit's global `NSApplication *`, NULL until
    // `+[NSApplication sharedApplication]` runs, so reading it never initializes AppKit in tests.
    let app: *mut AnyObject = unsafe { (&raw const NSApp).read() };
    if app.is_null() {
        return None;
    }
    let panel_cls = AnyClass::get(c"NSPanel");
    // SAFETY: `app` is the live main-thread `NSApplication` singleton.
    unsafe {
        let key: *mut AnyObject = msg_send![app, keyWindow];
        if let Some(view) = usable_content_view(key, panel_cls, true) {
            return Some(view);
        }
        let main: *mut AnyObject = msg_send![app, mainWindow];
        if let Some(view) = usable_content_view(main, panel_cls, true) {
            return Some(view);
        }
        let ordered: Option<Retained<AnyObject>> = msg_send![app, orderedWindows];
        if let Some(arr) = ordered.as_deref()
            && let Some(view) = first_window_content_view(arr, panel_cls, true)
        {
            return Some(view);
        }
        let windows: Option<Retained<AnyObject>> = msg_send![app, windows];
        if let Some(arr) = windows.as_deref() {
            return first_window_content_view(arr, panel_cls, true)
                .or_else(|| first_window_content_view(arr, panel_cls, false));
        }
    }
    None
}

/// # Safety
/// `windows` must be a live `NSArray<NSWindow *>` accessed on the main thread.
unsafe fn first_window_content_view(
    windows: &AnyObject,
    panel_cls: Option<&AnyClass>,
    require_visible: bool,
) -> Option<Retained<AnyObject>> {
    // SAFETY: caller guarantees `windows` is a live `NSArray` on the main thread.
    let count: usize = unsafe { msg_send![windows, count] };
    for i in 0..count {
        // SAFETY: `i < count` on the live main-thread `NSArray`.
        let win: *mut AnyObject = unsafe { msg_send![windows, objectAtIndex: i] };
        // SAFETY: each entry is a live `NSWindow` on the main thread.
        if let Some(view) = unsafe { usable_content_view(win, panel_cls, require_visible) } {
            return Some(view);
        }
    }
    None
}

/// # Safety
/// `win` must be null or a live `NSWindow` accessed on the main thread.
unsafe fn usable_content_view(
    win: *mut AnyObject,
    panel_cls: Option<&AnyClass>,
    require_visible: bool,
) -> Option<Retained<AnyObject>> {
    if win.is_null() {
        return None;
    }
    if let Some(panel_cls) = panel_cls {
        // SAFETY: `win` is a live `NSWindow` and `panel_cls` is `NSPanel`.
        let is_panel: Bool = unsafe { msg_send![win, isKindOfClass: panel_cls] };
        if is_panel.as_bool() {
            return None;
        }
    }
    if require_visible {
        // SAFETY: `win` is a live `NSWindow` on the main thread.
        let visible: Bool = unsafe { msg_send![win, isVisible] };
        if !visible.as_bool() {
            return None;
        }
    }
    // SAFETY: `win` is a live `NSWindow` on the main thread.
    unsafe { msg_send![win, contentView] }
}

#[cfg(test)]
pub(in crate::video::macos) fn nsapp_is_null() -> bool {
    // SAFETY: read-only inspection of AppKit's global `NSApp` pointer without initializing it.
    unsafe { (&raw const NSApp).read().is_null() }
}
