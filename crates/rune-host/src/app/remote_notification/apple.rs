//! Shared Apple Foundation extraction and JSON serialization helpers for incoming APNs
//! remote-notification callbacks (`didRegisterForRemoteNotificationsWithDeviceToken:`,
//! `didFailToRegisterForRemoteNotificationsWithError:`, and `didReceiveRemoteNotification:`).

/// Default message used when Foundation delivers a null `NSError *` or an empty
/// `localizedDescription`.
#[doc(hidden)]
pub const FALLBACK_ERROR_MESSAGE: &str = "remote notification registration failed";

/// JSON string used when `userInfo` is null or empty.
#[doc(hidden)]
pub const EMPTY_PAYLOAD_JSON: &str = "{}";

/// Normalizes an optional `NSError.localizedDescription` string into a non-empty error message.
#[doc(hidden)]
pub fn normalize_error_message(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(text) if !text.is_empty() => text.to_owned(),
        _ => FALLBACK_ERROR_MESSAGE.to_owned(),
    }
}

/// Normalizes serialized JSON bytes into a UTF-8 JSON object string, falling back to `"{}"` when
/// empty or invalid UTF-8.
#[doc(hidden)]
pub fn normalize_payload_json(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return EMPTY_PAYLOAD_JSON.to_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) if !text.is_empty() => text.to_owned(),
        _ => EMPTY_PAYLOAD_JSON.to_owned(),
    }
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
fn normalize_payload_json_owned(bytes: Vec<u8>) -> String {
    if bytes.is_empty() {
        return EMPTY_PAYLOAD_JSON.to_owned();
    }
    String::from_utf8(bytes).unwrap_or_else(|_| EMPTY_PAYLOAD_JSON.to_owned())
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
#[allow(unsafe_code)]
mod native {
    use std::ffi::CStr;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;

    use rune_objc::foundation::{
        NSArray, NSData, NSDictionary, NSError, NSJSONSerialization, NSJSONWritingOptions,
        NSNumber, NSObject, NSString,
    };
    use rune_objc::{
        AnyObject, BOOL, Class, ObjcObject, autoreleasepool, class, from_objc_bool, msg_send,
    };

    use super::{EMPTY_PAYLOAD_JSON, normalize_error_message, normalize_payload_json_owned};
    use crate::app::remote_notification::{self, RemoteNotificationCompletion};

    /// Recursion cap for the fallback Foundation-to-JSON converter when `userInfo` contains values
    /// `NSJSONSerialization` rejects (such as `NSDate` or `NSData`).
    const MAX_JSON_DEPTH: usize = 32;

    #[inline]
    fn is_kind_of(obj: &AnyObject, cls: &Class) -> bool {
        // SAFETY: `obj` is a live Objective-C object and `cls` is a registered class.
        let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
        from_objc_bool(ok)
    }

    #[inline]
    unsafe fn downcast_ref<'a, T: ObjcObject>(obj: &'a AnyObject, cls: &Class) -> Option<&'a T> {
        if is_kind_of(obj, cls) {
            // SAFETY: verified instance of `cls`; `T` is a `#[repr(C)]` align-1 ZST wrapper.
            Some(unsafe { &*ptr::from_ref(obj).cast::<T>() })
        } else {
            None
        }
    }

    #[inline]
    fn read_nsstring_if_kind(obj: &AnyObject) -> Option<String> {
        if is_kind_of(obj, class!(NSString)) {
            // SAFETY: `obj` was verified to be an `NSString`.
            Some(unsafe { NSString::read_ptr(ptr::from_ref(obj)) })
        } else {
            None
        }
    }

    fn object_description(obj: &AnyObject) -> String {
        if let Some(s) = read_nsstring_if_kind(obj) {
            return s;
        }
        // SAFETY: `obj` is a live Foundation object; `class!(NSObject)` matches `NSObject`.
        unsafe { downcast_ref::<NSObject>(obj, class!(NSObject)) }
            .map(|ns_obj| ns_obj.description().to_string_utf8())
            .unwrap_or_default()
    }

    fn push_json_str(out: &mut String, s: &str) {
        use std::fmt::Write as _;
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\u{08}' => out.push_str("\\b"),
                '\u{0c}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c < '\u{20}' => {
                    write!(out, "\\u{:04x}", c as u32).ok();
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }

    fn write_ns_object_json(obj: &AnyObject, depth: usize, out: &mut String) {
        use std::fmt::Write as _;
        if depth >= MAX_JSON_DEPTH || is_kind_of(obj, class!(NSNull)) {
            out.push_str("null");
            return;
        }
        if let Some(s) = read_nsstring_if_kind(obj) {
            push_json_str(out, &s);
            return;
        }
        // SAFETY: `obj` is a live Foundation object; `class!(NSNumber)` matches `NSNumber`.
        if let Some(num) = unsafe { downcast_ref::<NSNumber>(obj, class!(NSNumber)) } {
            let yes_num = NSNumber::new_bool(true);
            if ptr::eq(num, &*yes_num) {
                out.push_str("true");
                return;
            }
            let no_num = NSNumber::new_bool(false);
            if ptr::eq(num, &*no_num) {
                out.push_str("false");
                return;
            }
            let objc_type = num.objc_type();
            let tag = if objc_type.is_null() {
                0
            } else {
                // SAFETY: `NSValue::objc_type` returns a NUL-terminated C type-encoding string
                // valid for the lifetime of `num`.
                unsafe { CStr::from_ptr(objc_type) }
                    .to_bytes()
                    .first()
                    .copied()
                    .unwrap_or(0)
            };
            match tag {
                b'B' => out.push_str(if num.bool_value() { "true" } else { "false" }),
                b'c' | b's' | b'i' | b'l' | b'q' => {
                    write!(out, "{}", num.long_long_value()).ok();
                }
                b'C' | b'S' | b'I' | b'L' | b'Q' => {
                    write!(out, "{}", num.unsigned_long_long_value()).ok();
                }
                _ => {
                    let v = num.double_value();
                    if v.is_finite() {
                        let start = out.len();
                        write!(out, "{v}").ok();
                        if !out[start..].contains('.') {
                            out.push_str(".0");
                        }
                    } else {
                        out.push_str("null");
                    }
                }
            }
            return;
        }
        // SAFETY: `obj` is a live Foundation object; `class!(NSArray)` matches `NSArray`.
        if let Some(arr) = unsafe { downcast_ref::<NSArray>(obj, class!(NSArray)) } {
            let count = arr.count();
            out.push('[');
            for idx in 0..count {
                if idx > 0 {
                    out.push(',');
                }
                match arr.object_at_index(idx) {
                    Some(item) => write_ns_object_json(&item, depth + 1, out),
                    None => out.push_str("null"),
                }
            }
            out.push(']');
            return;
        }
        // SAFETY: `obj` is a live Foundation object; `class!(NSDictionary)` matches `NSDictionary`.
        if let Some(dict) = unsafe { downcast_ref::<NSDictionary>(obj, class!(NSDictionary)) } {
            let keys = dict.all_keys();
            let mut entries = std::collections::BTreeMap::new();
            for idx in 0..keys.count() {
                if let Some(key) = keys.object_at_index(idx) {
                    entries.insert(object_description(&key), idx);
                }
            }
            out.push('{');
            for (pos, (key_str, idx)) in entries.into_iter().enumerate() {
                if pos > 0 {
                    out.push(',');
                }
                push_json_str(out, &key_str);
                out.push(':');
                let val = keys.object_at_index(idx).and_then(|key| {
                    // SAFETY: `key` is a live retained key from `dict.all_keys()`.
                    unsafe { dict.object_for_key(key.as_ptr()) }
                });
                match val {
                    Some(v) => write_ns_object_json(&v, depth + 1, out),
                    None => out.push_str("null"),
                }
            }
            out.push('}');
            return;
        }
        push_json_str(out, &object_description(obj));
    }

    fn user_info_to_json(user_info: &AnyObject) -> String {
        // SAFETY: `user_info` is a live Foundation object; `isValidJSONObject:` is checked before
        // `dataWithJSONObject:options:error:` so Foundation never throws
        // `NSInvalidArgumentException`.
        let serialized = unsafe {
            NSJSONSerialization::is_valid_json_object(user_info)
                .then(|| {
                    NSJSONSerialization::data_with_json_object(
                        user_info,
                        NSJSONWritingOptions::empty(),
                    )
                    .ok()
                })
                .flatten()
        };
        if let Some(data) = serialized {
            return normalize_payload_json_owned(data.to_vec());
        }
        if !is_kind_of(user_info, class!(NSDictionary)) {
            return EMPTY_PAYLOAD_JSON.to_owned();
        }
        let mut out = String::with_capacity(128);
        write_ns_object_json(user_info, 0, &mut out);
        out
    }

    /// Delivers an APNs device token `NSData` object (or empty slice when absent) to the
    /// process-wide token channel, catching panics so unwinding never crosses Objective-C FFI.
    #[doc(hidden)]
    pub fn did_register_device_token(device_token: Option<&AnyObject>) {
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let bytes = autoreleasepool(|| {
                // SAFETY: `device_token` is `None` or a live Objective-C object for this call.
                device_token
                    .and_then(|obj| unsafe { downcast_ref::<NSData>(obj, class!(NSData)) })
                    .map(NSData::to_vec)
                    .unwrap_or_default()
            });
            let _accepted = remote_notification::try_receive_token(Ok(bytes));
        }));
        if caught.is_err() {
            eprintln!("rune: didRegisterForRemoteNotificationsWithDeviceToken panicked");
        }
    }

    /// Delivers an APNs registration failure `NSError` (or a normalized fallback message) to the
    /// process-wide token channel, catching panics so unwinding never crosses Objective-C FFI.
    #[doc(hidden)]
    pub fn did_fail_to_register(error: Option<&AnyObject>) {
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let message = autoreleasepool(|| {
                // SAFETY: `error` is `None` or a live Objective-C object for this call.
                let desc = error
                    .and_then(|obj| unsafe { downcast_ref::<NSError>(obj, class!(NSError)) })
                    .map(|err| err.localized_description().to_string_utf8());
                normalize_error_message(desc.as_deref())
            });
            let _accepted = remote_notification::try_receive_token(Err(message));
        }));
        if caught.is_err() {
            eprintln!("rune: didFailToRegisterForRemoteNotificationsWithError panicked");
        }
    }

    /// Serializes a remote-notification `userInfo` `NSDictionary` to JSON and delivers it with
    /// `completion` to the process-wide notification channel, catching panics before returning to
    /// Objective-C.
    #[doc(hidden)]
    pub fn did_receive_remote_notification(
        user_info: Option<&AnyObject>,
        completion: RemoteNotificationCompletion,
    ) {
        let caught = catch_unwind(AssertUnwindSafe(move || {
            let payload_json = autoreleasepool(|| {
                user_info.map_or_else(|| EMPTY_PAYLOAD_JSON.to_owned(), user_info_to_json)
            });
            let _accepted = remote_notification::try_receive_notification(payload_json, completion);
        }));
        if caught.is_err() {
            eprintln!("rune: didReceiveRemoteNotification panicked");
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
#[doc(hidden)]
pub use native::{
    did_fail_to_register, did_receive_remote_notification, did_register_device_token,
};
