//! Tracked per-window system shortcut inhibition status ([`Cx::shortcuts_inhibit_status`],
//! [`Runtime::inhibits_shortcuts`](crate::Runtime::inhibits_shortcuts),
//! [`Runtime::shortcuts_inhibit_status`](crate::Runtime::shortcuts_inhibit_status), and
//! [`Runtime::set_shortcuts_inhibit_status`](crate::Runtime::set_shortcuts_inhibit_status)).

use super::*;
use crate::ShortcutsInhibitStatus;

impl CxCore {
    /// Current per-window [`ShortcutsInhibitStatus`], recording a lazy read for the view and
    /// any enclosing `memo` / `region` scope.
    #[inline]
    pub(crate) fn shortcuts_inhibit_status(&self) -> ShortcutsInhibitStatus {
        let value = self.shortcuts_inhibit_status.get();
        self.shortcuts_inhibit_status_read.set(true);
        crate::memo::read_shortcuts_inhibit_status(&self.shortcuts_inhibit_status, value);
        value
    }
}

impl<S> Cx<S> {
    /// Live platform status of per-window system shortcut inhibition
    /// ([`ShortcutsInhibitStatus::Inactive`] by default, or until the window opts in via
    /// [`App::inhibit_shortcuts`](crate::App::inhibit_shortcuts),
    /// [`Tx::set_inhibit_shortcuts`](crate::Tx::set_inhibit_shortcuts), or
    /// [`WindowHandle::set_inhibit_shortcuts`](crate::WindowHandle::set_inhibit_shortcuts),
    /// or overridden in headless tests via
    /// [`Runtime::set_shortcuts_inhibit_status`](crate::Runtime::set_shortcuts_inhibit_status)).
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when the platform status changes, while unrelated memos and views that never call this
    /// stay cached.
    #[inline(always)]
    pub fn shortcuts_inhibit_status(&self) -> ShortcutsInhibitStatus {
        self.core.shortcuts_inhibit_status()
    }
}

impl RuntimeCore {
    /// Whether this window currently requests system shortcut inhibition (`false` by default).
    #[inline]
    pub(crate) fn inhibits_shortcuts(&self) -> bool {
        self.host.inhibit_shortcuts
    }

    /// Updates the stored per-window shortcut inhibition request flag.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn set_inhibit_shortcuts(&mut self, inhibit: bool) -> bool {
        if self.host.inhibit_shortcuts == inhibit {
            return false;
        }
        self.host.inhibit_shortcuts = inhibit;
        true
    }

    /// Current stored [`ShortcutsInhibitStatus`] for this window.
    #[inline]
    pub(crate) fn shortcuts_inhibit_status(&self) -> ShortcutsInhibitStatus {
        self.host.shortcuts_inhibit_status.get()
    }

    /// Updates the stored [`ShortcutsInhibitStatus`], marking the view dirty only when the
    /// value changed and the last committed view (or a reused `memo` / `region`) read
    /// [`Cx::shortcuts_inhibit_status`]. Returns whether the stored status changed.
    #[inline]
    pub(crate) fn sync_shortcuts_inhibit_status(&mut self, status: ShortcutsInhibitStatus) -> bool {
        if self.host.shortcuts_inhibit_status.get() == status {
            return false;
        }
        self.host.shortcuts_inhibit_status.set(status);
        if self.host.shortcuts_inhibit_status_read {
            self.commit.dirty = true;
        }
        true
    }
}