//! The system's notification permission for this app (`permission`, `request_permission`).

/// Whether the system allows this app to deliver notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Permission {
    /// Notifications are allowed (macOS `Authorized` / `Ephemeral`, Windows `Enabled`, Linux
    /// with an active notification backend).
    Allowed,
    /// Notifications are allowed quietly, delivered to Notification Center without banners or
    /// sound (macOS `Provisional`).
    Provisional,
    /// The user has not been asked yet (macOS `NotDetermined`); call
    /// [`request_permission`](crate::request_permission) to ask without posting a notification.
    NotDetermined,
    /// Notifications are turned off or explicitly blocked (macOS `Denied`; Windows
    /// `DisabledForApplication`, `DisabledForUser`, `DisabledByGroupPolicy`, or
    /// `DisabledByManifest`; Linux D-Bus `AccessDenied` / `InteractiveAuthorizationRequired` or
    /// portal `NotAllowed`).
    Denied,
    /// This process cannot check or post notifications (not a `.app` bundle on macOS, not
    /// registered or adopted on Windows, no notification server on Linux, or an unsupported
    /// platform).
    Unavailable,
}

impl Permission {
    /// Whether notifications can be delivered (`Allowed` or `Provisional`).
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed | Self::Provisional)
    }
}

/// Maps Apple's `UNAuthorizationStatus` (`NSInteger`) to [`Permission`].
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) fn permission_from_un_authorization_status(status: isize) -> Permission {
    match status {
        0 => Permission::NotDetermined,
        1 => Permission::Denied,
        2 | 4 => Permission::Allowed,
        3 => Permission::Provisional,
        _ => Permission::Unavailable,
    }
}
