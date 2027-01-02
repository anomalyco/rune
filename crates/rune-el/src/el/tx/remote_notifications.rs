//! Apple APNs remote-notification registration and unregistration requests
//! (`registerForRemoteNotifications` / `unregisterForRemoteNotifications` on iOS and macOS).

#![forbid(unsafe_code)]

use crate::Tx;

/// What a handler asked of Apple remote (APNs) notification registration
/// ([`Tx::register_remote_notifications`], [`Tx::unregister_remote_notifications`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RemoteNotificationsRequest {
    Register,
    Unregister,
}

impl Tx {
    /// iOS and macOS: asks UIKit or AppKit to register for remote (APNs) notifications via
    /// `UIApplication` / `NSApplication` `registerForRemoteNotifications` once this handler's
    /// transaction commits.
    ///
    /// The resulting device token or error arrives asynchronously at
    /// [`App::on_remote_notification_token`](crate::App::on_remote_notification_token). On iOS,
    /// apps can also call `rune::ios::register_remote_notifications()` directly outside a
    /// transaction (for example inside `App::on_ready`). If both `register_remote_notifications`
    /// and [`Self::unregister_remote_notifications`] are called in one transaction, the last call
    /// wins. Safe no-op on other platforms and in headless runs.
    pub fn register_remote_notifications(&mut self) {
        self.cold_mut().remote_notifications = Some(RemoteNotificationsRequest::Register);
    }

    /// iOS and macOS: asks UIKit or AppKit to unregister from remote (APNs) notifications via
    /// `UIApplication` / `NSApplication` `unregisterForRemoteNotifications` once this handler's
    /// transaction commits.
    ///
    /// On iOS, apps can also call `rune::ios::unregister_remote_notifications()` directly outside a
    /// transaction. If both [`Self::register_remote_notifications`] and
    /// `unregister_remote_notifications` are called in one transaction, the last call wins. Safe
    /// no-op on other platforms and in headless runs.
    pub fn unregister_remote_notifications(&mut self) {
        self.cold_mut().remote_notifications = Some(RemoteNotificationsRequest::Unregister);
    }
}
