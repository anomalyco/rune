//! Objective-C wrappers for [`NSControl`], [`NSButton`], [`NSPopUpButton`],
//! [`NSStackView`], [`NSScroller`], [`NSTextField`], [`NSText`], [`NSTextView`],
//! and [`NSImageView`].

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSEdgeInsets};
use crate::macros::{opt_ptr, responds_to};
use crate::retained::Retained;
use crate::runtime::{AnyObject, CGFloat, NSInteger, NSRect, Sel, objc_bool};
use crate::{class, msg_send, sel};

use super::enums::{
    NSCellImagePosition, NSImageScaling, NSLayoutAttribute, NSScrollerStyle,
    NSUserInterfaceLayoutOrientation,
};
use super::flags::NSEventMask;
use super::sys::{
    NSButton, NSControl, NSFont, NSImage, NSImageView, NSPopUpButton, NSScroller, NSStackView,
    NSText, NSTextField, NSTextStorage, NSTextView,
};
use super::types::NSControlStateValue;

impl NSControl {
    /// Sets the control's action target (`setTarget:`).
    ///
    /// # Safety
    ///
    /// `target` is held weakly and must respond to any configured `action`
    /// selector with matching ABI.
    #[inline]
    pub unsafe fn set_target(&self, target: Option<&AnyObject>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTarget: opt_ptr(target)];
        }
    }

    /// Sets the control's action selector (`setAction:`).
    ///
    /// # Safety
    ///
    /// `action`, if `Some`, must match the ABI of the target's method.
    #[inline]
    pub unsafe fn set_action(&self, action: Option<Sel>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAction: action];
        }
    }

    /// Sets (or clears when `None`) the control's font.
    #[inline]
    pub fn set_font(&self, font: Option<&NSFont>) {
        // SAFETY: `self` is valid; `font` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFont: opt_ptr(font)];
        }
    }

    /// Sets whether the control is enabled.
    #[inline]
    pub fn set_enabled(&self, enabled: bool) {
        // SAFETY: `self` is a valid `NSControl`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setEnabled: objc_bool(enabled)];
        }
    }

    /// Resizes the control to fit its content (`sizeToFit`).
    #[inline]
    pub fn size_to_fit(&self) {
        // SAFETY: `self` is a valid `NSControl`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), sizeToFit];
        }
    }

    /// Configures which events trigger the control's action (`sendActionOn:`).
    #[inline]
    pub fn send_action_on(&self, mask: NSEventMask) -> NSInteger {
        // SAFETY: `self` is a valid `NSControl`.
        unsafe { msg_send![self.as_objc_ptr(), sendActionOn: mask] }
    }
}

impl NSButton {
    /// Creates a standard checkbox button (`+[NSButton checkboxWithTitle:target:action:]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement). If
    /// `target` and `action` are provided, `target` is held weakly and must
    /// respond to `action` with matching ABI (`void (id)`).
    #[inline]
    pub unsafe fn checkbox_with_title(
        title: &NSString,
        target: Option<&AnyObject>,
        action: Option<Sel>,
    ) -> Retained<Self> {
        let cls = class!(NSButton);
        // SAFETY: Forwarded from caller; returns a non-null autoreleased button.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                checkboxWithTitle: title.as_objc_ptr(),
                target: opt_ptr(target),
                action: action
            ]
        };
        // SAFETY: Retains the returned button.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSButton checkboxWithTitle:target:action:] returned NULL")
    }

    /// Sets the button's title string.
    #[inline]
    pub fn set_title(&self, title: &NSString) {
        // SAFETY: Both `self` and `title` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTitle: title.as_objc_ptr()];
        }
    }

    /// Returns the button's state (`NSControlStateValueOff` / `On`).
    #[inline]
    pub fn state(&self) -> NSControlStateValue {
        // SAFETY: `self` is a valid `NSButton`.
        unsafe { msg_send![self.as_objc_ptr(), state] }
    }

    /// Sets the button's state (`NSControlStateValueOff` / `On`).
    #[inline]
    pub fn set_state(&self, state: NSControlStateValue) {
        // SAFETY: `self` is a valid `NSButton`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setState: state];
        }
    }

    /// Sets (or clears when `None`) the button's image.
    #[inline]
    pub fn set_image(&self, image: Option<&NSImage>) {
        // SAFETY: `self` is valid; `image` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setImage: opt_ptr(image)];
        }
    }

    /// Sets the image placement relative to the title (`setImagePosition:`).
    #[inline]
    pub fn set_image_position(&self, position: NSCellImagePosition) {
        // SAFETY: `self` is a valid `NSButton`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setImagePosition: position];
        }
    }

    /// Sets the image scaling mode (`setImageScaling:`).
    #[inline]
    pub fn set_image_scaling(&self, scaling: NSImageScaling) {
        // SAFETY: `self` is a valid `NSButton`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setImageScaling: scaling];
        }
    }

    /// Sets the button's key equivalent string (e.g. `"\r"` or `"\u{1b}"`).
    #[inline]
    pub fn set_key_equivalent(&self, key: &NSString) {
        // SAFETY: Both `self` and `key` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setKeyEquivalent: key.as_objc_ptr()];
        }
    }

    /// Marks the button as performing a destructive action (macOS 11+).
    ///
    /// Returns `true` if the selector is supported on the running macOS version.
    #[inline]
    pub fn set_has_destructive_action(&self, destructive: bool) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSButton`.
        if !unsafe { responds_to(obj, sel!(setHasDestructiveAction:)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `setHasDestructiveAction:`.
        unsafe {
            let (): () = msg_send![obj, setHasDestructiveAction: objc_bool(destructive)];
        }
        true
    }
}

impl NSPopUpButton {
    /// Creates an `NSPopUpButton` with `frame` (`initWithFrame:pullsDown:`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn with_frame(frame: NSRect, pulls_down: bool) -> Retained<Self> {
        let cls = class!(NSPopUpButton);
        // SAFETY: `alloc` + `initWithFrame:pullsDown:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithFrame: frame, pullsDown: objc_bool(pulls_down)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSPopUpButton.initWithFrame:pullsDown: failed")
    }

    /// Appends an item titled `title` (`addItemWithTitle:`).
    #[inline]
    pub fn add_item_with_title(&self, title: &NSString) {
        // SAFETY: Both `self` and `title` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addItemWithTitle: title.as_objc_ptr()];
        }
    }

    /// Selects the item at `index` (`selectItemAtIndex:`).
    ///
    /// # Safety
    ///
    /// `index` must be in bounds for the pop-up button's item list (or `-1` to clear).
    #[inline]
    pub unsafe fn select_item_at_index(&self, index: NSInteger) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), selectItemAtIndex: index];
        }
    }

    /// Returns the index of the currently selected item, or `-1` if none.
    #[inline]
    pub fn index_of_selected_item(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSPopUpButton`.
        unsafe { msg_send![self.as_objc_ptr(), indexOfSelectedItem] }
    }
}

impl NSStackView {
    /// Creates a stack view containing `views` (`NSArray<NSView>`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement). Every
    /// element of `views` must be a valid `NSView`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_views(views: &NSArray) -> Retained<Self> {
        let cls = class!(NSStackView);
        // SAFETY: Forwarded from caller; returns a non-null autoreleased stack view.
        let raw: *mut Self = unsafe { msg_send![cls, stackViewWithViews: views.as_ptr()] };
        // SAFETY: Retains the returned stack view.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSStackView stackViewWithViews:] returned NULL")
    }

    /// Sets the stack layout orientation (`setOrientation:`).
    #[inline]
    pub fn set_orientation(&self, orientation: NSUserInterfaceLayoutOrientation) {
        // SAFETY: `self` is a valid `NSStackView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setOrientation: orientation];
        }
    }

    /// Sets the cross-axis alignment (`setAlignment:`).
    #[inline]
    pub fn set_alignment(&self, alignment: NSLayoutAttribute) {
        // SAFETY: `self` is a valid `NSStackView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAlignment: alignment];
        }
    }

    /// Sets the inter-item spacing in points (`setSpacing:`).
    #[inline]
    pub fn set_spacing(&self, spacing: CGFloat) {
        // SAFETY: `self` is a valid `NSStackView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSpacing: spacing];
        }
    }

    /// Sets the stack view's outer edge insets (`setEdgeInsets:`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_edge_insets(&self, insets: NSEdgeInsets) {
        // SAFETY: `self` is a valid `NSStackView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setEdgeInsets: insets];
        }
    }
}

impl NSScroller {
    /// Returns the system's preferred scroll-bar style (`+[NSScroller preferredScrollerStyle]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn preferred_scroller_style() -> NSScrollerStyle {
        let cls = class!(NSScroller);
        // SAFETY: Standard `NSScroller` class getter.
        unsafe { msg_send![cls, preferredScrollerStyle] }
    }
}

impl NSTextField {
    /// Creates a non-editable label text field (`+[NSTextField labelWithString:]`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn label_with_string(string: &NSString) -> Retained<Self> {
        let cls = class!(NSTextField);
        // SAFETY: `string` is a valid `NSString`.
        let raw: *mut Self = unsafe { msg_send![cls, labelWithString: string.as_objc_ptr()] };
        // SAFETY: Retains the returned label.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSTextField labelWithString:] returned NULL")
    }
}

impl NSText {
    /// Resizes the text view to fit its contents (`sizeToFit`).
    #[inline]
    pub fn size_to_fit(&self) {
        // SAFETY: `self` is a valid `NSText`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), sizeToFit];
        }
    }
}

impl NSTextView {
    /// Creates an `NSTextView` with `frame` (`initWithFrame:`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn with_frame(frame: NSRect) -> Retained<Self> {
        let cls = class!(NSTextView);
        // SAFETY: `alloc` + `initWithFrame:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithFrame: frame]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSTextView.initWithFrame: failed")
    }

    /// Returns the text view's backing `NSTextStorage`, if present.
    #[inline]
    pub fn text_storage(&self) -> Option<Retained<NSTextStorage>> {
        // SAFETY: `self` is a valid `NSTextView`.
        let raw: *mut NSTextStorage = unsafe { msg_send![self.as_objc_ptr(), textStorage] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl NSImageView {
    /// Creates an `NSImageView` with `frame` (`initWithFrame:`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn with_frame(frame: NSRect) -> Retained<Self> {
        let cls = class!(NSImageView);
        // SAFETY: `alloc` + `initWithFrame:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithFrame: frame]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSImageView.initWithFrame: failed")
    }

    /// Sets (or clears when `None`) the displayed image.
    #[inline]
    pub fn set_image(&self, image: Option<&NSImage>) {
        // SAFETY: `self` is valid; `image` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setImage: opt_ptr(image)];
        }
    }

    /// Sets the image scaling mode (`setImageScaling:`).
    #[inline]
    pub fn set_image_scaling(&self, scaling: NSImageScaling) {
        // SAFETY: `self` is a valid `NSImageView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setImageScaling: scaling];
        }
    }
}
