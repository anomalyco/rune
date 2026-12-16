//! Objective-C wrappers for [`NSPrintInfo`] and [`NSPrintOperation`].

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::NSMutableDictionary;
use crate::macros::opt_ns_str;
use crate::retained::Retained;
use crate::runtime::{BOOL, CGFloat, NSSize, from_objc_bool, objc_bool};
use crate::{class, msg_send};

use super::enums::NSPaperOrientation;
use super::sys::{NSPrintInfo, NSPrintOperation, NSView};

impl NSPrintInfo {
    /// Returns the thread-shared `NSPrintInfo` (`+[NSPrintInfo sharedPrintInfo]`).
    #[inline]
    pub fn shared_print_info() -> Retained<Self> {
        let cls = class!(NSPrintInfo);
        // SAFETY: `+[NSPrintInfo sharedPrintInfo]` returns a non-null instance.
        let raw: *mut Self = unsafe { msg_send![cls, sharedPrintInfo] };
        // SAFETY: Retains the returned `NSPrintInfo`.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSPrintInfo sharedPrintInfo] returned NULL")
    }

    /// Returns a `+1` retained copy via `-[NSPrintInfo copy]`.
    #[inline]
    pub fn copy_info(&self) -> Retained<Self> {
        // SAFETY: `NSPrintInfo` conforms to `NSCopying`; `copy` returns `+1`.
        let raw: *mut Self = unsafe { msg_send![self.as_objc_ptr(), copy] };
        // SAFETY: `raw` is `+1` retained per the `copy` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSPrintInfo.copy returned NULL")
    }

    /// Sets the paper size in PostScript points (`setPaperSize:`).
    #[inline]
    pub fn set_paper_size(&self, size: NSSize) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPaperSize: size];
        }
    }

    /// Sets the page orientation (`setOrientation:`).
    #[inline]
    pub fn set_orientation(&self, orientation: NSPaperOrientation) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setOrientation: orientation];
        }
    }

    /// Sets the top margin in points.
    #[inline]
    pub fn set_top_margin(&self, margin: CGFloat) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTopMargin: margin];
        }
    }

    /// Sets the right margin in points.
    #[inline]
    pub fn set_right_margin(&self, margin: CGFloat) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRightMargin: margin];
        }
    }

    /// Sets the bottom margin in points.
    #[inline]
    pub fn set_bottom_margin(&self, margin: CGFloat) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setBottomMargin: margin];
        }
    }

    /// Sets the left margin in points.
    #[inline]
    pub fn set_left_margin(&self, margin: CGFloat) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setLeftMargin: margin];
        }
    }

    /// Sets whether content is centered horizontally on the page.
    #[inline]
    pub fn set_horizontally_centered(&self, centered: bool) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setHorizontallyCentered: objc_bool(centered)];
        }
    }

    /// Sets whether content is centered vertically on the page.
    #[inline]
    pub fn set_vertically_centered(&self, centered: bool) {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setVerticallyCentered: objc_bool(centered)];
        }
    }

    /// Returns the mutable print-settings dictionary (`dictionary`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn dictionary(&self) -> Retained<NSMutableDictionary> {
        // SAFETY: `self` is a valid `NSPrintInfo`.
        let raw: *mut NSMutableDictionary = unsafe { msg_send![self.as_objc_ptr(), dictionary] };
        // SAFETY: Retains the returned dictionary.
        unsafe { Retained::retain_raw(raw) }.expect("NSPrintInfo.dictionary returned NULL")
    }
}

impl NSPrintOperation {
    /// Creates a print operation for `view` configured with `print_info`.
    ///
    /// # Safety
    ///
    /// Must be called on the macOS main thread (AppKit requirement).
    #[inline]
    pub unsafe fn with_view_print_info(view: &NSView, print_info: &NSPrintInfo) -> Retained<Self> {
        let cls = class!(NSPrintOperation);
        // SAFETY: Both `view` and `print_info` are valid.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                printOperationWithView: view.as_ptr(),
                printInfo: print_info.as_ptr()
            ]
        };
        // SAFETY: Retains the returned print operation.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSPrintOperation printOperationWithView:printInfo:] returned NULL")
    }

    /// Sets (or clears when `None`) the print job title (`setJobTitle:`).
    #[inline]
    pub fn set_job_title(&self, title: Option<&NSString>) {
        // SAFETY: `self` is valid; `title` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setJobTitle: opt_ns_str(title)];
        }
    }

    /// Sets whether the system print dialog is displayed (`setShowsPrintPanel:`).
    #[inline]
    pub fn set_shows_print_panel(&self, shows: bool) {
        // SAFETY: `self` is a valid `NSPrintOperation`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setShowsPrintPanel: objc_bool(shows)];
        }
    }

    /// Sets whether the print progress panel is displayed (`setShowsProgressPanel:`).
    #[inline]
    pub fn set_shows_progress_panel(&self, shows: bool) {
        // SAFETY: `self` is a valid `NSPrintOperation`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setShowsProgressPanel: objc_bool(shows)];
        }
    }

    /// Executes the print operation synchronously, returning `true` if submitted.
    #[inline]
    pub fn run_operation(&self) -> bool {
        // SAFETY: `self` is a valid `NSPrintOperation`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), runOperation] };
        from_objc_bool(ok)
    }
}
