//! Per-surface Wayland global menu export via KDE Plasma's `org_kde_kwin_appmenu_manager`
//! (`org_kde_kwin_appmenu.set_address` / `release`).
//!
//! Shares the per-display `SharedGlobals` registry and lazily bound `org_kde_kwin_appmenu_manager`
//! across all Wayland toplevel windows on the same `wl_display`, checking `SharedGlobals::is_dead`
//! (backed by the `#6726` generation-scoped `Arc<AtomicBool>` liveness token) before every
//! protocol request and teardown so a dead or cleanly disconnected `wl_display` never calls into
//! `libwayland-client`.

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wire {
    use std::sync::Arc;

    #[cfg(any(test, feature = "test-hooks"))]
    use rune_wayland::backend::ObjectId;
    #[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
    use rune_wayland::Proxy;
    use rune_wayland::protocol::wl_surface::WlSurface;
    use rune_wayland::plasma::appmenu::client::org_kde_kwin_appmenu::OrgKdeKwinAppmenu;
    #[cfg(any(test, feature = "test-hooks"))]
    use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle};

    use crate::platform::layer_shell::SharedGlobals;

    /// Per-surface `org_kde_kwin_appmenu` controller attached to one live Wayland `wl_surface`.
    ///
    /// Must be detached/dropped strictly before the owning winit `Window` drops (`self.win = None`)
    /// so `org_kde_kwin_appmenu.release` reaches the compositor before `wl_surface.destroy`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    #[doc(hidden)] pub struct SurfaceAppMenu {
        #[doc(hidden)] pub globals: Arc<SharedGlobals>,
        #[doc(hidden)] pub surface: Option<WlSurface>,
        #[doc(hidden)] pub appmenu: Option<OrgKdeKwinAppmenu>,
        #[doc(hidden)] pub last_address: Option<(String, String)>,
    }

    #[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    impl SurfaceAppMenu {
        /// Attaches to a winit `Window`'s `wl_surface` when running on a Wayland compositor that
        /// advertises `org_kde_kwin_appmenu_manager`. Returns `None` off Wayland, on compositors
        /// without `org_kde_kwin_appmenu_manager` (such as GNOME or Sway), or on display error.
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        #[doc(hidden)] pub fn for_window(window: &winit::window::Window) -> Option<Self> {
            use winit::platform::wayland::WindowExtWayland;
            use winit::raw_window_handle::WaylandDisplayHandle;
            let display_ptr = window.wayland_display_ptr()?;
            let wl_surface = window.wayland_surface()?;
            let globals = SharedGlobals::acquire_display(WaylandDisplayHandle::new(display_ptr))?;
            if globals.is_dead() || !globals.has_kde_appmenu_manager() {
                return None;
            }
            let surface = WlSurface::from_id(globals.conn(), wl_surface.id()).ok()?;
            Some(Self {
                globals,
                surface: Some(surface),
                appmenu: None,
                last_address: None,
            })
        }

        /// Attaches to raw Wayland `(wl_display, wl_surface)` handles when the display advertises
        /// `org_kde_kwin_appmenu_manager`.
        #[cfg(any(test, feature = "test-hooks"))]
        #[allow(unsafe_code)]
        #[doc(hidden)] pub fn from_raw_handles(
            display: RawDisplayHandle,
            window: RawWindowHandle,
        ) -> Option<Self> {
            let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
                (display, window)
            else {
                return None;
            };
            let globals = SharedGlobals::acquire_display(display)?;
            if globals.is_dead() || !globals.has_kde_appmenu_manager() {
                return None;
            }
            // SAFETY: `handle.surface` is a live `wl_surface` owned by winit, and `SurfaceAppMenu`
            // is detached and dropped strictly before that window drops.
            let id = unsafe {
                ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast())
            }
            .ok()?;
            let surface = WlSurface::from_id(globals.conn(), id).ok()?;
            Some(Self {
                globals,
                surface: Some(surface),
                appmenu: None,
                last_address: None,
            })
        }

        /// True once the surface has been closed or its display connection is dead. Never calls
        /// into `libwayland-client`.
        #[doc(hidden)] pub fn is_dead(&self) -> bool {
            self.surface.is_none() || self.globals.is_dead()
        }

        /// Creates (if needed) the `org_kde_kwin_appmenu` object for this surface and announces
        /// `(service_name, object_path)` via `set_address`, deduplicating identical consecutive
        /// announcements. Returns `true` when the address is announced on a live connection.
        #[doc(hidden)] pub fn set_address(&mut self, service_name: &str, object_path: &str) -> bool {
            if service_name.is_empty() || object_path.is_empty() {
                return false;
            }
            if self.globals.is_dead() {
                self.forget_dead();
                return false;
            }
            let Some(surface) = self.surface.as_ref() else {
                return false;
            };
            if self.appmenu.is_some()
                && self
                    .last_address
                    .as_ref()
                    .is_some_and(|(s, p)| s == service_name && p == object_path)
            {
                return true;
            }
            if self.appmenu.is_none() {
                if self.globals.is_dead() {
                    self.forget_dead();
                    return false;
                }
                let Some(appmenu) = self.globals.kde_create_appmenu(surface) else {
                    if self.globals.is_dead() {
                        self.forget_dead();
                    }
                    return false;
                };
                self.appmenu = Some(appmenu);
            }
            if self.globals.is_dead() {
                self.forget_dead();
                return false;
            }
            if let Some(appmenu) = self.appmenu.as_ref() {
                appmenu.set_address(service_name.to_owned(), object_path.to_owned());
            }
            if self.globals.is_dead() || !self.globals.flush_queue() {
                if self.globals.is_dead() {
                    self.forget_dead();
                }
                return false;
            }
            self.last_address = Some((service_name.to_owned(), object_path.to_owned()));
            true
        }

        /// Releases the `org_kde_kwin_appmenu` object (when the menu bar becomes empty) while
        /// keeping the surface handle ready for a later non-empty menu bar.
        #[doc(hidden)] pub fn clear_address(&mut self) {
            self.last_address = None;
            if self.globals.is_dead() {
                self.forget_dead();
                return;
            }
            if let Some(appmenu) = self.appmenu.take() {
                appmenu.release();
                let _ = self.globals.flush_queue();
            }
        }

        fn forget_dead(&mut self) {
            self.last_address = None;
            std::mem::forget(self.appmenu.take());
            std::mem::forget(self.surface.take());
        }

        /// Releases any active `org_kde_kwin_appmenu` object and detaches from the `wl_surface`.
        /// When the display is already dead, forgets both proxies with zero `libwayland-client`
        /// calls.
        #[doc(hidden)] pub fn mark_closed(&mut self) {
            self.last_address = None;
            if self.globals.is_dead() {
                self.forget_dead();
                return;
            }
            let surface = self.surface.take();
            if let Some(appmenu) = self.appmenu.take() {
                appmenu.release();
                let _ = self.globals.flush_queue();
            }
            drop(surface);
        }
    }

    impl Drop for SurfaceAppMenu {
        fn drop(&mut self) {
            self.mark_closed();
        }
    }
}

#[cfg(any(all(any(test, feature = "test-hooks"), unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub use wire::SurfaceAppMenu;
