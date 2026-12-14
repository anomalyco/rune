//! iOS APNs remote-notification registration (`registerForRemoteNotifications`) and
//! `UIApplicationDelegate` callback bridges for device tokens, registration failures, and
//! background / silent push payloads (`application:didReceiveRemoteNotification:fetchCompletionHandler:`).
//!
//! `UNUserNotificationCenter.delegate` is intentionally left untouched so apps (or a separate
//! `rune-notify` iOS backend) own it freely.

/// Default message used when UIKit delivers a null `NSError *` or an empty `localizedDescription`.
pub(crate) const FALLBACK_ERROR_MESSAGE: &str = "remote notification registration failed";

/// JSON string used when `userInfo` is null or empty.
pub(crate) const EMPTY_PAYLOAD_JSON: &str = "{}";

/// Normalizes an optional `NSError.localizedDescription` string into a non-empty error message.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn normalize_error_message(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(text) if !text.is_empty() => text.to_owned(),
        _ => FALLBACK_ERROR_MESSAGE.to_owned(),
    }
}

/// Normalizes serialized JSON bytes into a UTF-8 JSON object string, falling back to `"{}"` when
/// empty or invalid UTF-8.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn normalize_payload_json(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return EMPTY_PAYLOAD_JSON.to_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) if !text.is_empty() => text.to_owned(),
        _ => EMPTY_PAYLOAD_JSON.to_owned(),
    }
}

/// Owned counterpart of [`normalize_payload_json`] that reuses the backing UTF-8 buffer directly.
#[cfg(target_os = "ios")]
fn normalize_payload_json_owned(bytes: Vec<u8>) -> String {
    if bytes.is_empty() {
        return EMPTY_PAYLOAD_JSON.to_owned();
    }
    String::from_utf8(bytes).unwrap_or_else(|_| EMPTY_PAYLOAD_JSON.to_owned())
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod native {
    use std::ffi::CStr;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;

    use block2::{Block, RcBlock};
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_foundation::{
        NSArray, NSData, NSDictionary, NSError, NSJSONSerialization, NSJSONWritingOptions, NSNull,
        NSNumber, NSString,
    };

    use crate::app::remote_notification::{
        self, RemoteNotificationCompletion, RemoteNotificationFetchResult,
    };
    use crate::platform::main_queue;

    use super::{EMPTY_PAYLOAD_JSON, normalize_error_message, normalize_payload_json_owned};

    /// Recursion cap for the fallback Foundation-to-JSON converter when `userInfo` contains values
    /// `NSJSONSerialization` rejects (such as `NSDate` or `NSData`).
    const MAX_JSON_DEPTH: usize = 32;

    /// Heap-copied UIKit `fetchCompletionHandler` block invoked and released exclusively on the
    /// main thread.
    struct SendFetchBlock(RcBlock<dyn Fn(usize)>);

    // SAFETY: constructed on UIKit's main thread via `RcBlock::copy` (`_Block_copy`), and both
    // invocation and drop are dispatched back onto the main thread (`MainThreadMarker` or
    // `main_queue::on_main`).
    unsafe impl Send for SendFetchBlock {}

    impl SendFetchBlock {
        /// Calls the underlying UIKit completion block on the main thread and consumes `self` so
        /// closures capture the `Send` wrapper rather than the inner `!Send` `RcBlock` field.
        fn call(self, raw: usize) {
            self.0.call((raw,));
        }
    }

    /// Requests an APNs device token via `UIApplication.sharedApplication.registerForRemoteNotifications`.
    ///
    /// Safe to call from any thread: if called off UIKit's main thread, dispatches to the main
    /// queue automatically. Results arrive asynchronously at
    /// [`crate::App::on_remote_notification_token`].
    pub fn register_remote_notifications() {
        if MainThreadMarker::new().is_some() {
            register_remote_notifications_on_main();
        } else {
            main_queue::on_main(register_remote_notifications_on_main);
        }
    }

    fn register_remote_notifications_on_main() {
        // SAFETY: called on UIKit's main thread inside an autorelease pool;
        // `UIApplication.sharedApplication.registerForRemoteNotifications` takes no arguments and
        // returns void.
        autoreleasepool(|_| unsafe {
            let Some(app_cls) = AnyClass::get(c"UIApplication") else {
                return;
            };
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if app.is_null() {
                return;
            }
            let _: () = msg_send![app, registerForRemoteNotifications];
        });
    }

    /// Forwards an APNs device token or registration error from a custom UIKit / SwiftUI host
    /// embedding a `RuneView` into [`crate::App::on_remote_notification_token`].
    ///
    /// Returns `true` if the result was delivered to a listening app or buffered before launch
    /// settled.
    pub fn handle_remote_notification_token(result: Result<Vec<u8>, String>) -> bool {
        remote_notification::try_receive_token(result)
    }

    /// Forwards a background / silent remote notification (`userInfo` serialized as JSON) from a
    /// custom UIKit / SwiftUI host embedding a `RuneView` into
    /// [`crate::App::on_remote_notification`].
    ///
    /// Returns `true` if delivered or buffered before launch settled. When rejected (`false`),
    /// `completion` runs synchronously with [`RemoteNotificationFetchResult::NoData`].
    pub fn handle_remote_notification(
        user_info_json: String,
        completion: impl FnOnce(RemoteNotificationFetchResult) + Send + 'static,
    ) -> bool {
        remote_notification::try_receive_notification(
            user_info_json,
            RemoteNotificationCompletion::new(completion),
        )
    }

    /// Converts an Objective-C object to its `[obj description]` string.
    fn object_description(obj: &AnyObject) -> String {
        if let Some(s) = obj.downcast_ref::<NSString>() {
            return s.to_string();
        }
        obj.downcast_ref::<NSObject>()
            .and_then(|ns_obj| ns_obj.description().downcast::<NSString>().ok())
            .map(|s| s.to_string())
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

    /// Depth-capped fallback writer for `NSDictionary` trees containing non-JSON Foundation
    /// values (such as `NSDate`, `NSData`, or `NSURL`) rejected by `NSJSONSerialization`.
    fn write_ns_object_json(obj: &AnyObject, depth: usize, out: &mut String) {
        use std::fmt::Write as _;
        if depth >= MAX_JSON_DEPTH || obj.downcast_ref::<NSNull>().is_some() {
            out.push_str("null");
            return;
        }
        if let Some(s) = obj.downcast_ref::<NSString>() {
            push_json_str(out, &s.to_string());
            return;
        }
        if let Some(num) = obj.downcast_ref::<NSNumber>() {
            let yes_num = NSNumber::numberWithBool(true);
            if ptr::eq(num, &*yes_num) {
                out.push_str("true");
                return;
            }
            let no_num = NSNumber::numberWithBool(false);
            if ptr::eq(num, &*no_num) {
                out.push_str("false");
                return;
            }
            // SAFETY: `NSValue::objCType` returns a non-null, NUL-terminated C type-encoding
            // string valid for the lifetime of `num`.
            let tag = unsafe { CStr::from_ptr(num.objCType().as_ptr()) }
                .to_bytes()
                .first()
                .copied()
                .unwrap_or(0);
            match tag {
                b'B' => out.push_str(if num.boolValue() { "true" } else { "false" }),
                b'c' | b's' | b'i' | b'l' | b'q' => {
                    write!(out, "{}", num.longLongValue()).ok();
                }
                b'C' | b'S' | b'I' | b'L' | b'Q' => {
                    write!(out, "{}", num.unsignedLongLongValue()).ok();
                }
                _ => {
                    let v = num.doubleValue();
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
        if let Some(arr) = obj.downcast_ref::<NSArray>() {
            let count = arr.count();
            out.push('[');
            for idx in 0..count {
                if idx > 0 {
                    out.push(',');
                }
                let item = arr.objectAtIndex(idx);
                write_ns_object_json(&item, depth + 1, out);
            }
            out.push(']');
            return;
        }
        if let Some(dict) = obj.downcast_ref::<NSDictionary>() {
            let keys = dict.allKeys();
            let mut entries = std::collections::BTreeMap::new();
            for idx in 0..keys.count() {
                let key = keys.objectAtIndex(idx);
                entries.insert(object_description(&key), idx);
            }
            out.push('{');
            for (pos, (key_str, idx)) in entries.into_iter().enumerate() {
                if pos > 0 {
                    out.push(',');
                }
                push_json_str(out, &key_str);
                out.push(':');
                let key = keys.objectAtIndex(idx);
                match dict.objectForKey(&key) {
                    Some(v) => write_ns_object_json(&v, depth + 1, out),
                    None => out.push_str("null"),
                }
            }
            out.push('}');
            return;
        }
        push_json_str(out, &object_description(obj));
    }

    /// Serializes UIKit's `userInfo` `NSDictionary` to a JSON string.
    ///
    /// Uses `NSJSONSerialization` when `isValidJSONObject:` accepts the dictionary (covering all
    /// standard APNs payloads without throwing an Objective-C exception) and falls back to a
    /// depth-capped recursive Foundation-to-JSON conversion otherwise.
    fn user_info_to_json(user_info: &AnyObject) -> String {
        // SAFETY: `user_info` is a live Foundation object; `isValidJSONObject:` is checked before
        // `dataWithJSONObject:options:error:` so Foundation never throws
        // `NSInvalidArgumentException`.
        let serialized = unsafe {
            NSJSONSerialization::isValidJSONObject(user_info)
                .then(|| {
                    NSJSONSerialization::dataWithJSONObject_options_error(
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
        if user_info.downcast_ref::<NSDictionary>().is_none() {
            return EMPTY_PAYLOAD_JSON.to_owned();
        }
        let mut out = String::with_capacity(128);
        write_ns_object_json(user_info, 0, &mut out);
        out
    }

    /// Wraps UIKit's `void (^)(UIBackgroundFetchResult)` block in a linear, `Send + Sync`
    /// [`RemoteNotificationCompletion`] whose invocation and release always execute on UIKit's
    /// main thread.
    ///
    /// # Safety
    /// `completion_handler` must be null or a valid Objective-C block pointer matching
    /// `void (^)(UIBackgroundFetchResult)`.
    unsafe fn wrap_fetch_completion(
        completion_handler: *mut Block<dyn Fn(usize)>,
    ) -> RemoteNotificationCompletion {
        if completion_handler.is_null() {
            return RemoteNotificationCompletion::noop();
        }
        // SAFETY: caller guarantees `completion_handler` is a valid block matching
        // `void (^)(NSUInteger)`; `RcBlock::copy` promotes stack blocks to the heap (+1 retain).
        let Some(copied) = (unsafe { RcBlock::copy(completion_handler) }) else {
            return RemoteNotificationCompletion::noop();
        };
        let send_block = SendFetchBlock(copied);
        RemoteNotificationCompletion::new(move |result| {
            let raw = result.to_raw_uikit();
            if MainThreadMarker::new().is_some() {
                let caught = catch_unwind(AssertUnwindSafe(move || {
                    send_block.call(raw);
                }));
                if caught.is_err() {
                    eprintln!("rune: remote notification fetchCompletionHandler panicked");
                }
            } else {
                main_queue::on_main(move || {
                    send_block.call(raw);
                });
            }
        })
    }

    /// Bridge for `RuneIosAppDelegate::application:didRegisterForRemoteNotificationsWithDeviceToken:`.
    ///
    /// # Safety
    /// `device_token` must be null or a live `NSData *` passed by UIKit on the main thread.
    pub(in crate::platform::ios) unsafe fn did_register_device_token(device_token: *mut AnyObject) {
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let bytes = autoreleasepool(|_| {
                // SAFETY: caller guarantees `device_token` is null or a live `NSData *` on the
                // main thread, valid for this autorelease pool.
                unsafe { device_token.as_ref() }
                    .and_then(|obj| obj.downcast_ref::<NSData>())
                    .map(NSData::to_vec)
                    .unwrap_or_default()
            });
            let _accepted = remote_notification::try_receive_token(Ok(bytes));
        }));
        if caught.is_err() {
            eprintln!("rune: didRegisterForRemoteNotificationsWithDeviceToken panicked");
        }
    }

    /// Bridge for `RuneIosAppDelegate::application:didFailToRegisterForRemoteNotificationsWithError:`.
    ///
    /// # Safety
    /// `error` must be null or a live `NSError *` passed by UIKit on the main thread.
    pub(in crate::platform::ios) unsafe fn did_fail_to_register(error: *mut AnyObject) {
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let message = autoreleasepool(|_| {
                // SAFETY: caller guarantees `error` is null or a live `NSError *` on the main
                // thread, valid for this autorelease pool.
                let desc = unsafe { error.as_ref() }
                    .and_then(|obj| obj.downcast_ref::<NSError>())
                    .map(|err| err.localizedDescription().to_string());
                normalize_error_message(desc.as_deref())
            });
            let _accepted = remote_notification::try_receive_token(Err(message));
        }));
        if caught.is_err() {
            eprintln!("rune: didFailToRegisterForRemoteNotificationsWithError panicked");
        }
    }

    /// Bridge for `RuneIosAppDelegate::application:didReceiveRemoteNotification:fetchCompletionHandler:`.
    ///
    /// # Safety
    /// `user_info` must be null or a live `NSDictionary *` and `completion_handler` must be null or
    /// a valid Objective-C block matching `void (^)(UIBackgroundFetchResult)` on the main thread.
    pub(in crate::platform::ios) unsafe fn did_receive_remote_notification(
        user_info: *mut AnyObject,
        completion_handler: *mut Block<dyn Fn(usize)>,
    ) {
        // Wrap the completion block before entering `catch_unwind` so even a panic during payload
        // serialization drops the token and notifies UIKit with `NoData` once.
        // SAFETY: caller guarantees `completion_handler` matches the UIKit block ABI (or is null).
        let completion = unsafe { wrap_fetch_completion(completion_handler) };
        let caught = catch_unwind(AssertUnwindSafe(move || {
            let payload_json = autoreleasepool(|_| {
                // SAFETY: caller guarantees `user_info` is null or a live `NSDictionary *` on the
                // main thread, valid for this autorelease pool.
                unsafe { user_info.as_ref() }
                    .map_or_else(|| EMPTY_PAYLOAD_JSON.to_owned(), user_info_to_json)
            });
            let _accepted = remote_notification::try_receive_notification(payload_json, completion);
        }));
        if caught.is_err() {
            eprintln!("rune: didReceiveRemoteNotification panicked");
        }
    }
}

#[cfg(target_os = "ios")]
pub use native::{
    handle_remote_notification, handle_remote_notification_token, register_remote_notifications,
};
#[cfg(target_os = "ios")]
pub(super) use native::{
    did_fail_to_register, did_receive_remote_notification, did_register_device_token,
};