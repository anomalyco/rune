//! Cross-platform network reachability snapshot types ([`NetworkStatus`] and [`NetworkKind`]).
//!
//! Pure data primitives with no OS or windowing dependencies; platform monitors in `rune` populate
//! them and deliver transitions to [`Cx::network_status`] and [`App::on_network_change`].

/// Primary network transport reported by the operating system or browser.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NetworkKind {
    /// Connectivity transport could not be determined or the platform does not report one.
    #[default]
    Unknown,
    /// No usable network path is available.
    Offline,
    /// Wireless LAN (Wi-Fi).
    Wifi,
    /// Cellular / mobile broadband (LTE, 5G, etc.).
    Cellular,
    /// Wired network (Ethernet).
    Wired,
    /// Another active network transport (for example VPN tunnel, Bluetooth, or USB tethering).
    Other,
}

/// Snapshot of the host's current network reachability and path characteristics.
///
/// Returned by `Cx::network_status` and `Runtime::network_status`, and delivered on state
/// transitions to `App::on_network_change`.
///
/// Every value constructed via [`Self::new`], [`Self::online_with`], or [`Self::sanitized`]
/// preserves two canonical invariants:
/// - When `online` is `false`, `expensive` and `constrained` are `false` and `kind` is
///   [`NetworkKind::Offline`].
/// - When `online` is `true`, `kind` is never [`NetworkKind::Offline`] (normalized to
///   [`NetworkKind::Unknown`]).
///
/// ```
/// use rune_core::{NetworkKind, NetworkStatus};
///
/// assert_eq!(NetworkStatus::default(), NetworkStatus::UNKNOWN);
/// assert!(NetworkStatus::UNKNOWN.is_online());
/// assert!(NetworkStatus::OFFLINE.is_offline());
///
/// let cell = NetworkStatus::new(true, true, false, NetworkKind::Cellular);
/// assert!(cell.is_online());
/// assert!(cell.is_metered());
/// assert_eq!(cell.kind, NetworkKind::Cellular);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct NetworkStatus {
    /// Whether the OS or browser currently reports a usable network path.
    pub online: bool,
    /// Whether the active path is considered expensive or metered (for example cellular,
    /// personal hotspot, metered Wi-Fi, or Windows fixed/variable cost connections).
    pub expensive: bool,
    /// Whether the active path is data-constrained (for example Apple Low Data Mode, Android
    /// Data Saver, Windows over/approaching data limit, or browser `navigator.connection.saveData`).
    pub constrained: bool,
    /// Primary transport kind of the active path ([`NetworkKind::Offline`] when `!online`).
    pub kind: NetworkKind,
}

impl Default for NetworkStatus {
    #[inline]
    fn default() -> Self {
        Self::UNKNOWN
    }
}

impl NetworkStatus {
    /// Optimistic default before a platform monitor reports or on targets without a probe
    /// (`online: true`, `expensive: false`, `constrained: false`, `kind: NetworkKind::Unknown`).
    pub const UNKNOWN: Self = Self {
        online: true,
        expensive: false,
        constrained: false,
        kind: NetworkKind::Unknown,
    };

    /// Canonical offline status (`online: false`, `expensive: false`, `constrained: false`,
    /// `kind: NetworkKind::Offline`).
    pub const OFFLINE: Self = Self {
        online: false,
        expensive: false,
        constrained: false,
        kind: NetworkKind::Offline,
    };

    /// Creates a sanitized [`NetworkStatus`].
    ///
    /// When `online` is `false`, returns [`Self::OFFLINE`]. When `online` is `true` and `kind` is
    /// [`NetworkKind::Offline`], normalizes `kind` to [`NetworkKind::Unknown`].
    #[inline]
    pub const fn new(online: bool, expensive: bool, constrained: bool, kind: NetworkKind) -> Self {
        Self {
            online,
            expensive,
            constrained,
            kind,
        }
        .sanitized()
    }

    /// Creates an online, unmetered, unconstrained [`NetworkStatus`] for `kind`
    /// (`NetworkKind::Offline` normalizes to [`NetworkKind::Unknown`]).
    #[inline]
    pub const fn online_with(kind: NetworkKind) -> Self {
        Self::new(true, false, false, kind)
    }

    /// Returns a canonical copy of `self` enforcing offline/kind consistency.
    #[inline]
    pub const fn sanitized(self) -> Self {
        if !self.online {
            return Self::OFFLINE;
        }
        let kind = match self.kind {
            NetworkKind::Offline => NetworkKind::Unknown,
            other => other,
        };
        Self {
            online: true,
            expensive: self.expensive,
            constrained: self.constrained,
            kind,
        }
    }

    /// Whether a usable network path is currently available.
    #[inline]
    pub const fn is_online(self) -> bool {
        self.online
    }

    /// Whether no usable network path is currently available.
    #[inline]
    pub const fn is_offline(self) -> bool {
        !self.online
    }

    /// Whether the active path is either expensive/metered or data-constrained.
    #[inline]
    pub const fn is_metered(self) -> bool {
        self.expensive || self.constrained
    }
}

#[cfg(test)]
mod tests {
    use super::{NetworkKind, NetworkStatus};

    #[test]
    fn default_and_constants_have_expected_fields() {
        assert_eq!(NetworkStatus::default(), NetworkStatus::UNKNOWN);
        assert!(NetworkStatus::UNKNOWN.is_online());
        assert!(!NetworkStatus::UNKNOWN.is_offline());
        assert!(!NetworkStatus::UNKNOWN.is_metered());
        assert_eq!(NetworkStatus::UNKNOWN.kind, NetworkKind::Unknown);

        assert!(!NetworkStatus::OFFLINE.is_online());
        assert!(NetworkStatus::OFFLINE.is_offline());
        assert!(!NetworkStatus::OFFLINE.is_metered());
        assert_eq!(NetworkStatus::OFFLINE.kind, NetworkKind::Offline);
    }

    #[test]
    fn sanitize_enforces_offline_and_online_invariants() {
        let dirty_offline = NetworkStatus {
            online: false,
            expensive: true,
            constrained: true,
            kind: NetworkKind::Wifi,
        };
        assert_eq!(dirty_offline.sanitized(), NetworkStatus::OFFLINE);
        assert_eq!(
            NetworkStatus::new(false, true, true, NetworkKind::Cellular),
            NetworkStatus::OFFLINE
        );

        let dirty_online = NetworkStatus {
            online: true,
            expensive: true,
            constrained: false,
            kind: NetworkKind::Offline,
        };
        assert_eq!(
            dirty_online.sanitized(),
            NetworkStatus {
                online: true,
                expensive: true,
                constrained: false,
                kind: NetworkKind::Unknown,
            }
        );

        let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
        assert!(wifi.is_online());
        assert!(!wifi.is_metered());
        assert_eq!(wifi.kind, NetworkKind::Wifi);

        let constrained = NetworkStatus::new(true, false, true, NetworkKind::Wifi);
        assert!(constrained.is_metered());
        assert!(!constrained.expensive);
        assert!(constrained.constrained);
    }
}
