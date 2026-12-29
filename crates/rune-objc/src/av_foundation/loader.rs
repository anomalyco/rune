//! Objective-C wrappers for [`AVAssetResourceLoader`],
//! [`AVAssetResourceLoadingRequest`],
//! [`AVAssetResourceLoadingContentInformationRequest`], and
//! [`AVAssetResourceLoadingDataRequest`].

use core::ffi::c_void;

use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSData, NSError, NSURLRequest, NSURLResponse};
use crate::macros::{opt_ns_str, opt_ptr, responds_to};
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSInteger, from_objc_bool, objc_bool};
use crate::{msg_send, sel};

use super::sys::{
    AVAssetResourceLoader, AVAssetResourceLoadingContentInformationRequest,
    AVAssetResourceLoadingDataRequest, AVAssetResourceLoadingRequest,
};

impl AVAssetResourceLoader {
    /// Assigns the delegate and serial/concurrent dispatch queue that receive
    /// custom resource-loading callbacks (`-[AVAssetResourceLoader setDelegate:queue:]`).
    ///
    /// # Safety
    ///
    /// - If `delegate` is `Some`, it must conform to
    ///   `AVAssetResourceLoaderDelegate`. AVFoundation holds the delegate
    ///   **weakly**, so the caller must keep it alive for as long as the asset
    ///   may issue loading requests.
    /// - `delegate_queue` must be null or a valid `dispatch_queue_t` pointer
    ///   (AVFoundation retains the queue). Callbacks run asynchronously on that
    ///   queue, so any state accessed by `delegate` must be `'static` and
    ///   thread-safe (`Send` + `Sync` as accessed).
    #[inline]
    pub unsafe fn set_delegate_queue(
        &self,
        delegate: Option<&AnyObject>,
        delegate_queue: *const c_void,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setDelegate: opt_ptr(delegate),
                queue: delegate_queue
            ];
        }
    }

    /// Returns the currently assigned delegate, if still alive
    /// (`-[AVAssetResourceLoader delegate]`).
    #[inline]
    pub fn delegate(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `AVAssetResourceLoader`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), delegate] };
        // SAFETY: Retains the weakly-held delegate if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl AVAssetResourceLoadingRequest {
    /// Returns the `NSURLRequest` describing the requested resource
    /// (`-[AVAssetResourceLoadingRequest request]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn request(&self) -> Option<Retained<NSURLRequest>> {
        // SAFETY: `self` is a valid `AVAssetResourceLoadingRequest`.
        let raw: *mut NSURLRequest = unsafe { msg_send![self.as_objc_ptr(), request] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns `true` if loading has finished (`-[AVAssetResourceLoadingRequest isFinished]`).
    #[inline]
    pub fn is_finished(&self) -> bool {
        // SAFETY: `self` is a valid `AVAssetResourceLoadingRequest`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isFinished] };
        from_objc_bool(ok)
    }

    /// Returns `true` if the request was cancelled (`-[AVAssetResourceLoadingRequest isCancelled]`).
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        // SAFETY: `self` is a valid `AVAssetResourceLoadingRequest`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isCancelled] };
        from_objc_bool(ok)
    }

    /// Returns the content-information sub-request, if AVFoundation asked for
    /// container metadata (`-[AVAssetResourceLoadingRequest contentInformationRequest]`).
    #[inline]
    pub fn content_information_request(
        &self,
    ) -> Option<Retained<AVAssetResourceLoadingContentInformationRequest>> {
        // SAFETY: `self` is a valid `AVAssetResourceLoadingRequest`.
        let raw: *mut AVAssetResourceLoadingContentInformationRequest =
            unsafe { msg_send![self.as_objc_ptr(), contentInformationRequest] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the byte-range data sub-request, if AVFoundation asked for bytes
    /// (`-[AVAssetResourceLoadingRequest dataRequest]`).
    #[inline]
    pub fn data_request(&self) -> Option<Retained<AVAssetResourceLoadingDataRequest>> {
        // SAFETY: `self` is a valid `AVAssetResourceLoadingRequest`.
        let raw: *mut AVAssetResourceLoadingDataRequest =
            unsafe { msg_send![self.as_objc_ptr(), dataRequest] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets (or clears when `None`) the URL response associated with this loading
    /// request (`-[AVAssetResourceLoadingRequest setResponse:]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_response(&self, response: Option<&NSURLResponse>) {
        // SAFETY: `self` is valid; `response` is null or a valid `NSURLResponse`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setResponse: opt_ptr(response)];
        }
    }

    /// Sets (or clears when `None`) the redirect request for this loading request
    /// (`-[AVAssetResourceLoadingRequest setRedirect:]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_redirect(&self, redirect: Option<&NSURLRequest>) {
        // SAFETY: `self` is valid; `redirect` is null or a valid `NSURLRequest`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRedirect: opt_ptr(redirect)];
        }
    }

    /// Completes the loading request successfully
    /// (`-[AVAssetResourceLoadingRequest finishLoading]`).
    ///
    /// # Safety
    ///
    /// If `content_information_request()` is present and specifies a supported
    /// or non-empty `allowed_content_types()` set, its `content_type` must be
    /// assigned a supported/allowed UTI before calling this method; otherwise
    /// AVFoundation raises an Objective-C exception.
    #[inline]
    pub unsafe fn finish_loading(&self) {
        // SAFETY: `self` is a valid `AVAssetResourceLoadingRequest`; caller
        // guarantees `contentInformationRequest.contentType` is a supported UTI.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), finishLoading];
        }
    }

    /// Completes the loading request with a failure error
    /// (`-[AVAssetResourceLoadingRequest finishLoadingWithError:]`; requires
    /// `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn finish_loading_with_error(&self, error: Option<&NSError>) {
        // SAFETY: `self` is valid; `error` is null or a valid `NSError`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), finishLoadingWithError: opt_ptr(error)];
        }
    }
}

impl AVAssetResourceLoadingContentInformationRequest {
    /// Returns the assigned UTI content type, if any.
    #[inline]
    pub fn content_type(&self) -> Option<NSString> {
        // SAFETY: `self` is valid.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), contentType] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Sets (or clears when `None`) the UTI content type (copied by AVFoundation).
    #[inline]
    pub fn set_content_type(&self, content_type: Option<&NSString>) {
        // SAFETY: `self` is valid; `content_type` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentType: opt_ns_str(content_type)];
        }
    }

    /// Returns the `NSArray` of accepted `NSString` UTIs, if restricted
    /// (requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn allowed_content_types(&self) -> Option<Retained<NSArray>> {
        // SAFETY: `self` is valid.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), allowedContentTypes] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the reported total resource length in bytes.
    #[inline]
    pub fn content_length(&self) -> i64 {
        // SAFETY: `self` is valid.
        unsafe { msg_send![self.as_objc_ptr(), contentLength] }
    }

    /// Sets the total resource length in bytes.
    #[inline]
    pub fn set_content_length(&self, content_length: i64) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setContentLength: content_length];
        }
    }

    /// Returns whether random-access byte ranges are reported as supported.
    #[inline]
    pub fn is_byte_range_access_supported(&self) -> bool {
        // SAFETY: `self` is valid.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isByteRangeAccessSupported] };
        from_objc_bool(ok)
    }

    /// Sets whether random-access byte ranges are supported.
    #[inline]
    pub fn set_byte_range_access_supported(&self, supported: bool) {
        // SAFETY: `self` is valid.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setByteRangeAccessSupported: objc_bool(supported)
            ];
        }
    }

    /// Returns whether the entire resource is reported as immediately available
    /// on demand (macOS 13+ / iOS 16+; returns `false` on older OS versions such
    /// as iOS 15 where the selector is absent).
    #[inline]
    pub fn is_entire_length_available_on_demand(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is valid.
        if !unsafe { responds_to(obj, sel!(isEntireLengthAvailableOnDemand)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `isEntireLengthAvailableOnDemand`.
        let ok: BOOL = unsafe { msg_send![obj, isEntireLengthAvailableOnDemand] };
        from_objc_bool(ok)
    }

    /// Hints that the entire resource is immediately available on demand
    /// (macOS 13+ / iOS 16+; no-op on older OS versions such as iOS 15 where
    /// the selector is absent).
    #[inline]
    pub fn set_entire_length_available_on_demand(&self, available: bool) {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is valid.
        if !unsafe { responds_to(obj, sel!(setEntireLengthAvailableOnDemand:)) } {
            return;
        }
        // SAFETY: Verified above that `obj` responds to `setEntireLengthAvailableOnDemand:`.
        unsafe {
            let (): () = msg_send![obj, setEntireLengthAvailableOnDemand: objc_bool(available)];
        }
    }
}

impl AVAssetResourceLoadingDataRequest {
    /// Returns the starting byte offset requested.
    #[inline]
    pub fn requested_offset(&self) -> i64 {
        // SAFETY: `self` is valid.
        unsafe { msg_send![self.as_objc_ptr(), requestedOffset] }
    }

    /// Returns the requested byte count (ignore when
    /// [`Self::requests_all_data_to_end_of_resource`] is `true`).
    #[inline]
    pub fn requested_length(&self) -> NSInteger {
        // SAFETY: `self` is valid.
        unsafe { msg_send![self.as_objc_ptr(), requestedLength] }
    }

    /// Returns `true` if AVFoundation requests all remaining bytes from
    /// [`Self::requested_offset`] to EOF.
    #[inline]
    pub fn requests_all_data_to_end_of_resource(&self) -> bool {
        // SAFETY: `self` is valid.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), requestsAllDataToEndOfResource] };
        from_objc_bool(ok)
    }

    /// Returns the byte offset immediately following the last byte supplied via
    /// `respond_with_data`.
    #[inline]
    pub fn current_offset(&self) -> i64 {
        // SAFETY: `self` is valid.
        unsafe { msg_send![self.as_objc_ptr(), currentOffset] }
    }

    /// Delivers the next chunk of requested bytes (`-[AVAssetResourceLoadingDataRequest respondWithData:]`;
    /// requires `foundation`).
    ///
    /// AVFoundation may retain `data` indefinitely for parsing; do not mutate
    /// a `NSMutableData` subclass after passing it here.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn respond_with_data(&self, data: &NSData) {
        // SAFETY: `self` and `data` are valid Objective-C objects.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), respondWithData: data.as_ptr()];
        }
    }
}
