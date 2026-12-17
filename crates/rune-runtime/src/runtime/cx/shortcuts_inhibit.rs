use crate::runtime::RuntimeCore;
use crate::ShortcutsInhibitStatus;

impl RuntimeCore {
    /// Whether this window currently requests system shortcut inhibition (`false` by default).
    #[inline]
    #[doc(hidden)] pub fn inhibits_shortcuts(&self) -> bool {
        self.host.inhibit_shortcuts
    }

    /// Updates the stored per-window shortcut inhibition request flag.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_inhibit_shortcuts(&mut self, inhibit: bool) -> bool {
        if self.host.inhibit_shortcuts == inhibit {
            return false;
        }
        self.host.inhibit_shortcuts = inhibit;
        true
    }

    /// Current stored [`ShortcutsInhibitStatus`] for this window.
    #[inline]
    #[doc(hidden)] pub fn shortcuts_inhibit_status(&self) -> ShortcutsInhibitStatus {
        self.host.shortcuts_inhibit_status.get()
    }

    /// Updates the stored [`ShortcutsInhibitStatus`], marking the view dirty only when the
    /// value changed and the last committed view (or a reused `memo` / `region`) read
    /// [`Cx::shortcuts_inhibit_status`]. Returns whether the stored status changed.
    #[inline]
    #[doc(hidden)] pub fn sync_shortcuts_inhibit_status(&mut self, status: ShortcutsInhibitStatus) -> bool {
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