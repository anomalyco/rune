//! Objective-C wrappers for `NSURL`, `NSURLComponents`, `NSURLRequest`,
//! `NSMutableURLRequest`, `NSURLResponse`, `NSHTTPURLResponse`, and
//! `NSURLConnection`.

use core::ptr;

use crate::cf::NSString;
use crate::macros::{opt_ns_str, opt_ptr};
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSInteger, from_objc_bool, objc_bool};
use crate::{class, msg_send};

use super::sys::{
    FoundationResult, NSData, NSDictionary, NSError, NSHTTPURLResponse, NSMutableURLRequest,
    NSNumber, NSURL,
    NSURLComponents, NSURLConnection, NSURLRequest, NSURLResponse, finish_autoreleased_err,
};

impl NSURL {
    /// Parses `string` into an `NSURL` (`initWithString:`), returning `None` if invalid.
    #[inline]
    pub fn with_string(string: &NSString) -> Option<Retained<Self>> {
        let cls = class!(NSURL);
        // SAFETY: `alloc` + `initWithString:` returns `+1` or null (releasing the shell on null).
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithString: string.as_objc_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates a file `NSURL` for `path` (`initFileURLWithPath:`), returning `None` if invalid
    /// (for example, an empty path).
    #[inline]
    pub fn file_url_with_path(path: &NSString) -> Option<Retained<Self>> {
        let cls = class!(NSURL);
        // SAFETY: `alloc` + `initFileURLWithPath:` returns `+1` or null (releasing the shell on null).
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initFileURLWithPath: path.as_objc_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Creates a file `NSURL` for `path` without calling `stat`
    /// (`initFileURLWithPath:isDirectory:`), returning `None` if invalid (for example, an empty
    /// path).
    #[inline]
    pub fn file_url_with_path_is_directory(
        path: &NSString,
        is_directory: bool,
    ) -> Option<Retained<Self>> {
        let cls = class!(NSURL);
        // SAFETY: `alloc` + `initFileURLWithPath:isDirectory:` returns `+1` or null (releasing the
        // shell on null).
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initFileURLWithPath: path.as_objc_ptr(),
                isDirectory: objc_bool(is_directory)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns the absolute string representation, if available.
    #[inline]
    pub fn absolute_string(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), absoluteString] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns `true` if this URL uses the `file:` scheme.
    #[inline]
    pub fn is_file_url(&self) -> bool {
        // SAFETY: `self` is a valid `NSURL`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isFileURL] };
        from_objc_bool(ok)
    }

    /// Returns `true` if this URL is a file reference URL (`file:///.file/id=...`).
    #[inline]
    pub fn is_file_reference_url(&self) -> bool {
        // SAFETY: `self` is a valid `NSURL`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isFileReferenceURL] };
        from_objc_bool(ok)
    }

    /// Resolves a file reference URL to a path-based file URL, if possible.
    #[inline]
    pub fn file_path_url(&self) -> Option<Retained<Self>> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *mut Self = unsafe { msg_send![self.as_objc_ptr(), filePathURL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Converts a path-based file URL to a file reference URL, if possible.
    #[inline]
    pub fn file_reference_url(&self) -> Option<Retained<Self>> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *mut Self = unsafe { msg_send![self.as_objc_ptr(), fileReferenceURL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the percent-decoded path component, if any.
    #[inline]
    pub fn path(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), path] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the scheme component, if any.
    #[inline]
    pub fn scheme(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), scheme] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the host component, if any.
    #[inline]
    pub fn host(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), host] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the port number, if present.
    #[inline]
    pub fn port(&self) -> Option<Retained<NSNumber>> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *mut NSNumber = unsafe { msg_send![self.as_objc_ptr(), port] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the query string, if any.
    #[inline]
    pub fn query(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), query] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the fragment string, if any.
    #[inline]
    pub fn fragment(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), fragment] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the last path component, if any.
    #[inline]
    pub fn last_path_component(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), lastPathComponent] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the path extension, if any.
    #[inline]
    pub fn path_extension(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURL`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), pathExtension] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Begins accessing a security-scoped resource.
    ///
    /// # Safety
    ///
    /// Every call that returns `true` must be paired 1:1 with
    /// [`Self::stop_accessing_security_scoped_resource`].
    #[inline]
    pub unsafe fn start_accessing_security_scoped_resource(&self) -> bool {
        // SAFETY: `self` is a valid `NSURL`; caller balances matching stop calls.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), startAccessingSecurityScopedResource] };
        from_objc_bool(ok)
    }

    /// Stops accessing a security-scoped resource.
    ///
    /// # Safety
    ///
    /// Must balance a prior [`Self::start_accessing_security_scoped_resource`]
    /// call that returned `true`.
    #[inline]
    pub unsafe fn stop_accessing_security_scoped_resource(&self) {
        // SAFETY: `self` is a valid `NSURL`; caller balances the start call.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), stopAccessingSecurityScopedResource];
        }
    }
}

impl NSURLComponents {
    /// Parses `string` into `NSURLComponents` (`initWithString:`).
    #[inline]
    pub fn with_string(string: &NSString) -> Option<Retained<Self>> {
        let cls = class!(NSURLComponents);
        // SAFETY: `alloc` + `initWithString:` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithString: string.as_objc_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns the constructed `NSURL`, if the components form a valid URL.
    #[inline]
    pub fn url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSURLComponents`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), URL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl NSURLRequest {
    /// Creates a request for `url` (`initWithURL:`).
    #[inline]
    pub fn with_url(url: &NSURL) -> Retained<Self> {
        let cls = class!(NSURLRequest);
        // SAFETY: `alloc` + `initWithURL:` returns `+1`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithURL: url.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSURLRequest.initWithURL: failed")
    }

    /// Returns the request's `NSURL`, if set.
    #[inline]
    pub fn url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSURLRequest`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), URL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the HTTP method string, if set.
    #[inline]
    pub fn http_method(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSURLRequest`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), HTTPMethod] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }
}

impl NSMutableURLRequest {
    /// Creates a mutable request for `url` (`initWithURL:`).
    #[inline]
    pub fn with_url(url: &NSURL) -> Retained<Self> {
        let cls = class!(NSMutableURLRequest);
        // SAFETY: `alloc` + `initWithURL:` returns `+1`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithURL: url.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSMutableURLRequest.initWithURL: failed")
    }

    /// Sets the HTTP method (e.g. `"GET"`, `"POST"`).
    #[inline]
    pub fn set_http_method(&self, method: &NSString) {
        // SAFETY: `self` and `method` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHTTPMethod: method.as_objc_ptr()];
        }
    }

    /// Sets (or clears when `None`) the HTTP header `field`.
    #[inline]
    pub fn set_value_for_http_header_field(&self, value: Option<&NSString>, field: &NSString) {
        // SAFETY: `self` and `field` are valid; `value` is null or valid.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setValue: opt_ns_str(value),
                forHTTPHeaderField: field.as_objc_ptr()
            ];
        }
    }

    /// Sets (or clears when `None`) the HTTP request body.
    #[inline]
    pub fn set_http_body(&self, body: Option<&NSData>) {
        // SAFETY: `self` is valid; `body` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setHTTPBody: opt_ptr(body)];
        }
    }
}

impl NSURLResponse {
    /// Returns the response URL, if any.
    #[inline]
    pub fn url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSURLResponse`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), URL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl NSHTTPURLResponse {
    /// Creates an HTTP response (`initWithURL:statusCode:HTTPVersion:headerFields:`),
    /// returning `None` if initialization fails.
    #[inline]
    pub fn with_url_status_code(
        url: &NSURL,
        status_code: NSInteger,
        http_version: Option<&NSString>,
        header_fields: Option<&NSDictionary>,
    ) -> Option<Retained<Self>> {
        let cls = class!(NSHTTPURLResponse);
        // SAFETY: `alloc` + `initWithURL:statusCode:HTTPVersion:headerFields:` returns `+1` or
        // null (releasing the shell on null); all arguments are live or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithURL: url.as_ptr(),
                statusCode: status_code,
                HTTPVersion: opt_ns_str(http_version),
                headerFields: opt_ptr(header_fields)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns the HTTP status code.
    #[inline]
    pub fn status_code(&self) -> NSInteger {
        // SAFETY: `self` is a valid `NSHTTPURLResponse`.
        unsafe { msg_send![self.as_objc_ptr(), statusCode] }
    }
}

impl NSURLConnection {
    /// Performs a blocking load for `request`
    /// (`+[NSURLConnection sendSynchronousRequest:returningResponse:error:]`).
    ///
    /// Avoid calling on the main thread; intended for background workers.
    #[inline]
    pub fn send_synchronous_request(
        request: &NSURLRequest,
    ) -> FoundationResult<(Retained<NSData>, Option<Retained<NSURLResponse>>)> {
        let cls = class!(NSURLConnection);
        let mut response: *mut NSURLResponse = ptr::null_mut();
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `request` is valid; `response` and `err` are autoreleasing out-pointers.
        let raw: *mut NSData = unsafe {
            msg_send![
                cls,
                sendSynchronousRequest: request.as_ptr(),
                returningResponse: &raw mut response,
                error: &raw mut err
            ]
        };
        // SAFETY: Both `raw` and `err` are `+0` autoreleased.
        let data = unsafe { finish_autoreleased_err(raw, err) }?;
        // SAFETY: `response` is `+0` autoreleased when non-null.
        let resp = unsafe { Retained::retain_raw(response) };
        Ok((data, resp))
    }
}
