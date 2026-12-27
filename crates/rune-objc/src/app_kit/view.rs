//! Objective-C wrappers for [`NSResponder`] and [`NSView`].

#[cfg(feature = "foundation")]
use core::ptr;

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::NSArray;
use crate::macros::{opt_ns_str, opt_ptr};
#[cfg(feature = "quartz-core")]
use crate::quartz_core::CALayer;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSPoint, NSRect, NSSize, from_objc_bool, objc_bool};
use crate::{class, msg_send};

use super::flags::NSAutoresizingMaskOptions;
#[cfg(feature = "foundation")]
use super::sys::{NSDraggingSession, NSEvent};
use super::sys::{NSResponder, NSTextInputContext, NSTrackingArea, NSView, NSWindow};

impl NSResponder {
    /// Returns the next responder in the responder chain, if any.
    #[inline]
    pub fn next_responder(&self) -> Option<Retained<Self>> {
        // SAFETY: `self` is a valid `NSResponder`.
        let raw: *mut Self = unsafe { msg_send![self.as_objc_ptr(), nextResponder] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns `true` if the receiver accepts first-responder status.
    #[inline]
    pub fn accepts_first_responder(&self) -> bool {
        // SAFETY: `self` is a valid `NSResponder`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), acceptsFirstResponder] };
        from_objc_bool(ok)
    }
}

impl NSView {
    /// Creates an `NSView` with frame `frame` (`initWithFrame:`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn with_frame(frame: NSRect) -> Retained<Self> {
        let cls = class!(NSView);
        // SAFETY: `alloc` + `initWithFrame:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithFrame: frame]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSView.initWithFrame: failed")
    }

    /// Returns the view's frame rectangle in its superview's coordinate system.
    #[inline]
    pub fn frame(&self) -> NSRect {
        // SAFETY: `self` is a valid `NSView`.
        unsafe { msg_send![self.as_objc_ptr(), frame] }
    }

    /// Sets the view's frame rectangle (`setFrame:`).
    #[inline]
    pub fn set_frame(&self, frame: NSRect) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFrame: frame];
        }
    }

    /// Sets the view's frame size (`setFrameSize:`).
    #[inline]
    pub fn set_frame_size(&self, size: NSSize) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFrameSize: size];
        }
    }

    /// Sets the view's frame origin (`setFrameOrigin:`).
    #[inline]
    pub fn set_frame_origin(&self, origin: NSPoint) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFrameOrigin: origin];
        }
    }

    /// Returns the view's bounds rectangle in its own coordinate system.
    #[inline]
    pub fn bounds(&self) -> NSRect {
        // SAFETY: `self` is a valid `NSView`.
        unsafe { msg_send![self.as_objc_ptr(), bounds] }
    }

    /// Sets the view's bounds rectangle (`setBounds:`).
    #[inline]
    pub fn set_bounds(&self, bounds: NSRect) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBounds: bounds];
        }
    }

    /// Returns `true` if the view uses a flipped (top-left origin) coordinate system.
    #[inline]
    pub fn is_flipped(&self) -> bool {
        // SAFETY: `self` is a valid `NSView`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isFlipped] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the view is hidden (`isHidden`).
    #[inline]
    pub fn is_hidden(&self) -> bool {
        // SAFETY: `self` is a valid `NSView`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isHidden] };
        from_objc_bool(ok)
    }

    /// Sets whether the view is hidden (`setHidden:`).
    #[inline]
    pub fn set_hidden(&self, hidden: bool) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHidden: objc_bool(hidden)];
        }
    }

    /// Returns `true` if the view is layer-backed (`wantsLayer`).
    #[inline]
    pub fn wants_layer(&self) -> bool {
        // SAFETY: `self` is a valid `NSView`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), wantsLayer] };
        from_objc_bool(ok)
    }

    /// Sets whether the view is layer-backed (`setWantsLayer:`).
    #[inline]
    pub fn set_wants_layer(&self, wants_layer: bool) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setWantsLayer: objc_bool(wants_layer)];
        }
    }

    /// Returns the view's backing `CALayer`, if any.
    #[cfg(feature = "quartz-core")]
    #[inline]
    pub fn layer(&self) -> Option<Retained<CALayer>> {
        // SAFETY: `self` is a valid `NSView`.
        let raw: *mut CALayer = unsafe { msg_send![self.as_objc_ptr(), layer] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets the view's hosting `CALayer` (`setLayer:`).
    #[cfg(feature = "quartz-core")]
    #[inline]
    pub fn set_layer(&self, layer: Option<&CALayer>) {
        // SAFETY: `self` is valid; `layer` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLayer: opt_ptr(layer)];
        }
    }

    /// Returns the window hosting this view, if attached.
    #[inline]
    pub fn window(&self) -> Option<Retained<NSWindow>> {
        // SAFETY: `self` is a valid `NSView`.
        let raw: *mut NSWindow = unsafe { msg_send![self.as_objc_ptr(), window] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the view's superview, if attached.
    #[inline]
    pub fn superview(&self) -> Option<Retained<Self>> {
        // SAFETY: `self` is a valid `NSView`.
        let raw: *mut Self = unsafe { msg_send![self.as_objc_ptr(), superview] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the view's subviews (`NSArray<NSView>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn subviews(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSView`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), subviews] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSView.subviews returned NULL")
    }

    /// Returns `true` if `candidate` is `self` or an ancestor of `self`.
    fn would_create_cycle(&self, candidate: &Self) -> bool {
        let target = candidate.as_ptr();
        if self.as_ptr() == target {
            return true;
        }
        let mut cur = self.superview();
        while let Some(parent) = cur {
            if parent.as_ptr() == target {
                return true;
            }
            cur = parent.superview();
        }
        false
    }

    /// Appends `subview` to the receiver's subview list (`addSubview:`).
    ///
    /// No-op if `subview` is `self` or an ancestor of `self`, avoiding
    /// AppKit's `NSInvalidArgumentException` on view-hierarchy cycles.
    #[inline]
    pub fn add_subview(&self, subview: &Self) {
        if self.would_create_cycle(subview) {
            return;
        }
        // SAFETY: Both `self` and `subview` are valid `NSView`s and form no cycle.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addSubview: subview.as_ptr()];
        }
    }

    /// Detaches the view from its superview (`removeFromSuperview`).
    #[inline]
    pub fn remove_from_superview(&self) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeFromSuperview];
        }
    }

    /// Sets the view's autoresizing mask (`setAutoresizingMask:`).
    #[inline]
    pub fn set_autoresizing_mask(&self, mask: NSAutoresizingMaskOptions) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAutoresizingMask: mask];
        }
    }

    /// Marks the entire view as needing redisplay (`setNeedsDisplay:`).
    #[inline]
    pub fn set_needs_display(&self, needs_display: bool) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setNeedsDisplay: objc_bool(needs_display)];
        }
    }

    /// Sets whether the view posts `NSViewFrameDidChangeNotification`.
    #[inline]
    pub fn set_posts_frame_changed_notifications(&self, posts: bool) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setPostsFrameChangedNotifications: objc_bool(posts)
            ];
        }
    }

    /// Adds a tracking area to the view (`addTrackingArea:`).
    #[inline]
    pub fn add_tracking_area(&self, area: &NSTrackingArea) {
        // SAFETY: Both `self` and `area` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addTrackingArea: area.as_ptr()];
        }
    }

    /// Removes a tracking area from the view (`removeTrackingArea:`).
    #[inline]
    pub fn remove_tracking_area(&self, area: &NSTrackingArea) {
        // SAFETY: Both `self` and `area` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeTrackingArea: area.as_ptr()];
        }
    }

    /// Converts `point` from `from_view` (or window coordinates when `None`).
    #[inline]
    pub fn convert_point_from_view(&self, point: NSPoint, from_view: Option<&Self>) -> NSPoint {
        // SAFETY: `self` is valid; `from_view` is null or valid.
        unsafe { msg_send![self.as_objc_ptr(), convertPoint: point, fromView: opt_ptr(from_view)] }
    }

    /// Converts `point` to `to_view` (or window coordinates when `None`).
    #[inline]
    pub fn convert_point_to_view(&self, point: NSPoint, to_view: Option<&Self>) -> NSPoint {
        // SAFETY: `self` is valid; `to_view` is null or valid.
        unsafe { msg_send![self.as_objc_ptr(), convertPoint: point, toView: opt_ptr(to_view)] }
    }

    /// Converts `rect` from `from_view` (or window coordinates when `None`).
    #[inline]
    pub fn convert_rect_from_view(&self, rect: NSRect, from_view: Option<&Self>) -> NSRect {
        // SAFETY: `self` is valid; `from_view` is null or valid.
        unsafe { msg_send![self.as_objc_ptr(), convertRect: rect, fromView: opt_ptr(from_view)] }
    }

    /// Converts `rect` to `to_view` (or window coordinates when `None`).
    #[inline]
    pub fn convert_rect_to_view(&self, rect: NSRect, to_view: Option<&Self>) -> NSRect {
        // SAFETY: `self` is valid; `to_view` is null or valid.
        unsafe { msg_send![self.as_objc_ptr(), convertRect: rect, toView: opt_ptr(to_view)] }
    }

    /// Returns the Auto Layout fitting size (`fittingSize`).
    #[inline]
    pub fn fitting_size(&self) -> NSSize {
        // SAFETY: `self` is a valid `NSView`.
        unsafe { msg_send![self.as_objc_ptr(), fittingSize] }
    }

    /// Returns the view's tooltip string, if set.
    #[inline]
    pub fn tool_tip(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSView`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), toolTip] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Sets (or clears when `None`) the view's tooltip string.
    #[inline]
    pub fn set_tool_tip(&self, tip: Option<&NSString>) {
        // SAFETY: `self` is valid; `tip` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setToolTip: opt_ns_str(tip)];
        }
    }

    /// Sets (or clears when `None`) the accessibility identifier (`setAccessibilityIdentifier:`).
    #[inline]
    pub fn set_accessibility_identifier(&self, identifier: Option<&NSString>) {
        // SAFETY: `self` is valid; `identifier` is null or valid.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setAccessibilityIdentifier: opt_ns_str(identifier)];
        }
    }

    /// Sets (or clears when `None`) the accessibility label (`setAccessibilityLabel:`).
    #[inline]
    pub fn set_accessibility_label(&self, label: Option<&NSString>) {
        // SAFETY: `self` is valid; `label` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setAccessibilityLabel: opt_ns_str(label)];
        }
    }

    /// Returns the view's `NSTextInputContext`, if it conforms to `NSTextInputClient`.
    #[inline]
    pub fn input_context(&self) -> Option<Retained<NSTextInputContext>> {
        // SAFETY: `self` is a valid `NSView`.
        let raw: *mut NSTextInputContext = unsafe { msg_send![self.as_objc_ptr(), inputContext] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Registers `types` (`NSArray<NSPasteboardType>`) as accepted drag types.
    ///
    /// # Safety
    ///
    /// Every element of `types` must be a valid `NSString` (`NSPasteboardType`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn register_for_dragged_types(&self, types: &NSArray) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), registerForDraggedTypes: types.as_ptr()];
        }
    }

    /// Unregisters all drag types on this view (`unregisterDraggedTypes`).
    #[inline]
    pub fn unregister_dragged_types(&self) {
        // SAFETY: `self` is a valid `NSView`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), unregisterDraggedTypes];
        }
    }

    /// Returns the view's currently registered drag types (`NSArray<NSPasteboardType>`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn registered_dragged_types(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSView`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), registeredDraggedTypes] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSView.registeredDraggedTypes returned NULL")
    }

    /// Starts a dragging session (`beginDraggingSessionWithItems:event:source:`).
    ///
    /// # Safety
    ///
    /// Every element of `items` must be an `NSDraggingItem`, and `source` must
    /// conform to `NSDraggingSource` with ABI-matching callbacks.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn begin_dragging_session(
        &self,
        items: &NSArray,
        event: &NSEvent,
        source: &AnyObject,
    ) -> Retained<NSDraggingSession> {
        // SAFETY: Forwarded from caller.
        let raw: *mut NSDraggingSession = unsafe {
            msg_send![
                self.as_objc_ptr(),
                beginDraggingSessionWithItems: items.as_ptr(),
                event: event.as_ptr(),
                source: ptr::from_ref(source)
            ]
        };
        // SAFETY: Retains the returned dragging session.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSView.beginDraggingSessionWithItems:event:source: returned NULL")
    }
}
