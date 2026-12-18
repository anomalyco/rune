//! Optional Wayland singleton, output, seat, and catcher protocol binders on `SharedGlobals`.

#[cfg(any(test, feature = "test-hooks"))]
use std::sync::Arc;

use rune_wayland::protocol::wl_data_device_manager::WlDataDeviceManager;
use rune_wayland::protocol::wl_output::WlOutput;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_shm::WlShm;
use rune_wayland::protocol::wl_subcompositor::WlSubcompositor;
use rune_wayland::protocol::wl_subsurface::WlSubsurface;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Proxy, QueueHandle};
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use rune_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1;
use rune_wayland::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;
use rune_wayland::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use rune_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use rune_wayland::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;
use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use rune_wayland::plasma::appmenu::client::org_kde_kwin_appmenu::OrgKdeKwinAppmenu;
use rune_wayland::plasma::appmenu::client::org_kde_kwin_appmenu_manager::OrgKdeKwinAppmenuManager;

use super::super::State;
use super::state::release_output;
use super::{OutsidePixelSource, OutputGlobal, SharedGlobals};

impl SharedGlobals {
    /// Returns the shared `wl_subcompositor` (v1), lazily binding it at most once while
    /// advertised.
    #[doc(hidden)] pub fn subcompositor(&self) -> Option<WlSubcompositor> {
        self.bind_singleton("wl_subcompositor", 1, |s| &mut s.subcompositor)
    }

    /// Creates a new `wl_surface` on the shared `wl_compositor` (only when `wl_subcompositor` is
    /// advertised on this display), for use as a hosted Wayland `NativeView` subsurface.
    #[doc(hidden)] pub fn create_native_view_surface(&self) -> Option<WlSurface> {
        if self.is_dead() {
            return None;
        }
        // Verify `wl_subcompositor` is available before allocating a surface so compositors
        // without subsurfaces fail cleanly without leaking a `wl_surface`.
        let _sub = self.subcompositor()?;
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(self.compositor.create_surface(&inner.queue.handle(), ()))
    }

    /// Attaches `surface` as a synchronized `wl_subsurface` child of `parent` using the shared
    /// `wl_subcompositor`.
    #[doc(hidden)] pub fn attach_subsurface(
        &self,
        surface: &WlSurface,
        parent: &WlSurface,
    ) -> Option<WlSubsurface> {
        if self.is_dead() {
            return None;
        }
        let subcompositor = self.subcompositor()?;
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let sub = subcompositor.get_subsurface(surface, parent, &inner.queue.handle(), ());
        sub.set_sync();
        Some(sub)
    }

    /// Returns the shared `wp_cursor_shape_manager_v1`, binding it at most once while advertised.
    #[doc(hidden)] pub fn cursor_shape_manager(&self) -> Option<WpCursorShapeManagerV1> {
        self.bind_singleton("wp_cursor_shape_manager_v1", 1, |s| &mut s.cursor_shapes)
    }

    /// Returns the shared `zwp_pointer_gestures_v1`, binding it at most once while advertised.
    #[doc(hidden)] pub fn pointer_gestures(&self) -> Option<ZwpPointerGesturesV1> {
        self.bind_singleton("zwp_pointer_gestures_v1", 3, |s| &mut s.pointer_gestures)
    }

    /// Returns the shared `(wp_fractional_scale_manager_v1, wp_viewporter)` pair, lazily binding
    /// each at most once per display only when both globals are advertised. Returns `None` without
    /// binding either global if either is absent.
    #[doc(hidden)] pub fn fractional_scale_globals(
        &self,
    ) -> Option<(WpFractionalScaleManagerV1, WpViewporter)> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let inner = &mut *inner;
        let globals = inner.globals.as_ref()?;
        let find = |iface: &str| {
            globals.contents().with_list(|list| {
                list.iter()
                    .find(|g| g.interface == iface && g.version >= 1)
                    .map(|g| (g.name, g.version.min(1)))
            })
        };
        let frac_global = if inner.state.fractional_scale_manager.is_none() {
            Some(find("wp_fractional_scale_manager_v1")?)
        } else {
            None
        };
        let vp_global = if inner.state.viewporter.is_none() {
            Some(find("wp_viewporter")?)
        } else {
            None
        };
        let qh = inner.queue.handle();
        let manager = match (&inner.state.fractional_scale_manager, frac_global) {
            (Some((_, existing)), _) => existing.clone(),
            (None, Some((name, version))) => {
                let bound = globals
                    .registry()
                    .bind::<WpFractionalScaleManagerV1, _, _>(name, version, &qh, ());
                inner.state.fractional_scale_manager = Some((name, bound.clone()));
                bound
            }
            (None, None) => return None,
        };
        let viewporter = match (&inner.state.viewporter, vp_global) {
            (Some((_, existing)), _) => existing.clone(),
            (None, Some((name, version))) => {
                let bound = globals.registry().bind::<WpViewporter, _, _>(name, version, &qh, ());
                inner.state.viewporter = Some((name, bound.clone()));
                bound
            }
            (None, None) => return None,
        };
        Some((manager, viewporter))
    }

    /// True while `zwlr_layer_shell_v1`, `wp_viewporter`, and either
    /// `wp_single_pixel_buffer_manager_v1` or `wl_shm` are advertised in the shared registry.
    /// Reads the registry without binding any of them.
    #[doc(hidden)] pub fn supports_outside_catcher(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                let has = |iface: &str| list.iter().any(|g| g.interface == iface && g.version >= 1);
                has("zwlr_layer_shell_v1")
                    && has("wp_viewporter")
                    && (has("wp_single_pixel_buffer_manager_v1") || has("wl_shm"))
            })
        })
    }

    /// True while `wp_viewporter` and either `wp_single_pixel_buffer_manager_v1` or `wl_shm` are
    /// advertised in the shared registry. Reads the registry without binding any of them.
    #[doc(hidden)] pub fn has_outside_catcher_protocols(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                let has = |iface: &str| list.iter().any(|g| g.interface == iface && g.version >= 1);
                has("wp_viewporter") && (has("wp_single_pixel_buffer_manager_v1") || has("wl_shm"))
            })
        })
    }

    /// Lazily binds and returns `(wp_viewporter, pixel_source)` once per display when both are
    /// available (preferring `wp_single_pixel_buffer_manager_v1` over `wl_shm`). Returns `None`
    /// without binding either if either is absent.
    #[doc(hidden)] pub fn outside_catcher_globals(&self) -> Option<(WpViewporter, OutsidePixelSource)> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let inner = &mut *inner;
        let globals = inner.globals.as_ref()?;
        let find = |iface: &str, max_v: u32| {
            globals.contents().with_list(|list| {
                list.iter()
                    .find(|g| g.interface == iface && g.version >= 1)
                    .map(|g| (g.name, g.version.min(max_v)))
            })
        };
        let vp_global = if inner.state.viewporter.is_none() {
            Some(find("wp_viewporter", 1)?)
        } else {
            None
        };
        enum PixelPlan {
            ExistingSingle(WpSinglePixelBufferManagerV1),
            BindSingle(u32, u32),
            ExistingShm(WlShm),
            BindShm(u32, u32),
        }
        let pixel_plan = if let Some((_, existing)) = &inner.state.single_pixel_buffer_manager {
            PixelPlan::ExistingSingle(existing.clone())
        } else if let Some((name, version)) = find("wp_single_pixel_buffer_manager_v1", 1) {
            PixelPlan::BindSingle(name, version)
        } else if let Some((_, existing)) = &inner.state.shm {
            PixelPlan::ExistingShm(existing.clone())
        } else if let Some((name, version)) = find("wl_shm", 2) {
            PixelPlan::BindShm(name, version)
        } else {
            return None;
        };
        let qh = inner.queue.handle();
        let viewporter = match (&inner.state.viewporter, vp_global) {
            (Some((_, existing)), _) => existing.clone(),
            (None, Some((name, version))) => {
                let bound = globals.registry().bind::<WpViewporter, _, _>(name, version, &qh, ());
                inner.state.viewporter = Some((name, bound.clone()));
                bound
            }
            (None, None) => return None,
        };
        let pixel = match pixel_plan {
            PixelPlan::ExistingSingle(mgr) => OutsidePixelSource::SinglePixel(mgr),
            PixelPlan::BindSingle(name, version) => {
                let bound = globals
                    .registry()
                    .bind::<WpSinglePixelBufferManagerV1, _, _>(name, version, &qh, ());
                inner.state.single_pixel_buffer_manager = Some((name, bound.clone()));
                OutsidePixelSource::SinglePixel(bound)
            }
            PixelPlan::ExistingShm(shm) => OutsidePixelSource::Shm(shm),
            PixelPlan::BindShm(name, version) => {
                let bound = globals.registry().bind::<WlShm, _, _>(name, version, &qh, ());
                inner.state.shm = Some((name, bound.clone()));
                OutsidePixelSource::Shm(bound)
            }
        };
        Some((viewporter, pixel))
    }

    /// True while `zwp_idle_inhibit_manager_v1` (version >= 1) is advertised in the shared
    /// registry. Reads the registry without binding the manager.
    #[doc(hidden)] pub fn has_idle_inhibit_manager(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter().any(|g| g.interface == "zwp_idle_inhibit_manager_v1" && g.version >= 1)
            })
        })
    }

    /// Returns the shared `zwp_idle_inhibit_manager_v1`, binding it at most once while advertised.
    #[doc(hidden)] pub fn idle_inhibit_manager(&self) -> Option<ZwpIdleInhibitManagerV1> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        if let Some((_, manager)) = &inner.state.idle_inhibit_manager {
            return Some(manager.clone());
        }
        let globals = inner.globals.as_ref()?;
        let found = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == "zwp_idle_inhibit_manager_v1" && g.version >= 1)
                .map(|g| (g.name, g.version.min(1)))
        })?;
        let bound = globals
            .registry()
            .bind::<ZwpIdleInhibitManagerV1, _, _>(found.0, found.1, &inner.queue.handle(), ());
        inner.state.idle_inhibit_manager = Some((found.0, bound.clone()));
        Some(bound)
    }

    /// Creates a `zwp_idle_inhibitor_v1` for `surface` on the shared `zwp_idle_inhibit_manager_v1`
    /// (lazily binding the manager once while advertised). Returns `None` if the display is dead
    /// or the compositor does not advertise `zwp_idle_inhibit_manager_v1`.
    #[doc(hidden)] pub fn create_idle_inhibitor(&self, surface: &WlSurface) -> Option<ZwpIdleInhibitorV1> {
        if self.is_dead() {
            return None;
        }
        let manager = self.idle_inhibit_manager()?;
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(manager.create_inhibitor(surface, &inner.queue.handle(), ()))
    }

    /// True while `zwp_keyboard_shortcuts_inhibit_manager_v1` (version >= 1) is advertised in the
    /// shared registry. Reads the registry without binding the manager.
    #[doc(hidden)] pub fn has_shortcuts_inhibit_manager(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter()
                    .any(|g| g.interface == "zwp_keyboard_shortcuts_inhibit_manager_v1" && g.version >= 1)
            })
        })
    }

    /// Returns the shared `zwp_keyboard_shortcuts_inhibit_manager_v1`, binding it at most once
    /// while advertised.
    #[doc(hidden)] pub fn shortcuts_inhibit_manager(
        &self,
    ) -> Option<ZwpKeyboardShortcutsInhibitManagerV1> {
        if self.is_dead() {
            return None;
        }
        self.bind_singleton("zwp_keyboard_shortcuts_inhibit_manager_v1", 1, |s| {
            &mut s.shortcuts_inhibit_manager
        })
    }

    /// Returns the shared `zwp_text_input_manager_v3`, binding it at most once while advertised.
    #[doc(hidden)] pub fn text_input_manager(&self) -> Option<ZwpTextInputManagerV3> {
        self.bind_singleton("zwp_text_input_manager_v3", 1, |s| &mut s.text_input_manager)
    }

    /// Returns the shared `xdg_activation_v1`, binding it at most once while advertised.
    #[doc(hidden)] pub fn activation(&self) -> Option<XdgActivationV1> {
        self.bind_singleton("xdg_activation_v1", 1, |s| &mut s.activation)
    }

    /// True while `org_kde_kwin_appmenu_manager` (version >= 1) is advertised in the shared
    /// registry. Reads the registry without binding the manager.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_kde_appmenu_manager(&self) -> bool {
        if self.is_dead() {
            return false;
        }
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        if self.is_dead() {
            return false;
        }
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter()
                    .any(|g| g.interface == "org_kde_kwin_appmenu_manager" && g.version >= 1)
            })
        })
    }

    /// Returns the shared `org_kde_kwin_appmenu_manager` (up to v2), lazily binding it at most
    /// once while advertised.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    #[doc(hidden)] pub fn kde_appmenu_manager(&self) -> Option<OrgKdeKwinAppmenuManager> {
        if self.is_dead() {
            return None;
        }
        self.bind_singleton("org_kde_kwin_appmenu_manager", 2, |s| &mut s.kde_appmenu)
    }

    /// Creates an `org_kde_kwin_appmenu` object for `surface` on the shared manager.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    #[doc(hidden)] pub fn kde_create_appmenu(&self, surface: &WlSurface) -> Option<OrgKdeKwinAppmenu> {
        if self.is_dead() {
            return None;
        }
        let manager = self.kde_appmenu_manager()?;
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.is_dead() {
            return None;
        }
        Some(manager.create(surface, &inner.queue.handle(), ()))
    }

    /// Flushes queued requests on the shared globals queue if the display connection is alive.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    #[doc(hidden)] pub fn flush_queue(&self) -> bool {
        if self.is_dead() {
            return false;
        }
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.queue.flush().is_ok() && !self.is_dead()
    }

    /// True while `wl_data_device_manager` (version >= 1) is advertised in the shared registry.
    /// Reads the registry without binding it.
    #[doc(hidden)] pub fn has_data_device_manager(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter().any(|g| g.interface == "wl_data_device_manager" && g.version >= 1)
            })
        })
    }

    /// Returns the shared `wl_data_device_manager` (up to v3), binding it at most once while
    /// advertised.
    #[doc(hidden)] pub fn data_device_manager(&self) -> Option<WlDataDeviceManager> {
        self.bind_singleton("wl_data_device_manager", 3, |s| &mut s.data_device_manager)
    }

    /// Returns the shared `wl_shm` (up to v2), lazily binding it at most once while advertised
    /// (never bound during surface creation so the outside catcher keeps its own fallback path).
    #[doc(hidden)] pub fn shm(&self) -> Option<WlShm> {
        self.bind_singleton("wl_shm", 2, |s| &mut s.shm)
    }

    /// True while `wp_viewporter` (version >= 1) is advertised in the shared registry. Reads the
    /// registry without binding it.
    #[doc(hidden)] pub fn has_viewporter(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        inner.globals.as_ref().is_some_and(|globals| {
            globals.contents().with_list(|list| {
                list.iter().any(|g| g.interface == "wp_viewporter" && g.version >= 1)
            })
        })
    }

    /// Returns the shared `wp_viewporter` (v1), lazily binding it at most once while advertised.
    #[doc(hidden)] pub fn viewporter(&self) -> Option<WpViewporter> {
        self.bind_singleton("wp_viewporter", 1, |s| &mut s.viewporter)
    }

    /// Returns the shared `wl_output` proxy for global name `id`, binding it at most once while
    /// advertised and returning `None` if the output was removed.
    #[doc(hidden)] pub fn output(&self, id: u32) -> Option<WlOutput> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let version = inner.globals.as_ref()?.contents().with_list(|list| {
            list.iter()
                .find(|g| g.name == id && g.interface == "wl_output")
                .map(|g| g.version.min(4))
        });
        let Some(version) = version else {
            if let Some(stale) = inner.state.outputs.remove(&id) {
                inner.state.released_outputs.note(stale.id().protocol_id(), id);
                release_output(&self.conn, stale);
                inner.queue.flush().ok();
            }
            return None;
        };
        if let Some(existing) = inner.state.outputs.get(&id) {
            return Some(existing.clone());
        }
        let globals = inner.globals.as_ref()?;
        let bound = globals
            .registry()
            .bind::<WlOutput, _, _>(id, version, &inner.queue.handle(), OutputGlobal(id));
        inner.state.outputs.insert(id, bound.clone());
        Some(bound)
    }

    /// Sorted, deduplicated registry global names for every `wl_output` currently advertised in
    /// the shared registry. Reads the registry without binding any output.
    #[doc(hidden)] pub fn output_ids(&self) -> Vec<u32> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let mut ids: Vec<u32> = inner
            .globals
            .as_ref()
            .map(|globals| {
                globals.contents().with_list(|list| {
                    list.iter()
                        .filter(|g| g.interface == "wl_output")
                        .map(|g| g.name)
                        .collect()
                })
            })
            .unwrap_or_default();
        rune_core::sort::sort_u32(&mut ids);
        ids.dedup();
        ids
    }

    /// Binds every currently advertised `wl_output` global (and any announced later) so surfaces
    /// created without an explicit output can identify outputs from `wl_surface.enter` / `leave`.
    #[doc(hidden)] pub fn bind_all_outputs(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        self.drain_globals_queue(inner);
        inner.state.bind_all_outputs = true;
        let Some(globals) = inner.globals.as_ref() else { return };
        let missing: Vec<(u32, u32)> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == "wl_output" && !inner.state.outputs.contains_key(&g.name))
                .map(|g| (g.name, g.version.min(4)))
                .collect()
        });
        let qh = inner.queue.handle();
        let mut bound_any = false;
        for (name, version) in missing {
            let bound = globals.registry().bind::<WlOutput, _, _>(name, version, &qh, OutputGlobal(name));
            inner.state.outputs.insert(name, bound);
            bound_any = true;
        }
        if bound_any {
            inner.queue.flush().ok();
        }
    }

    /// Binds a per-surface `wl_seat` on the caller's `EventQueue` (released on surface drop).
    #[doc(hidden)] pub fn bind_seat(&self, qh: &QueueHandle<State>) -> Option<WlSeat> {
        self.bind_seat_on(qh)
    }

    /// Binds a `wl_seat` on any caller-owned `EventQueue` (released when the caller drops it).
    #[doc(hidden)] pub fn bind_seat_on<D>(&self, qh: &QueueHandle<D>) -> Option<WlSeat>
    where
        D: rune_wayland::Dispatch<WlSeat, ()> + 'static,
    {
        if self.is_dead() {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.drain_globals_queue(&mut inner);
        let globals = inner.globals.as_ref()?;
        globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == "wl_seat")
                .map(|g| globals.registry().bind::<WlSeat, _, _>(g.name, g.version.min(8), qh, ()))
        })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn registry_id(&self) -> rune_wayland::backend::ObjectId {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.globals.as_ref().expect("live globals").registry().id()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn registry_object_data(&self) -> Option<std::sync::Weak<dyn rune_wayland::backend::ObjectData>> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.globals.as_ref()?.registry().object_data().map(Arc::downgrade)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn optional_object_data(&self) -> Vec<(&'static str, std::sync::Weak<dyn rune_wayland::backend::ObjectData>)> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        if let Some((_, p)) = &inner.state.subcompositor && let Some(d) = p.object_data() {
            out.push(("wl_subcompositor", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.cursor_shapes && let Some(d) = p.object_data() {
            out.push(("cursor_shape_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.pointer_gestures && let Some(d) = p.object_data() {
            out.push(("pointer_gestures", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.fractional_scale_manager && let Some(d) = p.object_data() {
            out.push(("fractional_scale_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.viewporter && let Some(d) = p.object_data() {
            out.push(("viewporter", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.single_pixel_buffer_manager && let Some(d) = p.object_data() {
            out.push(("single_pixel_buffer_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.shm && let Some(d) = p.object_data() {
            out.push(("wl_shm", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.data_device_manager && let Some(d) = p.object_data() {
            out.push(("wl_data_device_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.idle_inhibit_manager && let Some(d) = p.object_data() {
            out.push(("idle_inhibit_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.shortcuts_inhibit_manager && let Some(d) = p.object_data() {
            out.push(("shortcuts_inhibit_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.text_input_manager && let Some(d) = p.object_data() {
            out.push(("text_input_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.activation && let Some(d) = p.object_data() {
            out.push(("xdg_activation", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.session_lock_manager && let Some(d) = p.object_data() {
            out.push(("ext_session_lock_manager_v1", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.ext_blur && let Some(d) = p.object_data() {
            out.push(("ext_background_effect_manager_v1", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.kde_blur && let Some(d) = p.object_data() {
            out.push(("org_kde_kwin_blur_manager", Arc::downgrade(d)));
        }
        if let Some((_, p)) = &inner.state.kde_appmenu && let Some(d) = p.object_data() {
            out.push(("org_kde_kwin_appmenu_manager", Arc::downgrade(d)));
        }
        for output in inner.state.outputs.values() {
            if let Some(d) = output.object_data() {
                out.push(("wl_output", Arc::downgrade(d)));
            }
        }
        out
    }
}
