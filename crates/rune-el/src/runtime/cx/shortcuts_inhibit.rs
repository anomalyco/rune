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
    #[doc(hidden)] pub fn shortcuts_inhibit_status(&self) -> ShortcutsInhibitStatus {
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
