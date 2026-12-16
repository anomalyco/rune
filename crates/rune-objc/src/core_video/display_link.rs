//! macOS-only [`CVDisplayLink`] wrapper.

use core::ffi::{c_double, c_void};
use core::ptr;

use crate::cf::{CFIndex, CFTypeID, CfRef};

use super::sys::{
    CVDisplayLink, CVDisplayLinkCreateWithActiveCGDisplays, CVDisplayLinkCreateWithCGDisplay,
    CVDisplayLinkCreateWithCGDisplays, CVDisplayLinkGetActualOutputVideoRefreshPeriod,
    CVDisplayLinkGetCurrentCGDisplay, CVDisplayLinkGetCurrentTime,
    CVDisplayLinkGetNominalOutputVideoRefreshPeriod, CVDisplayLinkGetOutputVideoLatency,
    CVDisplayLinkGetTypeID, CVDisplayLinkIsRunning, CVDisplayLinkOutputCallback,
    CVDisplayLinkSetCurrentCGDisplay, CVDisplayLinkSetOutputCallback, CVDisplayLinkStart,
    CVDisplayLinkStop, CVDisplayLinkTranslateTime,
};
use super::types::{CVReturn, CVTime, CVTimeStamp, kCVReturnError, kCVReturnSuccess};

impl CVDisplayLink {
    /// Returns the CoreFoundation runtime type ID for `CVDisplayLink`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CVDisplayLinkGetTypeID() }
    }

    /// Creates a display link capable of running with all active displays.
    #[inline]
    pub fn create_with_active_cg_displays() -> Result<CfRef<Self>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: `raw` is a valid out-pointer; returns `+1` on `kCVReturnSuccess`.
        let status = unsafe { CVDisplayLinkCreateWithActiveCGDisplays(&raw mut raw) };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Creates a display link bound to a single `CGDirectDisplayID`.
    #[inline]
    pub fn create_with_cg_display(display_id: u32) -> Result<CfRef<Self>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: `raw` is a valid out-pointer; returns `+1` on `kCVReturnSuccess`.
        let status = unsafe { CVDisplayLinkCreateWithCGDisplay(display_id, &raw mut raw) };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Creates a display link for a slice of `CGDirectDisplayID`s.
    #[inline]
    pub fn create_with_cg_displays(displays: &[u32]) -> Result<CfRef<Self>, CVReturn> {
        let Ok(count) = CFIndex::try_from(displays.len()) else {
            return Err(super::types::kCVReturnInvalidArgument);
        };
        let ptr = if displays.is_empty() {
            ptr::null()
        } else {
            displays.as_ptr()
        };
        let mut raw = ptr::null();
        // SAFETY: `ptr` is valid for `count` display IDs; `raw` is a valid out-pointer.
        let status = unsafe { CVDisplayLinkCreateWithCGDisplays(ptr, count, &raw mut raw) };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Sets the active `CGDirectDisplayID` for this display link.
    #[inline]
    pub fn set_current_cg_display(&self, display_id: u32) -> CVReturn {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkSetCurrentCGDisplay(ptr::from_ref(self), display_id) }
    }

    /// Returns the current `CGDirectDisplayID`.
    #[inline]
    pub fn current_cg_display(&self) -> u32 {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkGetCurrentCGDisplay(ptr::from_ref(self)) }
    }

    /// Registers (or clears when `None`) the output callback.
    ///
    /// # Safety
    ///
    /// - When `callback` is `Some`, CoreVideo invokes it asynchronously on a
    ///   dedicated high-priority background thread.
    /// - `user_info` must point to state that remains valid at a stable address
    ///   (`'static` or strictly outliving [`Self::stop`] and callback detachment)
    ///   and is thread-safe (`Send` + `Sync` as accessed from the callback).
    /// - Before freeing `user_info`, callers must stop the display link via
    ///   [`Self::stop`] and clear the callback with `(None, ptr::null_mut())`.
    #[inline]
    pub unsafe fn set_output_callback(
        &self,
        callback: CVDisplayLinkOutputCallback,
        user_info: *mut c_void,
    ) -> CVReturn {
        // SAFETY: `self` is valid; caller upholds callback lifetime and thread safety.
        unsafe { CVDisplayLinkSetOutputCallback(ptr::from_ref(self), callback, user_info) }
    }

    /// Starts the display link thread.
    #[inline]
    pub fn start(&self) -> CVReturn {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkStart(ptr::from_ref(self)) }
    }

    /// Stops the display link thread, waiting for any in-flight callback to finish.
    #[inline]
    pub fn stop(&self) -> CVReturn {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkStop(ptr::from_ref(self)) }
    }

    /// Returns `true` if the display link is currently running.
    #[inline]
    pub fn is_running(&self) -> bool {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkIsRunning(ptr::from_ref(self)) != 0 }
    }

    /// Returns the nominal refresh period as a rational [`CVTime`].
    #[inline]
    pub fn nominal_output_video_refresh_period(&self) -> CVTime {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkGetNominalOutputVideoRefreshPeriod(ptr::from_ref(self)) }
    }

    /// Returns the output video latency as a rational [`CVTime`].
    #[inline]
    pub fn output_video_latency(&self) -> CVTime {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkGetOutputVideoLatency(ptr::from_ref(self)) }
    }

    /// Returns the actual measured refresh period in seconds.
    #[inline]
    pub fn actual_output_video_refresh_period(&self) -> c_double {
        // SAFETY: `self` is a valid `CVDisplayLink`.
        unsafe { CVDisplayLinkGetActualOutputVideoRefreshPeriod(ptr::from_ref(self)) }
    }

    /// Reads the current display-link timestamp into a [`CVTimeStamp`].
    #[inline]
    pub fn current_time(&self) -> Result<CVTimeStamp, CVReturn> {
        let mut out = CVTimeStamp::default();
        // SAFETY: `self` is valid and `out` is a writable `CVTimeStamp`.
        let status = unsafe { CVDisplayLinkGetCurrentTime(ptr::from_ref(self), &raw mut out) };
        if status == kCVReturnSuccess {
            Ok(out)
        } else {
            Err(status)
        }
    }

    /// Translates `in_time` between time bases according to `out_time.flags`.
    #[inline]
    pub fn translate_time(&self, in_time: &CVTimeStamp, out_time: &mut CVTimeStamp) -> CVReturn {
        // SAFETY: `self` is valid; `in_time` and `out_time` are valid pointers.
        unsafe {
            CVDisplayLinkTranslateTime(
                ptr::from_ref(self),
                ptr::from_ref(in_time),
                ptr::from_mut(out_time),
            )
        }
    }
}
