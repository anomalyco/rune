//! Remote (APNs) notification registration requests on iOS and macOS.

#![forbid(unsafe_code)]

use crate::Tx;

/// Remote-notification registration action queued by [`Tx::register_remote_notifications`] or
/// [`Tx::unregister_remote_notifications`]. When both are called in one transaction, the last call
/// wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RemoteNotificationRequest {
    /// Register via `UIApplication` / `NSApplication` `registerForRemoteNotifications`.
    Register,
    /// Unregister via `UIApplication` / `NSApplication` `unregisterForRemoteNotifications`.
    Unregister,
}

impl Tx {
    /// iOS and macOS: asks UIKit or AppKit to register for remote (APNs) notifications via
    /// `UIApplication` / `NSApplication` `registerForRemoteNotifications` once this handler's
    /// transaction commits.
    ///
    /// The resulting device token or error arrives asynchronously at
    /// [`App::on_remote_notification_token`](crate::App::on_remote_notification_token). If both
    /// this and [`Self::unregister_remote_notifications`] are called in one transaction, the last
    /// call wins. On iOS, apps can also call `rune::ios::register_remote_notifications()` directly
    /// outside a transaction (for example inside `App::on_ready`). Safe no-op on other platforms
    /// and in headless runs.
    pub fn register_remote_notifications(&mut self) {
        self.cold_mut().remote_notifications = Some(RemoteNotificationRequest::Register);
    }

    /// iOS and macOS: asks UIKit or AppKit to unregister from remote (APNs) notifications via
    /// `UIApplication` / `NSApplication` `unregisterForRemoteNotifications` once this handler's
    /// transaction commits.
    ///
    /// If both this and [`Self::register_remote_notifications`] are called in one transaction, the
    /// last call wins. On iOS, apps can also call `rune::ios::unregister_remote_notifications()`
    /// directly outside a transaction. Safe no-op on other platforms and in headless runs.
    pub fn unregister_remote_notifications(&mut self) {
        self.cold_mut().remote_notifications = Some(RemoteNotificationRequest::Unregister);
    }
}
