//! Objective-C wrappers for [`NSWindow`] and [`NSPanel`].

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::NSURL;
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{
    AnyObject, BOOL, CGFloat, NSInteger, NSPoint, NSRect, NSSize, from_objc_bool, objc_bool,
};
use crate::{class, msg_send};

use super::enums::{NSBackingStoreType, NSWindowTitleVisibility};
use super::flags::{NSWindowCollectionBehavior, NSWindowStyleMask};
use super::sys::{NSColor, NSColorSpace, NSScreen, NSView, NSWindow};
use super::types::NSWindowLevel;

impl NSWindow {
    /// Creates an `NSWindow` via `initWithContentRect:styleMask:backing:defer:`
    /// and disables AppKit's default `isReleasedWhenClosed` flag so closing the
    /// window and later dropping [`Retained<Self>`] cannot double-release it.
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn init_with_content_rect(
        content_rect: NSRect,
        style_mask: NSWindowStyleMask,
        backing: NSBackingStoreType,
        defer: bool,
    ) -> Retained<Self> {
        let cls = class!(NSWindow);
        // SAFETY: `alloc` + `initWithContentRect:styleMask:backing:defer:` returns `+1`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithContentRect: content_rect,
                styleMask: style_mask,
                backing: backing,
                defer: objc_bool(defer)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        let win = unsafe { Retained::from_retained(raw) }
            .expect("NSWindow.initWithContentRect:styleMask:backing:defer: failed");
        // SAFETY: `win` is newly initialized and owned by `Retained<Self>`;
        // clearing `releasedWhenClosed` prevents double-release on `close()`.
        unsafe { win.set_released_when_closed(false) };
        win
    }

    /// Controls whether AppKit releases the window when closed (`setReleasedWhenClosed:`).
    ///
    /// # Safety
    ///
    /// Setting this to `true` while managing ownership with `Retained<NSWindow>`
    /// causes an extra release on `close()`; only pass `false` unless ownership
    /// is explicitly transferred to AppKit.
    #[inline]
    pub unsafe fn set_released_when_closed(&self, released_when_closed: bool) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setReleasedWhenClosed: objc_bool(released_when_closed)
            ];
        }
    }

    /// Returns the window's content view, if any.
    #[inline]
    pub fn content_view(&self) -> Option<Retained<NSView>> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut NSView = unsafe { msg_send![self.as_objc_ptr(), contentView] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the window's content view.
    #[inline]
    pub fn set_content_view(&self, view: Option<&NSView>) {
        // SAFETY: `self` is valid; `view` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentView: opt_ptr(view)];
        }
    }

    /// Returns the window's delegate, if set.
    #[inline]
    pub fn delegate(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), delegate] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the window's delegate (`setDelegate:`).
    ///
    /// # Safety
    ///
    /// `delegate`, if `Some`, must conform to `NSWindowDelegate` with ABI-matching
    /// selector implementations. `NSWindow` stores the delegate weakly/unretained.
    #[inline]
    pub unsafe fn set_delegate(&self, delegate: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDelegate: opt_ptr(delegate)];
        }
    }

    /// Returns the window title string.
    #[inline]
    pub fn title(&self) -> NSString {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), title] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSWindow.title returned NULL")
    }

    /// Sets the window title string.
    #[inline]
    pub fn set_title(&self, title: &NSString) {
        // SAFETY: `self` and `title` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTitle: title.as_objc_ptr()];
        }
    }

    /// Sets the window title visibility (`setTitleVisibility:`).
    #[inline]
    pub fn set_title_visibility(&self, visibility: NSWindowTitleVisibility) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTitleVisibility: visibility];
        }
    }

    /// Sets whether the title bar is drawn transparently.
    #[inline]
    pub fn set_titlebar_appears_transparent(&self, transparent: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setTitlebarAppearsTransparent: objc_bool(transparent)
            ];
        }
    }

    /// Returns the window's style mask.
    #[inline]
    pub fn style_mask(&self) -> NSWindowStyleMask {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), styleMask] }
    }

    /// Sets the window's style mask.
    #[inline]
    pub fn set_style_mask(&self, mask: NSWindowStyleMask) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStyleMask: mask];
        }
    }

    /// Returns the window frame rectangle in screen coordinates.
    #[inline]
    pub fn frame(&self) -> NSRect {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), frame] }
    }

    /// Sets the window frame rectangle (`setFrame:display:`).
    #[inline]
    pub fn set_frame(&self, frame: NSRect, display: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setFrame: frame, display: objc_bool(display)];
        }
    }

    /// Sets the window frame rectangle (`setFrame:display:animate:`).
    #[inline]
    pub fn set_frame_animate(&self, frame: NSRect, display: bool, animate: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setFrame: frame,
                display: objc_bool(display),
                animate: objc_bool(animate)
            ];
        }
    }

    /// Sets the window's content area size (`setContentSize:`).
    #[inline]
    pub fn set_content_size(&self, size: NSSize) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentSize: size];
        }
    }

    /// Converts a frame rectangle to its content rectangle.
    #[inline]
    pub fn content_rect_for_frame_rect(&self, frame: NSRect) -> NSRect {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), contentRectForFrameRect: frame] }
    }

    /// Converts a content rectangle to its frame rectangle.
    #[inline]
    pub fn frame_rect_for_content_rect(&self, content: NSRect) -> NSRect {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), frameRectForContentRect: content] }
    }

    /// Converts a rectangle from window coordinates to screen coordinates.
    #[inline]
    pub fn convert_rect_to_screen(&self, rect: NSRect) -> NSRect {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), convertRectToScreen: rect] }
    }

    /// Converts a rectangle from screen coordinates to window coordinates.
    #[inline]
    pub fn convert_rect_from_screen(&self, rect: NSRect) -> NSRect {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), convertRectFromScreen: rect] }
    }

    /// Converts a point from screen coordinates to window coordinates.
    #[inline]
    pub fn convert_point_from_screen(&self, point: NSPoint) -> NSPoint {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), convertPointFromScreen: point] }
    }

    /// Converts a point from window coordinates to screen coordinates.
    #[inline]
    pub fn convert_point_to_screen(&self, point: NSPoint) -> NSPoint {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), convertPointToScreen: point] }
    }

    /// Returns the window's backing scale factor.
    #[inline]
    pub fn backing_scale_factor(&self) -> CGFloat {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), backingScaleFactor] }
    }

    /// Returns the screen containing most of the window, if any.
    #[inline]
    pub fn screen(&self) -> Option<Retained<NSScreen>> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut NSScreen = unsafe { msg_send![self.as_objc_ptr(), screen] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the window server's window number (`windowNumber`).
    #[inline]
    pub fn window_number(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), windowNumber] }
    }

    /// Returns the window's stacking level.
    #[inline]
    pub fn level(&self) -> NSWindowLevel {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), level] }
    }

    /// Sets the window's stacking level.
    #[inline]
    pub fn set_level(&self, level: NSWindowLevel) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLevel: level];
        }
    }

    /// Returns the window's Spaces/collection behavior mask.
    #[inline]
    pub fn collection_behavior(&self) -> NSWindowCollectionBehavior {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), collectionBehavior] }
    }

    /// Sets the window's Spaces/collection behavior mask.
    #[inline]
    pub fn set_collection_behavior(&self, behavior: NSWindowCollectionBehavior) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCollectionBehavior: behavior];
        }
    }

    /// Returns `true` if the window is on screen (`isVisible`).
    #[inline]
    pub fn is_visible(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isVisible] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the window is on the currently active Space (`isOnActiveSpace`).
    #[inline]
    pub fn is_on_active_space(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isOnActiveSpace] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the window is the key window (`isKeyWindow`).
    #[inline]
    pub fn is_key_window(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isKeyWindow] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the window is the main window (`isMainWindow`).
    #[inline]
    pub fn is_main_window(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isMainWindow] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the window is minimized to the Dock (`isMiniaturized`).
    #[inline]
    pub fn is_miniaturized(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isMiniaturized] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the window is zoomed (`isZoomed`).
    #[inline]
    pub fn is_zoomed(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isZoomed] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the window is currently in live resize (`inLiveResize`).
    #[inline]
    pub fn in_live_resize(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), inLiveResize] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the window is opaque (`isOpaque`).
    #[inline]
    pub fn is_opaque(&self) -> bool {
        // SAFETY: `self` is a valid `NSWindow`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isOpaque] };
        from_objc_bool(ok)
    }

    /// Sets whether the window is opaque.
    #[inline]
    pub fn set_opaque(&self, opaque: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setOpaque: objc_bool(opaque)];
        }
    }

    /// Returns the window's alpha transparency value (`0.0..=1.0`).
    #[inline]
    pub fn alpha_value(&self) -> CGFloat {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), alphaValue] }
    }

    /// Sets the window's alpha transparency value (`0.0..=1.0`).
    #[inline]
    pub fn set_alpha_value(&self, alpha: CGFloat) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAlphaValue: alpha];
        }
    }

    /// Sets the window's background color.
    #[inline]
    pub fn set_background_color(&self, color: Option<&NSColor>) {
        // SAFETY: `self` is valid; `color` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBackgroundColor: opt_ptr(color)];
        }
    }

    /// Sets the window's color space (`None` restores the default).
    #[inline]
    pub fn set_color_space(&self, color_space: Option<&NSColorSpace>) {
        // SAFETY: `self` is valid; `color_space` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setColorSpace: opt_ptr(color_space)];
        }
    }

    /// Sets whether the window draws a drop shadow (`setHasShadow:`).
    #[inline]
    pub fn set_has_shadow(&self, has_shadow: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHasShadow: objc_bool(has_shadow)];
        }
    }

    /// Invalidates the cached window shadow (`invalidateShadow`).
    #[inline]
    pub fn invalidate_shadow(&self) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), invalidateShadow];
        }
    }

    /// Sets whether the window ignores mouse events (`setIgnoresMouseEvents:`).
    #[inline]
    pub fn set_ignores_mouse_events(&self, ignores: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setIgnoresMouseEvents: objc_bool(ignores)];
        }
    }

    /// Sets whether the window accepts mouse-moved events.
    #[inline]
    pub fn set_accepts_mouse_moved_events(&self, accepts: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setAcceptsMouseMovedEvents: objc_bool(accepts)
            ];
        }
    }

    /// Sets whether the window hides when the application deactivates.
    #[inline]
    pub fn set_hides_on_deactivate(&self, hides: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHidesOnDeactivate: objc_bool(hides)];
        }
    }

    /// Sets whether the window can be dragged by its background.
    #[inline]
    pub fn set_movable_by_window_background(&self, movable: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setMovableByWindowBackground: objc_bool(movable)
            ];
        }
    }

    /// Sets whether the window displays a dirty-document dot.
    #[inline]
    pub fn set_document_edited(&self, edited: bool) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDocumentEdited: objc_bool(edited)];
        }
    }

    /// Returns the window's represented URL, if any.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn represented_url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), representedURL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets (or clears when `None`) the window's represented URL.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_represented_url(&self, url: Option<&NSURL>) {
        // SAFETY: `self` is valid; `url` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRepresentedURL: opt_ptr(url)];
        }
    }

    /// Sets the window's represented filename path.
    #[inline]
    pub fn set_represented_filename(&self, filename: &NSString) {
        // SAFETY: `self` and `filename` are valid.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setRepresentedFilename: filename.as_objc_ptr()];
        }
    }
}
