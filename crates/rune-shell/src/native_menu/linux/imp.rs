//! Per-window Linux global menu controller bridging `MenuGuard`, the shared `"rune-appmenu"`
//! D-Bus worker (`bus`), Wayland `SurfaceAppMenu` (`org_kde_kwin_appmenu`), X11 `X11AppMenu`
//! (`_KDE_NET_WM_APPMENU_*`), `Waker`, `has_exported_menubar`, and keyboard accelerators.
//!
//! On Wayland, the `"rune-appmenu"` D-Bus worker is never spawned when the menu bar is empty or
//! when the compositor does not advertise `org_kde_kwin_appmenu_manager` (such as GNOME, Sway,
//! niri, or Hyprland). On X11, a non-empty menu bar connects the worker to serve
//! `com.canonical.dbusmenu` and observe `com.canonical.AppMenu.Registrar` ownership (keeping
//! `Cx::has_native_menubar() == false` whenever no registrar owns the bus name).

use std::sync::{Arc, Mutex};

use super::bus::{self, BusRegistration};
use super::dbusmenu::{DbusMenuUpdate, MenuSink, WindowMenuModel, invoke_sink};
use super::{ExportState, plan_linux_menu_bar};
use crate::native_menu::plan::{AcceleratorEntry, find_accelerator};
use crate::native_menu::{Description, MenuError};
use crate::platform::wayland::appmenu::SurfaceAppMenu;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use crate::platform::x11::appmenu::X11AppMenu;
use crate::runtime::Waker;
use crate::{KeyEvent, Mods, PhysicalKeyCode};

enum WindowTarget {
    Wayland(SurfaceAppMenu),
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    X11(X11AppMenu),
    Unsupported,
}

impl WindowTarget {
    fn for_window(window: &winit::window::Window) -> Self {
        if let Some(wayland) = SurfaceAppMenu::for_window(window) {
            return Self::Wayland(wayland);
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(x11) = X11AppMenu::for_window(window) {
            return Self::X11(x11);
        }
        Self::Unsupported
    }

    fn is_supported(&self) -> bool {
        !matches!(self, Self::Unsupported)
    }

    fn is_dead(&self) -> bool {
        match self {
            Self::Wayland(wl) => wl.is_dead(),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Self::X11(_) => false,
            Self::Unsupported => true,
        }
    }

    fn x11_window_id(&self) -> Option<u32> {
        match self {
            Self::Wayland(_) | Self::Unsupported => None,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Self::X11(x11) => Some(x11.window_id()),
        }
    }

    fn set_address(&mut self, service_name: &str, object_path: &str) -> bool {
        match self {
            Self::Wayland(wl) => wl.set_address(service_name, object_path),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Self::X11(x11) => x11.set_address(service_name, object_path),
            Self::Unsupported => false,
        }
    }

    fn clear_address(&mut self) {
        match self {
            Self::Wayland(wl) => wl.clear_address(),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Self::X11(x11) => x11.clear_address(),
            Self::Unsupported => {}
        }
    }

    fn mark_window_destroyed(&mut self) {
        match self {
            Self::Wayland(_) | Self::Unsupported => {}
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Self::X11(x11) => x11.mark_window_destroyed(),
        }
    }
}

/// Closes the shared `"rune-appmenu"` D-Bus connection immediately on process exit.
#[doc(hidden)] pub fn shutdown() {
    bus::shutdown();
}

/// Per-window Linux global menu controller attached to one live winit `Window`.
#[doc(hidden)] pub struct Native {
    target: WindowTarget,
    wake: Waker,
    model: Arc<Mutex<WindowMenuModel>>,
    bus: Option<BusRegistration>,
    ever_served: bool,
    bus_failed: bool,
    has_menu: bool,
    window_announced: bool,
    accelerators: Vec<AcceleratorEntry>,
    sink: Option<MenuSink>,
}

impl Native {
    #[doc(hidden)] pub fn new(window: &winit::window::Window, wake: Waker) -> Self {
        Self {
            target: WindowTarget::for_window(window),
            wake,
            model: Arc::new(Mutex::new(WindowMenuModel::new())),
            bus: None,
            ever_served: false,
            bus_failed: false,
            has_menu: false,
            window_announced: false,
            accelerators: Vec::new(),
            sink: None,
        }
    }

    /// Reconciles asynchronous `"rune-appmenu"` worker state with the window's Wayland/X11
    /// announcement: announces `(bus_name, object_path)` once `/MenuBar/<id>` is live on D-Bus,
    /// and clears the announcement if the session bus disconnected.
    #[doc(hidden)] pub fn poll_bus(&mut self) {
        let Some(reg) = &self.bus else {
            return;
        };
        if reg.is_disconnected() {
            if !self.ever_served {
                // Session D-Bus was unavailable on startup (e.g. minimal container or headless
                // Xvfb): avoid respawning on every `set_menu` call.
                self.bus_failed = true;
            }
            self.target.clear_address();
            self.window_announced = false;
            self.bus = None;
            return;
        }
        if !self.has_menu || self.target.is_dead() {
            return;
        }
        if reg.is_served() {
            self.ever_served = true;
            if !self.window_announced
                && let Some(bus_name) = reg.bus_name()
            {
                self.window_announced = self.target.set_address(&bus_name, reg.object_path());
            }
        }
    }

    #[doc(hidden)] pub fn set(
        &mut self,
        descriptions: &[Description],
        app_menu_title: Option<&str>,
        sink: MenuSink,
    ) -> Result<(), MenuError> {
        self.poll_bus();

        let plan = plan_linux_menu_bar(
            descriptions,
            app_menu_title,
            |name| crate::labels::label(crate::Label::Menu(name)),
        );
        self.accelerators = plan.accelerators.clone();

        if plan.tops.is_empty() {
            self.has_menu = false;
            self.window_announced = false;
            self.sink = None;
            {
                let mut model = crate::sync::lock_unpoisoned(&self.model);
                drop(model.apply(&plan, sink));
                model.clear_sink();
            }
            self.target.clear_address();
            self.bus = None;
            return Ok(());
        }

        self.has_menu = true;
        self.sink = Some(sink.clone());

        // Never spawn the `"rune-appmenu"` D-Bus thread on Wayland compositors that do not
        // advertise `org_kde_kwin_appmenu_manager` (such as GNOME, Sway, niri, or Hyprland).
        if !self.target.is_supported() || self.target.is_dead() {
            self.window_announced = false;
            return Ok(());
        }

        // Unconditionally overwrite `model.sink` even when `DbusMenuUpdate::Unchanged`, because
        // `MenuGuard::drain` binds a fresh `HubCore` `Attempt` revision into `make_sink()`.
        let update = crate::sync::lock_unpoisoned(&self.model).apply(&plan, sink);

        if self.bus.is_none() {
            if self.bus_failed {
                return Ok(());
            }
            match BusRegistration::new(
                self.model.clone(),
                self.target.x11_window_id(),
                self.wake.clone(),
            ) {
                Ok(reg) => {
                    self.bus = Some(reg);
                    self.poll_bus();
                }
                Err(_) => {
                    self.bus_failed = true;
                    self.window_announced = false;
                }
            }
            return Ok(());
        }

        if let Some(reg) = &self.bus {
            match update {
                DbusMenuUpdate::Unchanged => {}
                DbusMenuUpdate::PropertiesChanged(props) => reg.emit_properties_updated(props),
                DbusMenuUpdate::LayoutUpdated { revision, parent } => {
                    reg.emit_layout_updated(revision, parent);
                }
            }
        }
        self.poll_bus();
        Ok(())
    }

    /// True strictly when all 4 [`ExportState`] conditions hold: non-empty menu, live D-Bus
    /// object, announced window address on a live display, and `com.canonical.AppMenu.Registrar`
    /// currently owned on the session bus.
    #[doc(hidden)] pub fn has_exported_menubar(&self) -> bool {
        let (bus_served, registrar_owned) = match &self.bus {
            Some(reg) if !reg.is_disconnected() => (reg.is_served(), reg.is_registrar_owned()),
            _ => (false, false),
        };
        ExportState {
            has_menu: self.has_menu,
            bus_served,
            window_announced: self.window_announced && !self.target.is_dead(),
            registrar_owned,
        }
        .is_exported()
    }

    /// Matches a key press against the exported menu bar's enabled `key_equivalent` items.
    /// Returns `None` whenever the menu bar is not currently exported.
    #[doc(hidden)] pub fn match_accelerator(
        &self,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&KeyEvent>,
        mods: Mods,
        alt_graph: bool,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
        if !self.has_exported_menubar() {
            return None;
        }
        let (id, keys_first) = find_accelerator(&self.accelerators, physical, logical, mods, alt_graph)?;
        let sink = self.sink.clone()?;
        let id = id.to_owned();
        Some((Arc::new(move || { let _ = invoke_sink(&id, &sink); }), keys_first))
    }

    /// Marks the host window already destroyed externally so dropping this controller skips
    /// dead-XID X11 property deletes while still cleaning up the sink and D-Bus registration.
    #[doc(hidden)] pub fn mark_window_destroyed(&mut self) {
        self.target.mark_window_destroyed();
        self.window_announced = false;
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.sink = None;
        crate::sync::lock_unpoisoned(&self.model).clear_sink();
        // Clear the compositor/WM address before unregistering the D-Bus object.
        self.target.clear_address();
        self.bus = None;
        self.window_announced = false;
    }
}
