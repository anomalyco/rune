//! Objective-C wrappers for [`CATransaction`], [`CAEDRMetadata`], and [`CADisplayLink`].

use core::ptr;

use crate::cf::{CFData, CFTimeInterval};
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, Class, NSInteger, Sel, from_objc_bool, objc_bool};
use crate::sel::lookup_class;
use crate::{class, msg_send, sel};

use super::sys::{CADisplayLink, CAEDRMetadata, CAFrameRateRange, CATransaction};

#[inline]
fn class_responds(cls: &'static Class, selector: Sel) -> bool {
    // SAFETY: `cls` is a loaded class; `respondsToSelector:` queries the metaclass.
    let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
    from_objc_bool(ok)
}

impl CATransaction {
    /// Begins a new implicit Core Animation transaction for the current thread.
    #[inline]
    pub fn begin() {
        let cls = class!(CATransaction);
        // SAFETY: `+[CATransaction begin]` takes no arguments.
        unsafe {
            let (): () = msg_send![cls, begin];
        }
    }

    /// Commits all changes made during the current transaction.
    #[inline]
    pub fn commit() {
        let cls = class!(CATransaction);
        // SAFETY: `+[CATransaction commit]` takes no arguments.
        unsafe {
            let (): () = msg_send![cls, commit];
        }
    }

    /// Flushes any extant implicit transaction.
    #[inline]
    pub fn flush() {
        let cls = class!(CATransaction);
        // SAFETY: `+[CATransaction flush]` takes no arguments.
        unsafe {
            let (): () = msg_send![cls, flush];
        }
    }

    /// Returns the animation duration of the current transaction.
    #[inline]
    pub fn animation_duration() -> CFTimeInterval {
        let cls = class!(CATransaction);
        // SAFETY: `+[CATransaction animationDuration]` returns `CFTimeInterval`.
        unsafe { msg_send![cls, animationDuration] }
    }

    /// Sets the animation duration of the current transaction.
    #[inline]
    pub fn set_animation_duration(duration: CFTimeInterval) {
        let cls = class!(CATransaction);
        // SAFETY: `+[CATransaction setAnimationDuration:]` takes `CFTimeInterval`.
        unsafe {
            let (): () = msg_send![cls, setAnimationDuration: duration];
        }
    }

    /// Returns whether implicit property actions are disabled in the current transaction.
    #[inline]
    pub fn disable_actions() -> bool {
        let cls = class!(CATransaction);
        // SAFETY: `+[CATransaction disableActions]` returns `BOOL`.
        let v: BOOL = unsafe { msg_send![cls, disableActions] };
        from_objc_bool(v)
    }

    /// Enables or disables implicit property actions in the current transaction.
    #[inline]
    pub fn set_disable_actions(flag: bool) {
        let cls = class!(CATransaction);
        // SAFETY: `+[CATransaction setDisableActions:]` takes `BOOL`.
        unsafe {
            let (): () = msg_send![cls, setDisableActions: objc_bool(flag)];
        }
    }
}

impl CAEDRMetadata {
    /// Returns `true` if `CAEDRMetadata` is present and reports `isAvailable`.
    #[inline]
    pub fn is_available() -> bool {
        let Some(cls) = lookup_class(c"CAEDRMetadata") else {
            return false;
        };
        if !class_responds(cls, sel!(isAvailable)) {
            return false;
        }
        // SAFETY: `CAEDRMetadata` responds to `+isAvailable`, returning `BOOL`.
        let v: BOOL = unsafe { msg_send![cls, isAvailable] };
        from_objc_bool(v)
    }

    /// Creates HDR10 metadata from min/max luminance (nits) and optical output scale.
    #[inline]
    pub fn hdr10_with_min_max(
        min_luminance: f32,
        max_luminance: f32,
        optical_output_scale: f32,
    ) -> Option<Retained<Self>> {
        let cls = lookup_class(c"CAEDRMetadata")?;
        if !class_responds(
            cls,
            sel!(HDR10MetadataWithMinLuminance:maxLuminance:opticalOutputScale:),
        ) {
            return None;
        }
        // SAFETY: Selector presence verified above; returns autoreleased `CAEDRMetadata *`.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                HDR10MetadataWithMinLuminance: min_luminance,
                maxLuminance: max_luminance,
                opticalOutputScale: optical_output_scale,
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Creates HDR10 metadata from optional SEI display-info and content-info blobs.
    #[inline]
    pub fn hdr10_with_display_info(
        display_info: Option<&CFData>,
        content_info: Option<&CFData>,
        optical_output_scale: f32,
    ) -> Option<Retained<Self>> {
        let cls = lookup_class(c"CAEDRMetadata")?;
        if !class_responds(
            cls,
            sel!(HDR10MetadataWithDisplayInfo:contentInfo:opticalOutputScale:),
        ) {
            return None;
        }
        // SAFETY: Selector presence verified above; `CFData` is toll-free bridged to `NSData`.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                HDR10MetadataWithDisplayInfo: opt_ptr(display_info),
                contentInfo: opt_ptr(content_info),
                opticalOutputScale: optical_output_scale,
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Creates standard HLG metadata.
    #[inline]
    pub fn hlg() -> Option<Retained<Self>> {
        let cls = lookup_class(c"CAEDRMetadata")?;
        if !class_responds(cls, sel!(HLGMetadata)) {
            return None;
        }
        // SAFETY: Selector presence verified above; returns autoreleased `CAEDRMetadata *`.
        let raw: *mut Self = unsafe { msg_send![cls, HLGMetadata] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Creates HLG metadata carrying ambient viewing environment SEI data (macOS 14+ / iOS 17+).
    #[inline]
    pub fn hlg_with_ambient_viewing_environment(data: &CFData) -> Option<Retained<Self>> {
        let cls = lookup_class(c"CAEDRMetadata")?;
        if !class_responds(cls, sel!(HLGMetadataWithAmbientViewingEnvironment:)) {
            return None;
        }
        // SAFETY: Selector presence verified above; `CFData` is toll-free bridged to `NSData`.
        let raw: *mut Self = unsafe {
            msg_send![cls, HLGMetadataWithAmbientViewingEnvironment: ptr::from_ref(data)]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl CADisplayLink {
    /// Creates a `CADisplayLink` targeting `target` with `selector`.
    ///
    /// # Safety
    ///
    /// `target` must be a valid non-null Objective-C object implementing `selector`
    /// with signature `void (*)(id, SEL, CADisplayLink *)`.
    #[inline]
    pub unsafe fn with_target_selector(
        target: *const AnyObject,
        selector: Sel,
    ) -> Option<Retained<Self>> {
        let cls = lookup_class(c"CADisplayLink")?;
        // SAFETY: Caller guarantees `target` implements `selector`.
        let raw: *mut Self =
            unsafe { msg_send![cls, displayLinkWithTarget: target, selector: selector] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Schedules this display link on `run_loop` in `mode`.
    ///
    /// # Safety
    ///
    /// `run_loop` must be a valid `NSRunLoop *` and `mode` a valid `NSRunLoopMode` (`NSString *`).
    #[inline]
    pub unsafe fn add_to_run_loop(&self, run_loop: *const AnyObject, mode: *const AnyObject) {
        // SAFETY: `self` is valid; caller guarantees `run_loop` and `mode`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addToRunLoop: run_loop, forMode: mode];
        }
    }

    /// Removes this display link from `run_loop` in `mode`.
    ///
    /// # Safety
    ///
    /// `run_loop` must be a valid `NSRunLoop *` and `mode` a valid `NSRunLoopMode` (`NSString *`).
    #[inline]
    pub unsafe fn remove_from_run_loop(&self, run_loop: *const AnyObject, mode: *const AnyObject) {
        // SAFETY: `self` is valid; caller guarantees `run_loop` and `mode`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeFromRunLoop: run_loop, forMode: mode];
        }
    }

    /// Invalidates the display link, removing it from all run loops and releasing its target.
    #[inline]
    pub fn invalidate(&self) {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), invalidate];
        }
    }

    /// Returns the timestamp of the last displayed frame.
    #[inline]
    pub fn timestamp(&self) -> CFTimeInterval {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe { msg_send![self.as_objc_ptr(), timestamp] }
    }

    /// Returns the duration between screen refreshes.
    #[inline]
    pub fn duration(&self) -> CFTimeInterval {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe { msg_send![self.as_objc_ptr(), duration] }
    }

    /// Returns the target timestamp for the next displayed frame.
    #[inline]
    pub fn target_timestamp(&self) -> CFTimeInterval {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe { msg_send![self.as_objc_ptr(), targetTimestamp] }
    }

    /// Returns whether callbacks are paused.
    #[inline]
    pub fn is_paused(&self) -> bool {
        // SAFETY: `self` is a valid `CADisplayLink`.
        let v: BOOL = unsafe { msg_send![self.as_objc_ptr(), isPaused] };
        from_objc_bool(v)
    }

    /// Pauses or resumes callbacks.
    #[inline]
    pub fn set_paused(&self, paused: bool) {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPaused: objc_bool(paused)];
        }
    }

    /// Sets the preferred frame-rate range (ProMotion).
    #[inline]
    pub fn set_preferred_frame_rate_range(&self, range: CAFrameRateRange) {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPreferredFrameRateRange: range];
        }
    }

    /// Returns the preferred frame-rate range.
    #[inline]
    pub fn preferred_frame_rate_range(&self) -> CAFrameRateRange {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe { msg_send![self.as_objc_ptr(), preferredFrameRateRange] }
    }

    /// Sets the legacy preferred frames per second (`0` for native rate).
    #[inline]
    pub fn set_preferred_frames_per_second(&self, fps: NSInteger) {
        // SAFETY: `self` is a valid `CADisplayLink`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPreferredFramesPerSecond: fps];
        }
    }
}
