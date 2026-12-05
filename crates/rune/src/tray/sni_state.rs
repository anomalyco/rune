//! Pure host-visibility rule and state machine for the Linux StatusNotifierItem backend
//! (`sni.rs`).
//!
//! Kept free of D-Bus handles so every transition compiles and runs under unit tests on all
//! platforms.

/// Pure StatusNotifierItem host-visibility rule: the icon is shown if and only if
/// `org.kde.StatusNotifierWatcher` is currently owned on the session bus and reports at least
/// one registered host (`IsStatusNotifierHostRegistered == true`).
pub(super) fn host_shown_from_state(watcher_on_bus: bool, host_registered: bool) -> bool {
    watcher_on_bus && host_registered
}

/// Lifecycle state of the Linux `org.kde.StatusNotifierWatcher` host-visibility probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HostState {
    /// Initial watcher registration and `IsStatusNotifierHostRegistered` query have not resolved
    /// yet.
    #[default]
    Unknown,
    /// Resolved visibility reported via [`super::Tray::host_shown`].
    Resolved(bool),
}

/// Inputs advancing [`HostState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostInput {
    /// No service owns `org.kde.StatusNotifierWatcher` on the session bus (initially or after
    /// `NameOwnerChanged` with an empty `new_owner`).
    WatcherAbsent,
    /// `org.kde.StatusNotifierWatcher` is owned on the bus and `IsStatusNotifierHostRegistered`
    /// evaluated to `host_registered`.
    WatcherQueried { host_registered: bool },
    /// `org.kde.StatusNotifierWatcher` emitted `StatusNotifierHostRegistered`.
    HostRegistered,
    /// `org.kde.StatusNotifierWatcher` emitted `StatusNotifierHostUnregistered` and re-querying
    /// `IsStatusNotifierHostRegistered` did not succeed.
    HostUnregistered,
}

impl HostState {
    /// Returns the resolved visibility, or `None` while the initial probe is still pending.
    pub(super) fn host_shown(self) -> Option<bool> {
        match self {
            Self::Unknown => None,
            Self::Resolved(shown) => Some(shown),
        }
    }

    /// Applies `input` and returns `Some(shown)` only when the resolved `Option<bool>` changes
    /// (including the first `None -> Some(shown)` transition).
    pub(super) fn apply(&mut self, input: HostInput) -> Option<bool> {
        let shown = match input {
            HostInput::WatcherAbsent => host_shown_from_state(false, false),
            HostInput::WatcherQueried { host_registered } => {
                host_shown_from_state(true, host_registered)
            }
            HostInput::HostRegistered => host_shown_from_state(true, true),
            HostInput::HostUnregistered => host_shown_from_state(true, false),
        };
        let next = Self::Resolved(shown);
        if *self == next {
            None
        } else {
            *self = next;
            Some(shown)
        }
    }
}

/// Classifies an `org.freedesktop.DBus.NameOwnerChanged` `(name, old_owner, new_owner)` signal.
///
/// Returns `Some(true)` when a non-empty owner holds `expected`, `Some(false)` when `expected`
/// lost its owner, or `None` when `name` refers to a different bus name.
pub(super) fn classify_watcher_owner_change(
    name: &str,
    new_owner: &str,
    expected: &str,
) -> Option<bool> {
    (name == expected).then_some(!new_owner.is_empty())
}

#[cfg(test)]
#[path = "sni_state_tests.rs"]
mod tests;
