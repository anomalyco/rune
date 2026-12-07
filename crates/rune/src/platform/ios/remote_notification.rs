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
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn normalize_payload_json(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return EMPTY_PAYLOAD_JSON.to_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) if !text.is_empty() => text.to_owned(),
        _ => EMPTY_PAYLOAD_JSON.to_owned(),
    }
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod native {
    use std::ffi::{CStr, c_char, c_void};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;

    use block2::{Block, RcBlock};
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_foundation::NSString;

    use crate::app::remote_notification::{
        self, RemoteNotificationCompletion, RemoteNotificationFetchResult,
    };
    use crate::platform::main_queue;

    use super::{EMPTY_PAYLOAD_JSON, normalize_error_message, normalize_payload_json};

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

    /// Copies the bytes of an `NSData *` into a `Vec<u8>`.
    ///
    /// # Safety
    /// `data` must be null or a live `NSData *` valid for the current autorelease pool.
    unsafe fn nsdata_to_vec(data: *mut AnyObject) -> Vec<u8> {
        if data.is_null() {
            return Vec::new();
        }
        // SAFETY: caller guarantees `data` is a live `NSData *`; `bytes` returns `const void *`
        // (`*const c_void`) readable for `length` bytes when `length > 0`.
        unsafe {
            let len: usize = msg_send![data, length];
            if len == 0 {
                return Vec::new();
            }
            let ptr: *const c_void = msg_send![data, bytes];
            if ptr.is_null() {
                return Vec::new();
            }
            std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec()
        }
    }

    /// Extracts a non-empty error string from an `NSError *`.
    ///
    /// # Safety
    /// `error` must be null or a live `NSError *` valid for the current autorelease pool.
    unsafe fn nserror_to_string(error: *mut AnyObject) -> String {
        if error.is_null() {
            return normalize_error_message(None);
        }
        // SAFETY: caller guarantees `error` is a live `NSError *` inside an autorelease pool.
        let desc: Option<String> = unsafe {
            let raw: *mut NSString = msg_send![error, localizedDescription];
            raw.as_ref().map(ToString::to_string)
        };
        normalize_error_message(desc.as_deref())
    }

    /// Converts an Objective-C object to its `[obj description]` string.
    ///
    /// # Safety
    /// `obj` must be non-null and a live Objective-C object valid for the current autorelease pool.
    unsafe fn object_description(obj: *mut AnyObject) -> String {
        // SAFETY: caller guarantees `obj` is a live Objective-C object inside an autorelease pool.
        unsafe {
            let raw: *mut NSString = msg_send![obj, description];
            raw.as_ref().map(ToString::to_string).unwrap_or_default()
        }
    }

    /// Depth-capped fallback converter for `NSDictionary` trees containing non-JSON Foundation
    /// values (such as `NSDate`, `NSData`, or `NSURL`) rejected by `NSJSONSerialization`.
    ///
    /// # Safety
    /// `obj` must be null or a live Foundation object valid for the current autorelease pool.
    unsafe fn ns_object_to_json_value(obj: *mut AnyObject, depth: usize) -> serde_json::Value {
        if obj.is_null() || depth >= MAX_JSON_DEPTH {
            return serde_json::Value::Null;
        }
        // SAFETY: caller guarantees `obj` is a live Foundation object inside an autorelease pool;
        // every typed message is guarded by `isKindOfClass:`.
        unsafe {
            if let Some(null_cls) = AnyClass::get(c"NSNull") {
                let is_null: Bool = msg_send![obj, isKindOfClass: null_cls];
                if is_null.as_bool() {
                    return serde_json::Value::Null;
                }
            }
            if let Some(str_cls) = AnyClass::get(c"NSString") {
                let is_str: Bool = msg_send![obj, isKindOfClass: str_cls];
                if is_str.as_bool() {
                    let s: &NSString = &*obj.cast::<NSString>();
                    return serde_json::Value::String(s.to_string());
                }
            }
            if let Some(num_cls) = AnyClass::get(c"NSNumber") {
                let is_num: Bool = msg_send![obj, isKindOfClass: num_cls];
                if is_num.as_bool() {
                    let yes_num: *mut AnyObject = msg_send![num_cls, numberWithBool: Bool::YES];
                    if obj == yes_num {
                        return serde_json::Value::Bool(true);
                    }
                    let no_num: *mut AnyObject = msg_send![num_cls, numberWithBool: Bool::NO];
                    if obj == no_num {
                        return serde_json::Value::Bool(false);
                    }
                    let raw_type: *const c_char = msg_send![obj, objCType];
                    let tag = if raw_type.is_null() {
                        0
                    } else {
                        CStr::from_ptr(raw_type).to_bytes().first().copied().unwrap_or(0)
                    };
                    return match tag {
                        b'B' => {
                            let b: Bool = msg_send![obj, boolValue];
                            serde_json::Value::Bool(b.as_bool())
                        }
                        b'c' | b's' | b'i' | b'l' | b'q' => {
                            let n: i64 = msg_send![obj, longLongValue];
                            serde_json::Value::from(n)
                        }
                        b'C' | b'S' | b'I' | b'L' | b'Q' => {
                            let u: u64 = msg_send![obj, unsignedLongLongValue];
                            serde_json::Value::from(u)
                        }
                        _ => {
                            let f: f64 = msg_send![obj, doubleValue];
                            serde_json::Number::from_f64(f)
                                .map_or(serde_json::Value::Null, serde_json::Value::Number)
                        }
                    };
                }
            }
            if let Some(arr_cls) = AnyClass::get(c"NSArray") {
                let is_arr: Bool = msg_send![obj, isKindOfClass: arr_cls];
                if is_arr.as_bool() {
                    let count: usize = msg_send![obj, count];
                    let mut items = Vec::with_capacity(count.min(256));
                    for idx in 0..count {
                        let item: *mut AnyObject = msg_send![obj, objectAtIndex: idx];
                        items.push(ns_object_to_json_value(item, depth + 1));
                    }
                    return serde_json::Value::Array(items);
                }
            }
            if let Some(dict_cls) = AnyClass::get(c"NSDictionary") {
                let is_dict: Bool = msg_send![obj, isKindOfClass: dict_cls];
                if is_dict.as_bool() {
                    let keys: *mut AnyObject = msg_send![obj, allKeys];
                    let mut map = serde_json::Map::new();
                    if !keys.is_null() {
                        let count: usize = msg_send![keys, count];
                        for idx in 0..count {
                            let key: *mut AnyObject = msg_send![keys, objectAtIndex: idx];
                            if key.is_null() {
                                continue;
                            }
                            let key_str = object_description(key);
                            let val: *mut AnyObject = msg_send![obj, objectForKey: key];
                            map.insert(key_str, ns_object_to_json_value(val, depth + 1));
                        }
                    }
                    return serde_json::Value::Object(map);
                }
            }
            serde_json::Value::String(object_description(obj))
        }
    }

    /// Serializes UIKit's `userInfo` `NSDictionary *` to a JSON string.
    ///
    /// Uses `NSJSONSerialization` when `isValidJSONObject:` accepts the dictionary (covering all
    /// standard APNs payloads without throwing an Objective-C exception) and falls back to a
    /// depth-capped recursive Foundation-to-JSON conversion otherwise.
    ///
    /// # Safety
    /// `user_info` must be null or a live `NSDictionary *` valid for the current autorelease pool.
    unsafe fn user_info_to_json(user_info: *mut AnyObject) -> String {
        if user_info.is_null() {
            return EMPTY_PAYLOAD_JSON.to_owned();
        }
        // SAFETY: caller guarantees `user_info` is a live `NSDictionary *` inside an autorelease
        // pool; `isValidJSONObject:` is checked before `dataWithJSONObject:options:error:` so
        // Foundation never throws `NSInvalidArgumentException`.
        unsafe {
            if let Some(json_cls) = AnyClass::get(c"NSJSONSerialization") {
                let valid: Bool = msg_send![json_cls, isValidJSONObject: user_info];
                if valid.as_bool() {
                    let data: *mut AnyObject = msg_send![
                        json_cls,
                        dataWithJSONObject: user_info,
                        options: 0usize,
                        error: ptr::null_mut::<*mut AnyObject>()
                    ];
                    if !data.is_null() {
                        let bytes = nsdata_to_vec(data);
                        return normalize_payload_json(&bytes);
                    }
                }
            }
            match ns_object_to_json_value(user_info, 0) {
                serde_json::Value::Object(map) => serde_json::Value::Object(map).to_string(),
                _ => EMPTY_PAYLOAD_JSON.to_owned(),
            }
        }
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
            // SAFETY: caller guarantees `device_token` is a live `NSData *` (or null) on the main
            // thread, read inside this autorelease pool.
            let bytes = autoreleasepool(|_| unsafe { nsdata_to_vec(device_token) });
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
            // SAFETY: caller guarantees `error` is a live `NSError *` (or null) on the main
            // thread, read inside this autorelease pool.
            let message = autoreleasepool(|_| unsafe { nserror_to_string(error) });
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
            // SAFETY: caller guarantees `user_info` is a live `NSDictionary *` (or null) on the
            // main thread, read inside this autorelease pool.
            let payload_json = autoreleasepool(|_| unsafe { user_info_to_json(user_info) });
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