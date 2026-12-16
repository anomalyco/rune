//! Objective-C wrappers for [`NSItemProvider`], [`NSProgress`], and
//! [`NSUserActivity`].

use core::ffi::c_double;

use crate::cf::NSString;
use crate::macros::{opt_ns_str, opt_ptr};
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, from_objc_bool};
use crate::{class, msg_send};

use super::sys::{NSArray, NSDictionary, NSItemProvider, NSProgress, NSURL, NSUserActivity};
use super::types::{
    NSItemProviderDataCompletion, NSItemProviderDataLoadHandler, NSItemProviderFileLoadHandler,
    NSItemProviderFileOptions, NSItemProviderLoadFileCompletion,
    NSItemProviderRepresentationVisibility,
};

impl NSItemProvider {
    /// Creates an item provider referencing the contents of `file_url`
    /// (`initWithContentsOfURL:`).
    #[inline]
    pub fn with_contents_of_url(file_url: Option<&NSURL>) -> Option<Retained<Self>> {
        let cls = class!(NSItemProvider);
        // SAFETY: `alloc` + `initWithContentsOfURL:` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithContentsOfURL: opt_ptr(file_url)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns the suggested filename for the item, if set.
    #[inline]
    pub fn suggested_name(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSItemProvider`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), suggestedName] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Sets (or clears when `None`) the suggested filename.
    #[inline]
    pub fn set_suggested_name(&self, name: Option<&NSString>) {
        // SAFETY: `self` is valid; `name` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setSuggestedName: opt_ns_str(name)];
        }
    }

    /// Returns the array of registered UTI type identifier strings (`NSArray<NSString>`).
    #[inline]
    pub fn registered_type_identifiers(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSItemProvider`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), registeredTypeIdentifiers] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSItemProvider.registeredTypeIdentifiers returned NULL")
    }

    /// Returns `true` if the provider offers a representation conforming to `type_identifier`.
    #[inline]
    pub fn has_item_conforming_to_type_identifier(&self, type_identifier: &NSString) -> bool {
        // SAFETY: `self` and `type_identifier` are valid.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                hasItemConformingToTypeIdentifier: type_identifier.as_objc_ptr()
            ]
        };
        from_objc_bool(ok)
    }

    /// Registers a lazy data-representation producer block for `type_identifier`.
    ///
    /// # Safety
    ///
    /// Foundation copies `load_handler` and invokes it asynchronously on an
    /// arbitrary background queue (potentially more than once). All captured
    /// Rust state must be `'static` and thread-safe (`Send` + `Sync` as accessed).
    /// Any non-null `NSProgress *` returned from the handler must follow
    /// Objective-C's autoreleased (`+0`) ownership convention.
    #[inline]
    pub unsafe fn register_data_representation(
        &self,
        type_identifier: &NSString,
        visibility: NSItemProviderRepresentationVisibility,
        load_handler: &NSItemProviderDataLoadHandler,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                registerDataRepresentationForTypeIdentifier: type_identifier.as_objc_ptr(),
                visibility: visibility,
                loadHandler: load_handler.as_ptr()
            ];
        }
    }

    /// Registers a lazy file-representation producer block for `type_identifier`.
    ///
    /// # Safety
    ///
    /// Foundation copies `load_handler` and invokes it asynchronously on an
    /// arbitrary background queue. All captured Rust state must be `'static`
    /// and thread-safe (`Send` + `Sync` as accessed). Any non-null
    /// `NSProgress *` returned must follow the autoreleased (`+0`) convention.
    #[inline]
    pub unsafe fn register_file_representation(
        &self,
        type_identifier: &NSString,
        file_options: NSItemProviderFileOptions,
        visibility: NSItemProviderRepresentationVisibility,
        load_handler: &NSItemProviderFileLoadHandler,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                registerFileRepresentationForTypeIdentifier: type_identifier.as_objc_ptr(),
                fileOptions: file_options,
                visibility: visibility,
                loadHandler: load_handler.as_ptr()
            ];
        }
    }

    /// Asynchronously loads a data representation conforming to `type_identifier`.
    ///
    /// # Safety
    ///
    /// Foundation copies `completion_handler` and invokes it asynchronously on
    /// an arbitrary background queue. All captured Rust state must be `'static`
    /// and `Send` + `Sync` as accessed.
    #[inline]
    pub unsafe fn load_data_representation(
        &self,
        type_identifier: &NSString,
        completion_handler: &NSItemProviderDataCompletion,
    ) -> Retained<NSProgress> {
        // SAFETY: Forwarded from caller; returns an autoreleased `NSProgress *`.
        let raw: *mut NSProgress = unsafe {
            msg_send![
                self.as_objc_ptr(),
                loadDataRepresentationForTypeIdentifier: type_identifier.as_objc_ptr(),
                completionHandler: completion_handler.as_ptr()
            ]
        };
        // SAFETY: Retains the returned progress object.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSItemProvider.loadDataRepresentation... returned NULL")
    }

    /// Asynchronously loads a temporary file representation conforming to `type_identifier`.
    ///
    /// # Safety
    ///
    /// Foundation copies `completion_handler` and invokes it asynchronously on
    /// an arbitrary background queue (the temporary file is deleted once the
    /// handler returns). All captured Rust state must be `'static` and `Send` +
    /// `Sync` as accessed.
    #[inline]
    pub unsafe fn load_file_representation(
        &self,
        type_identifier: &NSString,
        completion_handler: &NSItemProviderLoadFileCompletion,
    ) -> Retained<NSProgress> {
        // SAFETY: Forwarded from caller; returns an autoreleased `NSProgress *`.
        let raw: *mut NSProgress = unsafe {
            msg_send![
                self.as_objc_ptr(),
                loadFileRepresentationForTypeIdentifier: type_identifier.as_objc_ptr(),
                completionHandler: completion_handler.as_ptr()
            ]
        };
        // SAFETY: Retains the returned progress object.
        unsafe { Retained::retain_raw(raw) }
            .expect("NSItemProvider.loadFileRepresentation... returned NULL")
    }
}

impl NSProgress {
    /// Cancels the in-flight operation (`-[NSProgress cancel]`).
    #[inline]
    pub fn cancel(&self) {
        // SAFETY: `self` is a valid `NSProgress`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancel];
        }
    }

    /// Returns `true` if cancellation has been requested.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        // SAFETY: `self` is a valid `NSProgress`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isCancelled] };
        from_objc_bool(ok)
    }

    /// Returns `true` if progress tracking has finished.
    #[inline]
    pub fn is_finished(&self) -> bool {
        // SAFETY: `self` is a valid `NSProgress`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isFinished] };
        from_objc_bool(ok)
    }

    /// Returns the total unit count (`int64_t`).
    #[inline]
    pub fn total_unit_count(&self) -> i64 {
        // SAFETY: `self` is a valid `NSProgress`.
        unsafe { msg_send![self.as_objc_ptr(), totalUnitCount] }
    }

    /// Returns the completed unit count (`int64_t`).
    #[inline]
    pub fn completed_unit_count(&self) -> i64 {
        // SAFETY: `self` is a valid `NSProgress`.
        unsafe { msg_send![self.as_objc_ptr(), completedUnitCount] }
    }

    /// Returns the completed fraction in `0.0..=1.0`.
    #[inline]
    pub fn fraction_completed(&self) -> c_double {
        // SAFETY: `self` is a valid `NSProgress`.
        unsafe { msg_send![self.as_objc_ptr(), fractionCompleted] }
    }
}

impl NSUserActivity {
    /// Returns the retained activity type identifier string.
    #[inline]
    pub fn activity_type(&self) -> NSString {
        // SAFETY: `self` is a valid `NSUserActivity`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), activityType] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSUserActivity.activityType returned NULL")
    }

    /// Returns the associated webpage URL (e.g. for Universal Links), if set.
    #[inline]
    pub fn webpage_url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSUserActivity`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), webpageURL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the user-visible title, if set.
    #[inline]
    pub fn title(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSUserActivity`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), title] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the retained `userInfo` dictionary, if set.
    #[inline]
    pub fn user_info(&self) -> Option<Retained<NSDictionary>> {
        // SAFETY: `self` is a valid `NSUserActivity`.
        let raw: *mut NSDictionary = unsafe { msg_send![self.as_objc_ptr(), userInfo] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}
