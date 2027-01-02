//! iOS APNs remote-notification registration (`registerForRemoteNotifications` /
//! `unregisterForRemoteNotifications`) and `UIApplicationDelegate` callback bridges for device
//! tokens, registration failures, and background / silent push payloads
//! (`application:didReceiveRemoteNotification:fetchCompletionHandler:`).
//!
//! `UNUserNotificationCenter.delegate` is intentionally left untouched so apps (or a separate
//! `rune-notify` iOS backend) own it freely.

#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use crate::app::remote_notification::apple::{
    EMPTY_PAYLOAD_JSON, FALLBACK_ERROR_MESSAGE, normalize_error_message, normalize_payload_json,
};

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod native {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use rune_objc::foundation::NSThread;
    use rune_objc::{AnyObject, Block, RcBlock, autoreleasepool, lookup_class, msg_send};

    use crate::app::remote_notification::{
        self, RemoteNotificationCompletion, RemoteNotificationFetchResult, apple,
    };
    use crate::platform::main_queue;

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
        if NSThread::is_main_thread() {
            register_remote_notifications_on_main();
        } else {
            main_queue::on_main(register_remote_notifications_on_main);
        }
    }

    fn register_remote_notifications_on_main() {
        // SAFETY: called on UIKit's main thread inside an autorelease pool;
        // `UIApplication.sharedApplication.registerForRemoteNotifications` takes no arguments and
        // returns void.
        autoreleasepool(|| unsafe {
            let Some(app_cls) = lookup_class(c"UIApplication") else {
                return;
            };
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if app.is_null() {
                return;
            }
            let _: () = msg_send![app, registerForRemoteNotifications];
        });
    }

    /// Unregisters from APNs remote notifications via
    /// `UIApplication.sharedApplication.unregisterForRemoteNotifications`.
    ///
    /// Safe to call from any thread: if called off UIKit's main thread, dispatches to the main
    /// queue automatically.
    pub fn unregister_remote_notifications() {
        if NSThread::is_main_thread() {
            unregister_remote_notifications_on_main();
        } else {
            main_queue::on_main(unregister_remote_notifications_on_main);
        }
    }

    fn unregister_remote_notifications_on_main() {
        // SAFETY: called on UIKit's main thread inside an autorelease pool;
        // `UIApplication.sharedApplication.unregisterForRemoteNotifications` takes no arguments and
        // returns void.
        autoreleasepool(|| unsafe {
            let Some(app_cls) = lookup_class(c"UIApplication") else {
                return;
            };
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if app.is_null() {
                return;
            }
            let _: () = msg_send![app, unregisterForRemoteNotifications];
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
            if NSThread::is_main_thread() {
                let caught = catch_unwind(AssertUnwindSafe(move || {
                    send_block.call(raw);
                }));
                if caught.is_err() {
                    rune_core::eprintln_lossy!("rune: remote notification fetchCompletionHandler panicked");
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
        // SAFETY: caller guarantees `device_token` is null or a live `NSData *` on the main thread.
        apple::did_register_device_token(unsafe { device_token.as_ref() });
    }

    /// Bridge for `RuneIosAppDelegate::application:didFailToRegisterForRemoteNotificationsWithError:`.
    ///
    /// # Safety
    /// `error` must be null or a live `NSError *` passed by UIKit on the main thread.
    pub(in crate::platform::ios) unsafe fn did_fail_to_register(error: *mut AnyObject) {
        // SAFETY: caller guarantees `error` is null or a live `NSError *` on the main thread.
        apple::did_fail_to_register(unsafe { error.as_ref() });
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
        // SAFETY: caller guarantees `user_info` is null or a live `NSDictionary *` on the main thread.
        apple::did_receive_remote_notification(unsafe { user_info.as_ref() }, completion);
    }
}

#[cfg(target_os = "ios")]
pub(super) use native::{
    did_fail_to_register, did_receive_remote_notification, did_register_device_token,
};
#[cfg(target_os = "ios")]
pub use native::{
    handle_remote_notification, handle_remote_notification_token, register_remote_notifications,
    unregister_remote_notifications,
};
