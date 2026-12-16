//! Objective-C wrapper for [`NSCursor`].

use core::ptr;

use crate::macros::responds_to;
use crate::retained::Retained;
use crate::runtime::{AnyObject, NSPoint, Sel};
use crate::{class, msg_send, sel};

use super::enums::NSCursorFrameResizePosition;
use super::flags::NSCursorFrameResizeDirections;
use super::sys::{NSCursor, NSImage};

#[inline]
fn class_cursor(selector: Sel) -> Option<Retained<NSCursor>> {
    let cls = class!(NSCursor);
    let cls_obj = ptr::from_ref(cls).cast_mut().cast::<AnyObject>();
    // SAFETY: `NSCursor` is a loaded AppKit class.
    if !unsafe { responds_to(cls_obj, selector) } {
        return None;
    }
    // SAFETY: Verified above that `NSCursor` responds to `selector` returning `NSCursor *`.
    let raw: *mut NSCursor = unsafe { crate::runtime::__send_msg(cls, selector, ()) };
    // SAFETY: Retains the returned cursor if non-null.
    unsafe { Retained::retain_raw(raw) }
}

macro_rules! cursor_getter {
    ($fn_name:ident, $sel_name:ident) => {
        /// Returns AppKit's standard cursor for this selector.
        #[inline]
        pub fn $fn_name() -> Retained<Self> {
            let cls = class!(NSCursor);
            // SAFETY: Standard `NSCursor` class getter returning a non-null singleton cursor.
            let raw: *mut Self = unsafe { msg_send![cls, $sel_name] };
            // SAFETY: Retains the returned cursor.
            unsafe { Retained::retain_raw(raw) }.expect(concat!(
                "+[NSCursor ",
                stringify!($sel_name),
                "] returned NULL"
            ))
        }
    };
}

impl NSCursor {
    cursor_getter!(arrow_cursor, arrowCursor);
    cursor_getter!(i_beam_cursor, IBeamCursor);
    cursor_getter!(pointing_hand_cursor, pointingHandCursor);
    cursor_getter!(closed_hand_cursor, closedHandCursor);
    cursor_getter!(open_hand_cursor, openHandCursor);
    cursor_getter!(crosshair_cursor, crosshairCursor);
    cursor_getter!(operation_not_allowed_cursor, operationNotAllowedCursor);
    cursor_getter!(drag_link_cursor, dragLinkCursor);
    cursor_getter!(drag_copy_cursor, dragCopyCursor);
    cursor_getter!(contextual_menu_cursor, contextualMenuCursor);
    cursor_getter!(
        i_beam_cursor_for_vertical_layout,
        IBeamCursorForVerticalLayout
    );
    cursor_getter!(resize_left_cursor, resizeLeftCursor);
    cursor_getter!(resize_right_cursor, resizeRightCursor);
    cursor_getter!(resize_left_right_cursor, resizeLeftRightCursor);
    cursor_getter!(resize_up_cursor, resizeUpCursor);
    cursor_getter!(resize_down_cursor, resizeDownCursor);
    cursor_getter!(resize_up_down_cursor, resizeUpDownCursor);
    cursor_getter!(current_cursor, currentCursor);

    /// Returns `columnResizeCursor` (macOS 15+; `None` on earlier macOS).
    #[inline]
    pub fn column_resize_cursor() -> Option<Retained<Self>> {
        class_cursor(sel!(columnResizeCursor))
    }

    /// Returns `rowResizeCursor` (macOS 15+; `None` on earlier macOS).
    #[inline]
    pub fn row_resize_cursor() -> Option<Retained<Self>> {
        class_cursor(sel!(rowResizeCursor))
    }

    /// Returns `zoomInCursor` (macOS 15+; `None` on earlier macOS).
    #[inline]
    pub fn zoom_in_cursor() -> Option<Retained<Self>> {
        class_cursor(sel!(zoomInCursor))
    }

    /// Returns `zoomOutCursor` (macOS 15+; `None` on earlier macOS).
    #[inline]
    pub fn zoom_out_cursor() -> Option<Retained<Self>> {
        class_cursor(sel!(zoomOutCursor))
    }

    /// Returns `frameResizeCursorFromPosition:inDirections:` (macOS 15+; `None` on earlier macOS).
    #[inline]
    pub fn frame_resize_cursor(
        position: NSCursorFrameResizePosition,
        directions: NSCursorFrameResizeDirections,
    ) -> Option<Retained<Self>> {
        let cls = class!(NSCursor);
        let cls_obj = ptr::from_ref(cls).cast_mut().cast::<AnyObject>();
        // SAFETY: `NSCursor` is a loaded AppKit class.
        if !unsafe { responds_to(cls_obj, sel!(frameResizeCursorFromPosition:inDirections:)) } {
            return None;
        }
        // SAFETY: Verified above that `NSCursor` implements the selector.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                frameResizeCursorFromPosition: position,
                inDirections: directions
            ]
        };
        // SAFETY: Retains the returned cursor if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Creates a custom cursor with `image` and `hot_spot` (`initWithImage:hotSpot:`).
    #[inline]
    pub fn with_image_hot_spot(image: &NSImage, hot_spot: NSPoint) -> Retained<Self> {
        let cls = class!(NSCursor);
        // SAFETY: `alloc` + `initWithImage:hotSpot:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithImage: image.as_ptr(), hotSpot: hot_spot]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSCursor.initWithImage:hotSpot: failed")
    }

    /// Makes this cursor the current cursor (`set`).
    #[inline]
    pub fn set(&self) {
        // SAFETY: `self` is a valid `NSCursor`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), set];
        }
    }

    /// Hides the cursor (`+[NSCursor hide]`).
    #[inline]
    pub fn hide() {
        let cls = class!(NSCursor);
        // SAFETY: Standard `NSCursor` class method.
        unsafe {
            let (): () = msg_send![cls, hide];
        }
    }

    /// Unhides the cursor (`+[NSCursor unhide]`).
    #[inline]
    pub fn unhide() {
        let cls = class!(NSCursor);
        // SAFETY: Standard `NSCursor` class method.
        unsafe {
            let (): () = msg_send![cls, unhide];
        }
    }
}
