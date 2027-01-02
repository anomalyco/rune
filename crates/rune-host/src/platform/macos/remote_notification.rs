//! macOS APNs remote-notification registration (`registerForRemoteNotifications` /
//! `unregisterForRemoteNotifications`) and `NSApplicationDelegate` callback wiring
//! (`didRegisterForRemoteNotificationsWithDeviceToken:`,
//! `didFailToRegisterForRemoteNotificationsWithError:`, `didReceiveRemoteNotification:`).
//!
//! `UNUserNotificationCenter.delegate` is intentionally left untouched so apps (or `rune-notify`)
//! own it freely.

#![allow(unsafe_code)]

use rune_objc::app_kit::NSApplication;
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, autoreleasepool, msg_send};

use crate::app::remote_notification::{self, RemoteNotificationCompletion, apple};

/// Requests an APNs device token via
/// `NSApplication.sharedApplication.registerForRemoteNotifications`.
///
/// Safe to call from any thread: if called off AppKit's main thread, dispatches to the main queue
/// automatically. Results arrive asynchronously at [`crate::App::on_remote_notification_token`].
#[doc(hidden)]
pub fn register_remote_notifications() {
    if NSThread::is_main_thread() {
        register_remote_notifications_on_main();
    } else {
        crate::platform::main_queue::on_main(register_remote_notifications_on_main);
    }
}

fn register_remote_notifications_on_main() {
    // SAFETY: called on AppKit's main thread inside an autorelease pool;
    // `NSApplication.sharedApplication.registerForRemoteNotifications` takes no arguments and
    // returns void.
    autoreleasepool(|| unsafe {
        let app = NSApplication::shared_application();
        let (): () = msg_send![&*app, registerForRemoteNotifications];
    });
}

/// Unregisters from APNs remote notifications via
/// `NSApplication.sharedApplication.unregisterForRemoteNotifications`.
///
/// Safe to call from any thread: if called off AppKit's main thread, dispatches to the main queue
/// automatically.
#[doc(hidden)]
pub fn unregister_remote_notifications() {
    if NSThread::is_main_thread() {
        unregister_remote_notifications_on_main();
    } else {
        crate::platform::main_queue::on_main(unregister_remote_notifications_on_main);
    }
}

fn unregister_remote_notifications_on_main() {
    // SAFETY: called on AppKit's main thread inside an autorelease pool;
    // `NSApplication.sharedApplication.unregisterForRemoteNotifications` takes no arguments and
    // returns void.
    autoreleasepool(|| unsafe {
        let app = NSApplication::shared_application();
        let (): () = msg_send![&*app, unregisterForRemoteNotifications];
    });
}

fn on_did_register(device_token: Option<&AnyObject>) {
    apple::did_register_device_token(device_token);
}

fn on_did_fail(error: Option<&AnyObject>) {
    apple::did_fail_to_register(error);
}

fn on_did_receive(user_info: Option<&AnyObject>) {
    // AppKit's `application:didReceiveRemoteNotification:` has no fetch-completion handler block.
    apple::did_receive_remote_notification(user_info, RemoteNotificationCompletion::noop());
}

/// Scope guard that installs `RuneApplicationDelegate`'s remote-notification hooks for a live
/// macOS event-loop run and clears them (settling any unconsumed launch buffers) on drop.
pub(crate) struct RemoteNotificationGuard {
    installed: bool,
}

impl Drop for RemoteNotificationGuard {
    fn drop(&mut self) {
        if self.installed {
            let _cleared =
                winit::platform::macos::set_remote_notification_handlers(None, None, None);
        }
        remote_notification::settle();
    }
}

/// Installs the macOS `RuneApplicationDelegate` remote-notification hooks on the main thread.
pub(crate) fn install_guard() -> RemoteNotificationGuard {
    let installed = winit::platform::macos::set_remote_notification_handlers(
        Some(on_did_register),
        Some(on_did_fail),
        Some(on_did_receive),
    );
    RemoteNotificationGuard { installed }
}
