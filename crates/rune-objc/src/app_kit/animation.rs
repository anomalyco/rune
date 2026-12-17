//! Objective-C wrappers for [`NSTrackingArea`], [`NSAnimationContext`], and
//! [`NSTextInputContext`].

use core::ffi::c_double;
use core::ptr::{self, NonNull};

use crate::block::Block;
#[cfg(feature = "foundation")]
use crate::foundation::NSDictionary;
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSRect, from_objc_bool, objc_bool};
use crate::{class, msg_send};

use super::flags::NSTrackingAreaOptions;
use super::sys::{NSAnimationContext, NSEvent, NSTextInputContext, NSTrackingArea};
use super::types::NSAnimationContextCompletion;

impl NSTrackingArea {
    /// Creates an `NSTrackingArea` with no `userInfo` dictionary.
    ///
    /// # Safety
    ///
    /// `owner`, if `Some`, must stay alive (or the tracking area must be removed
    /// before `owner` is deallocated), as AppKit holds `owner` unretained.
    #[inline]
    pub unsafe fn with_rect(
        rect: NSRect,
        options: NSTrackingAreaOptions,
        owner: Option<&AnyObject>,
    ) -> Retained<Self> {
        let cls = class!(NSTrackingArea);
        // SAFETY: `alloc` + `initWithRect:options:owner:userInfo:` returns `+1`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithRect: rect,
                options: options,
                owner: opt_ptr(owner),
                userInfo: ptr::null::<AnyObject>()
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSTrackingArea.initWithRect:options:owner:userInfo: failed")
    }

    /// Creates an `NSTrackingArea` with an optional `userInfo` dictionary.
    ///
    /// # Safety
    ///
    /// Same lifetime contract on `owner` as [`Self::with_rect`]; `user_info`
    /// entries must be valid Objective-C objects.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_rect_user_info(
        rect: NSRect,
        options: NSTrackingAreaOptions,
        owner: Option<&AnyObject>,
        user_info: Option<&NSDictionary>,
    ) -> Retained<Self> {
        let cls = class!(NSTrackingArea);
        // SAFETY: `alloc` + `initWithRect:options:owner:userInfo:` returns `+1`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithRect: rect,
                options: options,
                owner: opt_ptr(owner),
                userInfo: opt_ptr(user_info)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSTrackingArea.initWithRect:options:owner:userInfo: failed")
    }
}

impl NSAnimationContext {
    /// Begins a new implicit animation grouping (`+[NSAnimationContext beginGrouping]`).
    #[inline]
    pub fn begin_grouping() {
        let cls = class!(NSAnimationContext);
        // SAFETY: Always safe to balance with `end_grouping`.
        unsafe {
            let (): () = msg_send![cls, beginGrouping];
        }
    }

    /// Ends the current animation grouping (`+[NSAnimationContext endGrouping]`).
    #[inline]
    pub fn end_grouping() {
        let cls = class!(NSAnimationContext);
        // SAFETY: Closes the innermost grouping opened by `begin_grouping`.
        unsafe {
            let (): () = msg_send![cls, endGrouping];
        }
    }

    /// Returns the current thread's active `NSAnimationContext`.
    #[inline]
    pub fn current_context() -> Retained<Self> {
        let cls = class!(NSAnimationContext);
        // SAFETY: `+[NSAnimationContext currentContext]` returns the thread-current context.
        let raw: *mut Self = unsafe { msg_send![cls, currentContext] };
        // SAFETY: Retains the returned context.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSAnimationContext currentContext] returned NULL")
    }

    /// Runs `changes` synchronously in a new animation group with an optional
    /// asynchronous completion block.
    ///
    /// # Safety
    ///
    /// If `completion_handler` is `Some`, AppKit copies and invokes it later
    /// when the group finishes; all captured state must be `'static` and safe
    /// to invoke on the main thread when the transaction completes.
    #[inline]
    pub unsafe fn run_animation_group(
        changes: &Block<dyn Fn(NonNull<Self>) + '_>,
        completion_handler: Option<&NSAnimationContextCompletion>,
    ) {
        let cls = class!(NSAnimationContext);
        // SAFETY: Forwarded from caller; `changes` executes synchronously.
        unsafe {
            let (): () = msg_send![
                cls,
                runAnimationGroup: changes.as_ptr(),
                completionHandler: opt_ptr(completion_handler)
            ];
        }
    }

    /// Returns the animation duration in seconds (`NSTimeInterval`).
    #[inline]
    pub fn duration(&self) -> c_double {
        // SAFETY: `self` is a valid `NSAnimationContext`.
        unsafe { msg_send![self.as_objc_ptr(), duration] }
    }

    /// Sets the animation duration in seconds (`NSTimeInterval`).
    #[inline]
    pub fn set_duration(&self, duration: c_double) {
        // SAFETY: `self` is a valid `NSAnimationContext`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDuration: duration];
        }
    }

    /// Sets whether implicit animations are enabled (`setAllowsImplicitAnimation:`).
    #[inline]
    pub fn set_allows_implicit_animation(&self, allows: bool) {
        // SAFETY: `self` is a valid `NSAnimationContext`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setAllowsImplicitAnimation: objc_bool(allows)];
        }
    }

    /// Sets (or clears when `None`) the group's completion handler block.
    ///
    /// # Safety
    ///
    /// AppKit copies `handler` and invokes it asynchronously when the grouping's
    /// animations finish; captured state must be `'static` and valid to access
    /// on the invoking thread.
    #[inline]
    pub unsafe fn set_completion_handler(&self, handler: Option<&NSAnimationContextCompletion>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCompletionHandler: opt_ptr(handler)];
        }
    }
}

impl NSTextInputContext {
    /// Returns the active text input context, if any (`currentInputContext`).
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn current_input_context() -> Option<Retained<Self>> {
        let cls = class!(NSTextInputContext);
        // SAFETY: `+[NSTextInputContext currentInputContext]` returns a nullable context.
        let raw: *mut Self = unsafe { msg_send![cls, currentInputContext] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Forwards `event` to the input system, returning `true` if handled.
    #[inline]
    pub fn handle_event(&self, event: &NSEvent) -> bool {
        // SAFETY: Both `self` and `event` are valid.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), handleEvent: event.as_ptr()] };
        from_objc_bool(ok)
    }

    /// Discards the current marked-text composition session (`discardMarkedText`).
    #[inline]
    pub fn discard_marked_text(&self) {
        // SAFETY: `self` is a valid `NSTextInputContext`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), discardMarkedText];
        }
    }

    /// Notifies the input method that glyph/caret positions changed.
    #[inline]
    pub fn invalidate_character_coordinates(&self) {
        // SAFETY: `self` is a valid `NSTextInputContext`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), invalidateCharacterCoordinates];
        }
    }
}
