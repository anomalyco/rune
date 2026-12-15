//! X11 global menu export via `_KDE_NET_WM_APPMENU_SERVICE_NAME` and
//! `_KDE_NET_WM_APPMENU_OBJECT_PATH` (`UTF8_STRING` window properties).
//!
//! State tracking, XID validation, and write deduplication live in pure cross-platform code
//! (`X11AppMenuState`, `AppMenuAtoms`) tested on every host; only the `x11rb` property
//! read/write/delete runs under `#[cfg(x11)]` on the shared `X11Connection`.

/// X11 window property holding the `com.canonical.dbusmenu` D-Bus service name.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const PROP_SERVICE_NAME: &[u8] = b"_KDE_NET_WM_APPMENU_SERVICE_NAME";
/// X11 window property holding the `com.canonical.dbusmenu` D-Bus object path.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const PROP_OBJECT_PATH: &[u8] = b"_KDE_NET_WM_APPMENU_OBJECT_PATH";
/// X11 `UTF8_STRING` property type atom name.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ATOM_UTF8_STRING: &[u8] = b"UTF8_STRING";

/// Interned X11 atoms for KDE/Canonical AppMenu window properties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct AppMenuAtoms {
    pub(crate) service_name: u32,
    pub(crate) object_path: u32,
    pub(crate) utf8_string: u32,
}

#[cfg_attr(not(test), allow(dead_code))]
impl AppMenuAtoms {
    /// True when all three required atoms interned to non-zero X11 atom IDs.
    #[inline]
    pub(crate) const fn is_valid(self) -> bool {
        self.service_name != 0 && self.object_path != 0 && self.utf8_string != 0
    }
}

/// Pure per-window state for X11 AppMenu property announcements (XID validation, consecutive write
/// deduplication, and idempotent clear).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, all(x11, target_os = "linux", feature = "dbus"))), allow(dead_code))]
pub(crate) struct X11AppMenuState {
    window_id: u32,
    announced: Option<(String, String)>,
}

#[cfg_attr(not(any(test, all(x11, target_os = "linux", feature = "dbus"))), allow(dead_code))]
impl X11AppMenuState {
    /// Creates state for `window_id`, rejecting invalid XID `0`.
    pub(crate) fn new(window_id: u32) -> Option<Self> {
        (window_id != 0).then_some(Self { window_id, announced: None })
    }

    /// The X11 window XID.
    #[inline]
    pub(crate) const fn window_id(&self) -> u32 {
        self.window_id
    }

    /// Currently announced `(service_name, object_path)`, if any.
    #[cfg(test)]
    pub(crate) fn announced(&self) -> Option<(&str, &str)> {
        self.announced.as_ref().map(|(s, p)| (s.as_str(), p.as_str()))
    }

    /// Writes `(service_name, object_path)` through `write`, skipping redundant writes when the
    /// same pair is already announced and rejecting empty strings.
    pub(crate) fn set_address_with(
        &mut self,
        service_name: &str,
        object_path: &str,
        write: impl FnOnce(u32, &str, &str) -> bool,
    ) -> bool {
        if service_name.is_empty() || object_path.is_empty() {
            return false;
        }
        if self
            .announced
            .as_ref()
            .is_some_and(|(s, p)| s == service_name && p == object_path)
        {
            return true;
        }
        if write(self.window_id, service_name, object_path) {
            self.announced = Some((service_name.to_owned(), object_path.to_owned()));
            true
        } else {
            false
        }
    }

    /// Deletes previously announced properties via `delete`; no-op if nothing was announced.
    pub(crate) fn clear_with(&mut self, delete: impl FnOnce(u32)) {
        if self.announced.take().is_some() {
            delete(self.window_id);
        }
    }

    /// Drops local announcement tracking without issuing X11 `DeleteProperty` calls (used when
    /// the X11 window has already been destroyed externally).
    #[cfg(x11)]
    pub(crate) fn discard_announced(&mut self) {
        self.announced = None;
    }
}

#[cfg(x11)]
mod native {
    use winit::platform::x11::{WindowExtX11, X11ConnectionHandle};

    use super::X11AppMenuState;

    /// Per-window X11 `_KDE_NET_WM_APPMENU_*` property controller bound to the originating
    /// `XConnection`.
    #[cfg_attr(not(any(test, all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    pub(crate) struct X11AppMenu {
        conn: X11ConnectionHandle,
        state: X11AppMenuState,
    }

    #[cfg_attr(not(any(test, all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    impl X11AppMenu {
        /// Attaches to an X11 `Window`. Returns `None` off X11 or if the window ID is 0.
        pub(crate) fn for_window(window: &winit::window::Window) -> Option<Self> {
            let xwindow = window.x11_window_id()?;
            let conn = window.x11_connection_handle()?;
            Some(Self { conn, state: X11AppMenuState::new(xwindow)? })
        }

        /// The X11 window ID for `com.canonical.AppMenu.Registrar.RegisterWindow`.
        #[inline]
        pub(crate) const fn window_id(&self) -> u32 {
            self.state.window_id()
        }

        /// Sets `_KDE_NET_WM_APPMENU_SERVICE_NAME` and `_KDE_NET_WM_APPMENU_OBJECT_PATH` on the
        /// X11 window (deduplicating identical consecutive writes).
        pub(crate) fn set_address(&mut self, service_name: &str, object_path: &str) -> bool {
            let conn = &self.conn;
            self.state.set_address_with(service_name, object_path, |xwindow, svc, path| {
                conn.set_appmenu(xwindow, Some((svc, path)))
            })
        }

        /// Deletes `_KDE_NET_WM_APPMENU_*` properties from the X11 window if previously written.
        pub(crate) fn clear_address(&mut self) {
            let conn = &self.conn;
            self.state.clear_with(|xwindow| {
                let _ = conn.set_appmenu(xwindow, None);
            });
        }

        /// Marks the X11 window already destroyed so `clear_address` / `Drop` skip `DeleteProperty`.
        pub(crate) fn mark_window_destroyed(&mut self) {
            self.state.discard_announced();
        }
    }

    impl Drop for X11AppMenu {
        fn drop(&mut self) {
            self.clear_address();
        }
    }
}

#[cfg(x11)]
#[cfg_attr(not(any(test, all(target_os = "linux", feature = "dbus"))), allow(unused_imports))]
pub(crate) use native::X11AppMenu;

#[cfg(test)]
#[path = "appmenu_tests.rs"]
mod tests;