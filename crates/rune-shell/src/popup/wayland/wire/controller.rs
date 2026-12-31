//! Per-display `DisplayPopups` Wayland controller (`wl_compositor`, `xdg_wm_base`, optional
//! `wp_viewporter` / `wp_fractional_scale_manager_v1`, display-wide topmost `grab_stack`, lazy
//! `wl_seat` input observation, popup open/teardown lifecycle, and `DisplayQueueWatch`).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;

use rune_core::fx::FxHashMap;
use rune_wayland::backend::{Backend, ObjectId};
use rune_wayland::globals::{GlobalList, registry_queue_init};
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::{Connection, EventQueue, Proxy};
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1;
use rune_wayland::xdg::shell::client::xdg_surface::XdgSurface;
use rune_wayland::xdg::shell::client::xdg_wm_base::XdgWmBase;

use super::super::positioner::{ParentGeometry, XdgPositionerParams, wayland_shadow_insets_i32};
use super::super::surface::PopupSurface;
use super::dispatch::QueueState;
use super::types::{
    FractionalSource, GrabEntry, OpenWireResult, PopupProxies, StagedConfigure, StagedGeometry,
    SurfaceMode, WirePopupEvent, WirePopupKey, WirePopupPhase, WireScaleState, build_positioner,
    collect_unwind_extras, find_singleton_global, resolve_seat_grab,
};
use super::{CONTROLLERS, DisplaySlot, PENDING_WAKERS, RawOpenParams, drain_pending_and_wake};
use crate::platform::layer_shell_machine::frame_callback;
use crate::platform::wayland::drop::watch::{destroy_globals, seat_globals};
use crate::platform::wayland::drop::wire::overlay::OverlayRegistration;
use crate::platform::wayland::{
    drain_queue, foreign_connection_is_dead, forget_foreign_connection,
};
use crate::popup::PopupFallbackReason;
use crate::window::display_queue::{DisplayQueueWatch, watch_display_queue};

#[doc(hidden)] pub struct DisplayPopups {
    /// Declared FIRST so even if `Drop` panics mid-loop, every popup's `gpu_surface` (the first
    /// field of `PopupProxies`) drops strictly before `state`, `queue`, `globals`, and `conn`.
    #[doc(hidden)] pub popups: FxHashMap<WirePopupKey, PopupProxies>,
    pub(super) drop_regs: FxHashMap<WirePopupKey, OverlayRegistration>,
    creation_order: Vec<WirePopupKey>,
    watch: Option<DisplayQueueWatch>,
    #[doc(hidden)] pub state: QueueState,
    #[doc(hidden)] pub wm_base: XdgWmBase,
    compositor: WlCompositor,
    globals: Option<GlobalList>,
    #[doc(hidden)] pub queue: EventQueue<QueueState>,
    #[doc(hidden)] pub conn: Connection,
    display_ptr: usize,
    #[doc(hidden)] pub dead: bool,
    display_lost_emitted: bool,
}

impl DisplayPopups {
    /// Wraps a foreign `wl_display` pointer and binds `wl_compositor`, `xdg_wm_base`, optional
    /// `wp_viewporter` / `wp_fractional_scale_manager_v1`, and `wl_seat` globals.
    ///
    /// # Safety
    /// - `display_ptr` must be a valid, live `wl_display*` owned by the current UI thread.
    /// - `mark_display_dead` or `shutdown` must run before the owner disconnects `wl_display`.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn open(display_ptr: usize) -> DisplaySlot {
        // SAFETY: caller guarantees `display_ptr` is a live `wl_display*` on this thread and
        // teardown runs before winit disconnects it.
        let backend = unsafe { Backend::from_foreign_display((display_ptr as *mut c_void).cast()) };
        let conn = Connection::from_backend(backend);
        let Ok((globals, mut queue)) = registry_queue_init::<QueueState>(&conn) else {
            if foreign_connection_is_dead(&conn) {
                forget_foreign_connection(&conn);
            }
            return DisplaySlot::Unsupported;
        };
        let qh = queue.handle();
        let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).ok();
        let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=6, ()).ok();
        let (compositor, wm_base) = match (compositor, wm_base) {
            (Some(c), Some(wb)) => (c, wb),
            (_, maybe_wb) => {
                if foreign_connection_is_dead(&conn) {
                    forget_foreign_connection(&conn);
                } else {
                    if let Some(wb) = maybe_wb {
                        wb.destroy();
                    }
                    destroy_globals(&conn, globals);
                    queue.flush().ok();
                }
                return DisplaySlot::Unsupported;
            }
        };
        let mut state = QueueState::new();
        for (name, version) in seat_globals(&globals) {
            state.bind_seat(globals.registry(), &qh, name, version);
        }
        if let Some((name, version)) =
            find_singleton_global(&globals, WpViewporter::interface().name)
        {
            state.bind_viewporter(globals.registry(), &qh, name, version);
        }
        if let Some((name, version)) =
            find_singleton_global(&globals, WpFractionalScaleManagerV1::interface().name)
        {
            state.bind_fractional_scale_manager(globals.registry(), &qh, name, version);
        }
        PENDING_WAKERS
            .try_with(|map| {
                let mut map = map.borrow_mut();
                let keys: Vec<(usize, u64)> = map
                    .keys()
                    .copied()
                    .filter(|(d, _)| *d == display_ptr)
                    .collect();
                for k in keys {
                    if let Some(waker) = map.remove(&k) {
                        state.wakers_by_host.insert(k.1, waker);
                    }
                }
            })
            .ok();
        queue.roundtrip(&mut state).ok();
        state.needs_flush = false;
        queue.flush().ok();
        DisplaySlot::Live(Box::new(Self {
            display_ptr,
            conn,
            globals: Some(globals),
            queue,
            state,
            compositor,
            wm_base,
            popups: FxHashMap::default(),
            drop_regs: FxHashMap::default(),
            creation_order: Vec::new(),
            watch: None,
            dead: false,
            display_lost_emitted: false,
        }))
    }

    #[doc(hidden)] pub fn is_dead(&mut self) -> bool {
        if self.dead || foreign_connection_is_dead(&self.conn) {
            self.dead = true;
            true
        } else {
            false
        }
    }

    #[doc(hidden)] pub fn has_pending(&self) -> bool {
        !self.dead
            && (self.queue.prepare_read().is_none()
                || self.drop_regs.values().any(OverlayRegistration::has_pending))
    }

    pub(super) fn notify_display_lost_once(&mut self) {
        if !self.display_lost_emitted {
            self.display_lost_emitted = true;
            self.state.broadcast_event(WirePopupEvent::DisplayLost);
        }
    }

    #[doc(hidden)] pub fn drain_pending(&mut self) -> Vec<Rc<dyn Fn()>> {
        if self.is_dead() {
            self.notify_display_lost_once();
            return self.state.take_wakers_to_fire();
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
            self.notify_display_lost_once();
            return self.state.take_wakers_to_fire();
        }
        self.state.flush_pending_keyboard_leaves();
        self.pump_drop_regs();
        if !self.dead && self.state.needs_flush {
            self.state.needs_flush = false;
            if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
                self.dead = true;
                self.notify_display_lost_once();
            }
        }
        self.state.take_wakers_to_fire()
    }

    fn ensure_watch(&mut self) {
        if self.watch.is_some() || self.popups.is_empty() {
            return;
        }
        let ptr = self.display_ptr;
        self.watch = Some(watch_display_queue(
            move || {
                CONTROLLERS
                    .try_with(|map| {
                        map.try_borrow().ok().is_some_and(|m| match m.get(&ptr) {
                            Some(DisplaySlot::Live(c)) => c.has_pending(),
                            _ => false,
                        })
                    })
                    .unwrap_or(false)
            },
            move || {
                drain_pending_and_wake(ptr);
            },
        ));
    }

    /// # Safety
    /// `ptr` must be a live `xdg_surface*` on `self.conn` owned by the same UI thread.
    #[allow(unsafe_code)]
    unsafe fn wrap_parent_xdg_surface(&self, ptr: NonNull<c_void>) -> Option<XdgSurface> {
        // SAFETY: caller guarantees `ptr` is a live `xdg_surface*` on this display for the
        // duration of this synchronous call; dropping the Rust proxy does not send `.destroy()`.
        let id =
            unsafe { ObjectId::from_ptr(XdgSurface::interface(), ptr.as_ptr().cast()) }.ok()?;
        XdgSurface::from_id(&self.conn, id).ok()
    }

    /// # Safety
    /// `ptr` must be a live `zwlr_layer_surface_v1*` on `self.conn` owned by the same UI thread.
    #[allow(unsafe_code)]
    unsafe fn wrap_parent_layer_surface(&self, ptr: NonNull<c_void>) -> Option<ZwlrLayerSurfaceV1> {
        // SAFETY: caller guarantees `ptr` is a live `zwlr_layer_surface_v1*` on this display for
        // the duration of this synchronous call; dropping the Rust proxy does not send `.destroy()`.
        let id = unsafe { ObjectId::from_ptr(ZwlrLayerSurfaceV1::interface(), ptr.as_ptr().cast()) }.ok()?;
        ZwlrLayerSurfaceV1::from_id(&self.conn, id).ok()
    }

    /// # Safety
    /// If `req.parent_popup` is `None`, `parent_layer_surface` (when `Some`) must be a live
    /// `zwlr_layer_surface_v1*` and `req.parent_xdg_surface` (when `Some`) must be a live
    /// `xdg_surface*`, each belonging to `self.conn`.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn open_popup(
        &mut self,
        req: RawOpenParams<'_>,
        parent_layer_surface: Option<NonNull<c_void>>,
        parent_surface_id: Option<u32>,
        surface_mode: SurfaceMode,
    ) -> (
        Result<OpenWireResult, PopupFallbackReason>,
        Vec<Rc<dyn Fn()>>,
    ) {
        // Drain pending seat removals / capability updates before choosing the grab seat.
        let mut wakers = self.drain_pending();
        // SAFETY: caller contract forwarded directly to `open_popup_inner`.
        let res = unsafe { self.open_popup_inner(req, parent_layer_surface, parent_surface_id, surface_mode) };
        wakers.extend(self.state.take_wakers_to_fire());
        (res, wakers)
    }

    /// # Safety
    /// Same preconditions as [`Self::open_popup`].
    #[allow(unsafe_code)]
    unsafe fn open_popup_inner(
        &mut self,
        req: RawOpenParams<'_>,
        parent_layer_surface: Option<NonNull<c_void>>,
        parent_surface_id: Option<u32>,
        surface_mode: SurfaceMode,
    ) -> Result<OpenWireResult, PopupFallbackReason> {
        enum ParentRole {
            Xdg(XdgSurface),
            Layer(ZwlrLayerSurfaceV1),
        }
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }

        let (parent_role, effective_parent_geom, effective_root_surface_id) =
            if let Some(parent_id) = req.parent_popup {
                let parent_key = WirePopupKey {
                    host_id: req.key.host_id,
                    popup_id: parent_id,
                };
                let (pw, ph, inherited_root) = self
                    .state
                    .staged
                    .get(&parent_key)
                    .and_then(|s| s.phase.mapped_size().map(|(w, h)| (w, h, s.root_surface_id)))
                    .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
                let proxies = self
                    .popups
                    .get(&parent_key)
                    .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
                (
                    ParentRole::Xdg(proxies.xdg_surface.clone()),
                    Some(ParentGeometry::zero_origin(pw, ph)),
                    inherited_root,
                )
            } else if let Some(layer_ptr) = parent_layer_surface {
                // SAFETY: guaranteed by `open_popup` caller contract.
                let layer = unsafe { self.wrap_parent_layer_surface(layer_ptr) }
                    .ok_or(PopupFallbackReason::ParentNotAvailable)?;
                (ParentRole::Layer(layer), req.parent_geometry, parent_surface_id)
            } else {
                let ptr = req
                    .parent_xdg_surface
                    .ok_or(PopupFallbackReason::ParentNotAvailable)?;
                // SAFETY: guaranteed by `open_popup` caller contract.
                let xdg = unsafe { self.wrap_parent_xdg_surface(ptr) }
                    .ok_or(PopupFallbackReason::ParentNotAvailable)?;
                (ParentRole::Xdg(xdg), req.parent_geometry, parent_surface_id)
            };

        let version = self.wm_base.version();
        let params = XdgPositionerParams::from_placement(
            req.placement,
            req.scale_factor,
            version,
            effective_parent_geom,
        )
        .ok_or(PopupFallbackReason::InvalidPlacement)?;

        // Fail closed on fractional scales (or HiDPI integer scale on wl_compositor v1–v2) when
        // `wp_viewporter` is absent, BEFORE creating any surface or taking a seat grab.
        let has_viewporter = self.state.viewporter.is_some();
        if (params.needs_viewport_scale
            || (params.buffer_scale > 1 && self.compositor.version() < 3))
            && !has_viewporter
        {
            return Err(PopupFallbackReason::UnsupportedFractionalScale);
        }

        let seat_for_grab = resolve_seat_grab(
            &self.state.grab_stack,
            &self.state.seats,
            req.key,
            req.parent_popup,
            req.grab,
        )?;

        let qh = self.queue.handle();
        // Create `wl_surface` and attach the owned GPU surface BEFORE `get_popup`, `grab`, and
        // initial `wl_surface.commit()` so surface-creation errors never hold an invisible grab.
        // Declared before `gpu_surface` so even a panic unwind drops `gpu_surface` first.
        let wl_surface = self.compositor.create_surface(&qh, req.key);
        let surface_protocol_id = wl_surface.id().protocol_id();
        let Some(wl_surface_ptr) = NonNull::new(wl_surface.id().as_ptr().cast()) else {
            wl_surface.destroy();
            self.queue.flush().ok();
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        };
        let surface_res = match surface_mode {
            SurfaceMode::Wgpu => {
                // SAFETY: `self.display_ptr` and `wl_surface_ptr` are live on this owning UI
                // thread, and `PopupProxies::destroy` + declaration order drop the `wgpu::Surface`
                // strictly before `wl_surface.destroy` (or forget it if `self.dead`).
                unsafe { PopupSurface::try_create(self.display_ptr, wl_surface_ptr) }.map(Some)
            }
            #[cfg(any(test, feature = "test-hooks"))]
            SurfaceMode::Factory(factory) => {
                factory(self.display_ptr, wl_surface_ptr, surface_protocol_id).map(Some)
            }
            #[cfg(any(test, feature = "test-hooks"))]
            SurfaceMode::NoneForWireTest => Ok(None),
        };
        let gpu_surface = match surface_res {
            Ok(s) => s,
            Err(reason) => {
                wl_surface.destroy();
                self.queue.flush().ok();
                return Err(reason);
            }
        };

        // Bind `wl_pointer` and `wl_keyboard` strictly BEFORE `get_popup`, `xdg_popup.grab`, and
        // initial `wl_surface.commit()` so focus-enter events emitted on map/grab are not missed.
        self.state.sync_seat_input(&self.conn, &qh, true);

        let viewport = self
            .state
            .viewporter
            .as_ref()
            .map(|(_, vp)| vp.get_viewport(&wl_surface, &qh, ()));
        let fractional_scale = if viewport.is_some() {
            self.state
                .fractional_scale_manager
                .as_ref()
                .map(|(_, fm)| fm.get_fractional_scale(&wl_surface, &qh, req.key))
        } else {
            None
        };

        let xdg_surface = self.wm_base.get_xdg_surface(&wl_surface, &qh, req.key);
        let positioner = build_positioner(&self.wm_base, &self.queue.handle(), &params);
        let xdg_popup = match &parent_role {
            ParentRole::Xdg(parent_xdg) => {
                xdg_surface.get_popup(Some(parent_xdg), &positioner, &qh, req.key)
            }
            ParentRole::Layer(parent_layer) => {
                let popup = xdg_surface.get_popup(None, &positioner, &qh, req.key);
                parent_layer.get_popup(&popup);
                popup
            }
        };
        positioner.destroy();

        // Explicit grab MUST precede the initial `wl_surface.commit()` (`invalid_grab`).
        let grab_seat = if let Some((seat_name, seat, serial)) = seat_for_grab {
            xdg_popup.grab(&seat, serial);
            Some(seat_name)
        } else {
            None
        };
        let grab_attached = grab_seat.is_some();

        let initial_buffer_scale = if viewport.is_some() {
            1
        } else {
            params.buffer_scale
        };
        let sent_buffer_scale = if wl_surface.version() >= 3 {
            wl_surface.set_buffer_scale(initial_buffer_scale);
            Some(initial_buffer_scale)
        } else {
            None
        };
        let scale_state = if viewport.is_some() {
            WireScaleState::Viewport {
                fractional_source: if fractional_scale.is_some() {
                    FractionalSource::Protocol {
                        preferred_120: None,
                    }
                } else {
                    FractionalSource::ParentScaleOnly
                },
                sent_buffer_scale,
                sent_destination: None,
            }
        } else {
            WireScaleState::Integer { sent_buffer_scale }
        };

        if req.passive {
            let empty = self.compositor.create_region(&qh, ());
            wl_surface.set_input_region(Some(&empty));
            empty.destroy();
        }
        // Initial empty role commit: no buffer may be attached before `xdg_surface.configure`.
        wl_surface.commit();

        self.state.staged.insert(
            req.key,
            StagedConfigure {
                parent_popup: req.parent_popup,
                parent_geometry: effective_parent_geom,
                root_surface_id: effective_root_surface_id,
                grab_seat,
                requested_width: params.width,
                requested_height: params.height,
                shadow_insets: wayland_shadow_insets_i32(req.shadow_insets),
                phase: WirePopupPhase::PendingConfigure,
                pending: StagedGeometry::None,
                scale_state,
                frame_state: frame_callback::State::default(),
            },
        );
        self.state
            .surface_to_popup
            .insert(surface_protocol_id, req.key);
        *self.state.active_hosts.entry(req.key.host_id).or_insert(0) += 1;
        self.popups.insert(
            req.key,
            PopupProxies {
                gpu_surface,
                fractional_scale,
                viewport,
                xdg_popup,
                xdg_surface,
                wl_surface,
                surface_protocol_id,
            },
        );
        self.creation_order.push(req.key);
        if let Some(seat) = grab_seat {
            self.state.grab_stack.push(GrabEntry {
                key: req.key,
                seat,
                root_surface_id: effective_root_surface_id,
            });
            self.state.reconcile_seat_grab_routing(seat);
        }
        self.ensure_watch();

        if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
            self.dead = true;
            let (stale_watch, _) = self.destroy_popup(req.key);
            drop(stale_watch);
            return Err(PopupFallbackReason::BackendError);
        }
        Ok(OpenWireResult {
            display_ptr: self.display_ptr,
            grab_attached,
            protocol_version: version,
        })
    }

    fn destroy_single_popup(&mut self, key: WirePopupKey, dead: bool) {
        self.unregister_drop_reg(key, dead);
        self.creation_order.retain(|k| *k != key);
        let staged_grab_seat = self.state.staged.remove(&key).and_then(|s| s.grab_seat);
        let grab_seat = self.state.remove_grab_entry(key).or(staged_grab_seat);
        self.state.clear_focus_for_popup(key);
        if !self.state.tearing_down
            && let Some(seat) = grab_seat
        {
            self.state.reconcile_seat_grab_routing(seat);
        }
        if let Some(count) = self.state.active_hosts.get_mut(&key.host_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.state.active_hosts.remove(&key.host_id);
            }
        }
        let Some(proxies) = self.popups.remove(&key) else {
            return;
        };
        self.state
            .surface_to_popup
            .remove(&proxies.surface_protocol_id);
        let cb = self.state.frame_callbacks.remove(&key).map(|(_, c)| c);
        // Always drops/abandons `gpu_surface` strictly before Wayland `.destroy()` requests.
        proxies.destroy(dead, &self.conn.backend(), cb);
    }

    /// Destroys `key` along with any upper `grab_stack` entries and transitive descendants in
    /// strict reverse `creation_order`, ensuring ungrabbed children destroy before their grabbed
    /// parents AND upper grabs unwind before lower grabs (`not_the_topmost_popup` never fires).
    #[doc(hidden)] pub fn destroy_popup(
        &mut self,
        key: WirePopupKey,
    ) -> (Option<DisplayQueueWatch>, Vec<Rc<dyn Fn()>>) {
        let dead = self.is_dead();
        let extras = collect_unwind_extras(
            key,
            &self.creation_order,
            &self.state.grab_stack,
            &self.state.staged,
        );
        for extra in extras {
            self.destroy_single_popup(extra, dead);
            self.state.push_event(
                extra.host_id,
                WirePopupEvent::PopupDone { id: extra.popup_id },
            );
        }
        self.destroy_single_popup(key, dead);
        if !dead {
            if self.popups.is_empty() {
                let qh = self.queue.handle();
                self.state.sync_seat_input(&self.conn, &qh, false);
            }
            self.queue.flush().ok();
        }
        let watch = self.popups.is_empty().then(|| self.watch.take()).flatten();
        let wakers = self.state.take_wakers_to_fire();
        (watch, wakers)
    }

    /// Destroys every live popup rooted at `parent_surface_id` (plus any upper `grab_stack` entries
    /// and transitive descendants) in strict reverse `creation_order`, queuing `PopupDone` for each
    /// so `PopupHost` observes the dismissal even when the app did not call `handle_parent_closed`.
    #[doc(hidden)] pub fn destroy_for_parent_surface(
        &mut self,
        parent_surface_id: u32,
    ) -> (Option<DisplayQueueWatch>, Vec<Rc<dyn Fn()>>) {
        let targets: Vec<WirePopupKey> = self
            .creation_order
            .iter()
            .rev()
            .copied()
            .filter(|key| {
                self.state
                    .staged
                    .get(key)
                    .and_then(|s| s.root_surface_id)
                    == Some(parent_surface_id)
            })
            .collect();
        if targets.is_empty() {
            return (None, Vec::new());
        }
        let mut dropped_watch = None;
        let mut wakers = Vec::new();
        for key in targets {
            if !self.popups.contains_key(&key) {
                continue;
            }
            let (watch, mut batch) = self.destroy_popup(key);
            self.state.push_event(
                key.host_id,
                WirePopupEvent::PopupDone { id: key.popup_id },
            );
            batch.extend(self.state.take_wakers_to_fire());
            if watch.is_some() {
                dropped_watch = watch;
            }
            wakers.extend(batch);
        }
        (dropped_watch, wakers)
    }

    /// Destroys or abandons all live popups in reverse `creation_order` (dropping every
    /// `gpu_surface` strictly before any pending frame callback or Wayland role/surface proxy).
    fn drain_all_popups(&mut self, dead: bool) {
        self.unregister_all_drop_regs(dead);
        let backend = self.conn.backend();
        self.state.grab_stack.clear();
        for key in self.creation_order.drain(..).rev() {
            if let Some(proxies) = self.popups.remove(&key) {
                let cb = self.state.frame_callbacks.remove(&key).map(|(_, c)| c);
                proxies.destroy(dead, &backend, cb);
            }
        }
        for (key, proxies) in self.popups.drain() {
            let cb = self.state.frame_callbacks.remove(&key).map(|(_, c)| c);
            proxies.destroy(dead, &backend, cb);
        }
        for (_, (_, cb)) in self.state.frame_callbacks.drain() {
            if dead {
                std::mem::forget(cb);
            } else {
                backend.destroy_object(&cb.id()).ok();
            }
        }
    }

    /// Marks the foreign display connection dead and immediately abandons every live popup's GPU
    /// surface in reverse creation order without touching `libwayland-client`.
    #[doc(hidden)] pub fn mark_dead(&mut self) -> Option<DisplayQueueWatch> {
        self.dead = true;
        self.state.tearing_down = true;
        self.state.wakers_by_host.clear();
        self.notify_display_lost_once();
        self.drain_all_popups(true);
        self.state.staged.clear();
        self.state.key_suppressor.clear_all();
        self.state.surface_to_popup.clear();
        self.state.active_hosts.clear();
        self.watch.take()
    }

    #[doc(hidden)] pub fn drain_for_host(
        &mut self,
        host_id: u64,
    ) -> (Vec<WirePopupEvent>, Vec<Rc<dyn Fn()>>) {
        let wakers = self.drain_pending();
        let events = self
            .state
            .events_by_host
            .remove(&host_id)
            .map(Vec::from)
            .unwrap_or_default();
        (events, wakers)
    }
}

impl Drop for DisplayPopups {
    fn drop(&mut self) {
        self.state.tearing_down = true;
        self.state.wakers_by_host.clear();
        drop(self.watch.take());
        if self.dead || foreign_connection_is_dead(&self.conn) {
            self.drain_all_popups(true);
            forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        // Reverse `creation_order` destroys every child (grabbed or ungrabbed) strictly before its
        // parent AND unwinds `grab_stack` topmost-first (since `grab_stack` is a subsequence of
        // `creation_order`).
        self.drain_all_popups(false);
        if let Some((_, fm)) = self.state.fractional_scale_manager.take() {
            fm.destroy();
        }
        if let Some((_, vp)) = self.state.viewporter.take() {
            vp.destroy();
        }
        let seat_names: Vec<u32> = self.state.seats.keys().copied().collect();
        for name in seat_names {
            self.state.remove_seat(name, &self.conn);
        }
        self.wm_base.destroy();
        if let Some(globals) = self.globals.take() {
            destroy_globals(&self.conn, globals);
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}
