//! Ordering, chrome, sharing, appearance, and [`NSPanel`] helpers for [`NSWindow`].

use crate::cf::NSString;
use crate::foundation::NSArray;
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSInteger, NSRect, NSSize, NSUInteger, from_objc_bool, objc_bool};
use crate::{class, msg_send};

use super::enums::{
    NSBackingStoreType, NSWindowAnimationBehavior, NSWindowButton, NSWindowOrderingMode,
    NSWindowSharingType, NSWindowTabbingMode,
};
use super::flags::{NSWindowOcclusionState, NSWindowStyleMask};
use super::sys::{NSAppearance, NSButton, NSPanel, NSResponder, NSWindow};

impl NSWindow {
    /// Orders the window to the front and makes it key (`makeKeyAndOrderFront:`).
    #[inline]
    pub fn make_key_and_order_front(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), makeKeyAndOrderFront: opt_ptr(sender)];
        }
    }

    /// Orders the window to the front without making it key (`orderFront:`).
    #[inline]
    pub fn order_front(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), orderFront: opt_ptr(sender)];
        }
    }

    /// Orders the window to the front even when the application is inactive.
    #[inline]
    pub fn order_front_regardless(&self) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), orderFrontRegardless];
        }
    }

    /// Removes the window from the screen list (`orderOut:`).
    #[inline]
    pub fn order_out(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), orderOut: opt_ptr(sender)];
        }
    }

    /// Repositions the window relative to `other_window_number`.
    #[inline]
    pub fn order_window(&self, place: NSWindowOrderingMode, other_window_number: NSInteger) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                orderWindow: place,
                relativeTo: other_window_number
            ];
        }
    }

    /// Attaches `child` as a child window of `self` (`addChildWindow:ordered:`).
    #[inline]
    pub fn add_child_window(&self, child: &NSWindow, ordered: NSWindowOrderingMode) {
        // SAFETY: `self` and `child` are valid `NSWindow` instances on the main thread.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                addChildWindow: child.as_objc_ptr(),
                ordered: ordered
            ];
        }
    }

    /// Detaches `child` from `self`'s child windows (`removeChildWindow:`).
    #[inline]
    pub fn remove_child_window(&self, child: &NSWindow) {
        // SAFETY: `self` and `child` are valid `NSWindow` instances on the main thread.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeChildWindow: child.as_objc_ptr()];
        }
    }

    /// Returns this window's parent window, if attached as a child window (`parentWindow`).
    #[inline]
    pub fn parent_window(&self) -> Option<Retained<NSWindow>> {
        // SAFETY: `self` is a valid `NSWindow`; `parentWindow` returns null or a borrowed `NSWindow *`.
        let raw: *mut NSWindow = unsafe { msg_send![self.as_objc_ptr(), parentWindow] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns this window's attached child windows (`childWindows`), or an empty `Vec` when none.
    #[inline]
    pub fn child_windows(&self) -> Vec<Retained<NSWindow>> {
        // SAFETY: `self` is a valid `NSWindow`; `childWindows` returns null or an `NSArray<NSWindow *> *`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), childWindows] };
        // SAFETY: Retains `raw` if non-null.
        let Some(array) = (unsafe { Retained::retain_raw(raw) }) else {
            return Vec::new();
        };
        array
            .to_vec()
            .into_iter()
            // SAFETY: Every element of `NSWindow.childWindows` is an `NSWindow`.
            .map(|obj| unsafe { obj.cast::<NSWindow>() })
            .collect()
    }

    /// Returns window numbers in front-to-back order (`+[NSWindow windowNumbersWithOptions:]`).
    #[inline]
    pub fn window_numbers_with_options(options: NSUInteger) -> Vec<NSInteger> {
        let cls = class!(NSWindow);
        // SAFETY: `+[NSWindow windowNumbersWithOptions:]` returns null or an `NSArray<NSNumber *> *`.
        let raw: *mut NSArray = unsafe { msg_send![cls, windowNumbersWithOptions: options] };
        // SAFETY: Retains `raw` if non-null.
        let Some(array) = (unsafe { Retained::retain_raw(raw) }) else {
            return Vec::new();
        };
        array
            .to_vec()
            .into_iter()
            // SAFETY: Every element returned by `windowNumbersWithOptions:` is an `NSNumber`.
            .map(|num| unsafe { msg_send![&*num, integerValue] })
            .collect()
    }

    /// Makes the window key (`makeKeyWindow`).
    #[inline]
    pub fn make_key_window(&self) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), makeKeyWindow];
        }
    }

    /// Resigns key-window status (`resignKeyWindow`).
    #[inline]
    pub fn resign_key_window(&self) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), resignKeyWindow];
        }
    }

    /// Makes the window main (`makeMainWindow`).
    #[inline]
    pub fn make_main_window(&self) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), makeMainWindow];
        }
    }

    /// Closes the window (`close`).
    ///
    /// Windows constructed via [`NSWindow::init_with_content_rect`] or
    /// [`NSPanel::init_with_content_rect`] have `isReleasedWhenClosed` set to
    /// `false`, so calling `close` before dropping [`Retained`] will not
    /// double-release them unless overridden with `set_released_when_closed(true)`.
    #[inline]
    pub fn close(&self) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), close];
        }
    }

    /// Minimizes the window (`miniaturize:`).
    #[inline]
    pub fn miniaturize(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), miniaturize: opt_ptr(sender)];
        }
    }

    /// Restores a minimized window (`deminiaturize:`).
    #[inline]
    pub fn deminiaturize(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), deminiaturize: opt_ptr(sender)];
        }
    }

    /// Toggles window zoom (`zoom:`).
    #[inline]
    pub fn zoom(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), zoom: opt_ptr(sender)];
        }
    }

    /// Centers the window on screen (`center`).
    #[inline]
    pub fn center(&self) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), center];
        }
    }

    /// Toggles macOS native full screen (`toggleFullScreen:`).
    #[inline]
    pub fn toggle_full_screen(&self, sender: Option<&AnyObject>) {
        // SAFETY: `self` is valid; `sender` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), toggleFullScreen: opt_ptr(sender)];
        }
    }

    /// Returns the window's occlusion state (`occlusionState`).
    #[inline]
    pub fn occlusion_state(&self) -> NSWindowOcclusionState {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), occlusionState] }
    }

    /// Returns the window's screen-capture sharing policy.
    #[inline]
    pub fn sharing_type(&self) -> NSWindowSharingType {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), sharingType] }
    }

    /// Sets the window's screen-capture sharing policy.
    #[inline]
    pub fn set_sharing_type(&self, sharing_type: NSWindowSharingType) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSharingType: sharing_type];
        }
    }

    /// Returns the window's order-in/order-out animation behavior.
    #[inline]
    pub fn animation_behavior(&self) -> NSWindowAnimationBehavior {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe { msg_send![self.as_objc_ptr(), animationBehavior] }
    }

    /// Sets the window's order-in/order-out animation behavior.
    #[inline]
    pub fn set_animation_behavior(&self, behavior: NSWindowAnimationBehavior) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAnimationBehavior: behavior];
        }
    }

    /// Sets the window's automatic tabbing mode.
    #[inline]
    pub fn set_tabbing_mode(&self, mode: NSWindowTabbingMode) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTabbingMode: mode];
        }
    }

    /// Sets the window's non-null tabbing group identifier (`setTabbingIdentifier:`).
    #[inline]
    pub fn set_tabbing_identifier(&self, identifier: &NSString) {
        // SAFETY: Both `self` and `identifier` are valid (AppKit requires non-null).
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setTabbingIdentifier: identifier.as_objc_ptr()];
        }
    }

    /// Returns a standard title-bar button (close, miniaturize, zoom), if present.
    #[inline]
    pub fn standard_window_button(&self, button: NSWindowButton) -> Option<Retained<NSButton>> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut NSButton =
            unsafe { msg_send![self.as_objc_ptr(), standardWindowButton: button] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the window's current first responder, if any.
    #[inline]
    pub fn first_responder(&self) -> Option<Retained<NSResponder>> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut NSResponder = unsafe { msg_send![self.as_objc_ptr(), firstResponder] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Attempts to make `responder` the first responder, returning `true` on success.
    #[inline]
    pub fn make_first_responder(&self, responder: Option<&NSResponder>) -> bool {
        // SAFETY: `self` is valid; `responder` is null or valid.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), makeFirstResponder: opt_ptr(responder)] };
        from_objc_bool(ok)
    }

    /// Sets the minimum content size.
    #[inline]
    pub fn set_content_min_size(&self, size: NSSize) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentMinSize: size];
        }
    }

    /// Sets the maximum content size.
    #[inline]
    pub fn set_content_max_size(&self, size: NSSize) {
        // SAFETY: `self` is a valid `NSWindow`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentMaxSize: size];
        }
    }

    /// Sets (or clears when `None`) the window's explicit appearance override.
    #[inline]
    pub fn set_appearance(&self, appearance: Option<&NSAppearance>) {
        // SAFETY: `self` is valid; `appearance` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAppearance: opt_ptr(appearance)];
        }
    }

    /// Returns the window's effective appearance (`effectiveAppearance`).
    #[inline]
    pub fn effective_appearance(&self) -> Retained<NSAppearance> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut NSAppearance = unsafe { msg_send![self.as_objc_ptr(), effectiveAppearance] };
        // SAFETY: Retains the returned appearance.
        unsafe { Retained::retain_raw(raw) }.expect("NSWindow.effectiveAppearance returned NULL")
    }

    /// Returns the `NSAnimatablePropertyContainer` animator proxy (`animator`).
    #[inline]
    pub fn animator(&self) -> Retained<Self> {
        // SAFETY: `self` is a valid `NSWindow`.
        let raw: *mut Self = unsafe { msg_send![self.as_objc_ptr(), animator] };
        // SAFETY: Retains the returned animator proxy.
        unsafe { Retained::retain_raw(raw) }.expect("NSWindow.animator returned NULL")
    }
}

impl NSPanel {
    /// Creates an `NSPanel` via `initWithContentRect:styleMask:backing:defer:`
    /// and disables AppKit's default `isReleasedWhenClosed` flag so closing the
    /// panel and later dropping [`Retained<Self>`] cannot double-release it.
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
        let cls = class!(NSPanel);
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
        let panel = unsafe { Retained::from_retained(raw) }
            .expect("NSPanel.initWithContentRect:styleMask:backing:defer: failed");
        // SAFETY: `panel` is newly initialized and owned by `Retained<Self>`;
        // clearing `releasedWhenClosed` prevents double-release on `close()`.
        unsafe { panel.set_released_when_closed(false) };
        panel
    }

    /// Sets whether the panel floats above normal windows (`setFloatingPanel:`).
    #[inline]
    pub fn set_floating_panel(&self, floating: bool) {
        // SAFETY: `self` is a valid `NSPanel`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFloatingPanel: objc_bool(floating)];
        }
    }

    /// Sets whether the panel becomes key only when a view needs keyboard input.
    #[inline]
    pub fn set_becomes_key_only_if_needed(&self, only_if_needed: bool) {
        // SAFETY: `self` is a valid `NSPanel`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setBecomesKeyOnlyIfNeeded: objc_bool(only_if_needed)
            ];
        }
    }

    /// Sets whether the panel can receive events while a modal panel is active.
    #[inline]
    pub fn set_works_when_modal(&self, works: bool) {
        // SAFETY: `self` is a valid `NSPanel`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setWorksWhenModal: objc_bool(works)];
        }
    }
}
