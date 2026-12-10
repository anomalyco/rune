//! Per-display `DisplayPopups` Wayland controller (`wl_compositor`, `xdg_wm_base`, optional
//! `wp_viewporter` / `wp_fractional_scale_manager_v1`, display-wide topmost `grab_stack`, lazy
//! `wl_seat` input observation, Rune-owned popup GPU surface lifecycle, and `DisplayQueueWatch`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;

use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::{Connection, EventQueue, Proxy};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;

use super::super::positioner::{
    FRACTIONAL_SCALE_DENOMINATOR, ParentGeometry, XDG_SHELL_V3, XdgPositionerParams,
    buffer_scale_for_factor, compute_popup_buffer_layout, requires_viewport_scale,
};
use super::super::surface::PopupSurface;
use super::dispatch::QueueState;
use super::types::{
    FractionalSource, OpenWireResult, PopupProxies, StagedConfigure, StagedGeometry, SurfaceMode,
    WirePopupEvent, WirePopupKey, WirePopupPhase, WireScaleState, apply_wire_scale_state,
    build_positioner, cancel_frame_callback, collect_unwind_extras, find_singleton_global,
    reposition_parent_geometry, request_frame_callback, resolve_seat_grab,
};
use super::{CONTROLLERS, DisplaySlot, PENDING_WAKERS, RawOpenParams, drain_pending_and_wake};
use crate::platform::layer_shell_machine::frame_callback;
use crate::platform::wayland::drop::watch::{destroy_globals, seat_globals};
use crate::platform::wayland::{
    drain_queue, foreign_connection_is_dead, forget_foreign_connection,
};
use crate::popup::{PopupFallbackReason, PopupPlacement, PresentOutcome};
use crate::runtime::RuntimeCore;
use crate::window::display_queue::{DisplayQueueWatch, watch_display_queue};

pub(super) struct DisplayPopups {
    /// Declared FIRST so even if `Drop` panics mid-loop, every popup's `gpu_surface` (the first
    /// field of `PopupProxies`) drops strictly before `state`, `queue`, `globals`, and `conn`.
    popups: HashMap<WirePopupKey, PopupProxies>,
    creation_order: Vec<WirePopupKey>,
    /// Single display-wide stack of grabbing popups (bottom-to-top) shared across all hosts on
    /// this `wl_display` to uphold Wayland's topmost-popup invariant. Always a subsequence of
    /// `creation_order`.
    grab_stack: Vec<WirePopupKey>,
    watch: Option<DisplayQueueWatch>,
    pub(super) state: QueueState,
    wm_base: XdgWmBase,
    compositor: WlCompositor,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    conn: Connection,
    display_ptr: usize,
    pub(super) dead: bool,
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
    pub(super) unsafe fn open(display_ptr: usize) -> DisplaySlot {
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
            popups: HashMap::new(),
            creation_order: Vec::new(),
            grab_stack: Vec::new(),
            watch: None,
            dead: false,
            display_lost_emitted: false,
        }))
    }

    fn is_dead(&mut self) -> bool {
        if self.dead || foreign_connection_is_dead(&self.conn) {
            self.dead = true;
            true
        } else {
            false
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.dead && self.queue.prepare_read().is_none()
    }

    fn notify_display_lost_once(&mut self) {
        if !self.display_lost_emitted {
            self.display_lost_emitted = true;
            self.state.broadcast_event(WirePopupEvent::DisplayLost);
        }
    }

    pub(super) fn drain_pending(&mut self) -> Vec<Rc<dyn Fn()>> {
        if self.is_dead() {
            self.notify_display_lost_once();
            return self.state.take_wakers_to_fire();
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
            self.notify_display_lost_once();
            return self.state.take_wakers_to_fire();
        }
        if self.state.needs_flush {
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
    /// If `req.parent_popup` is `None`, `req.parent_xdg_surface` (when `Some`) must be a valid,
    /// live `xdg_surface*` belonging to `self.conn`.
    #[allow(unsafe_code)]
    pub(super) unsafe fn open_popup(
        &mut self,
        req: RawOpenParams<'_>,
        surface_mode: SurfaceMode,
    ) -> (
        Result<OpenWireResult, PopupFallbackReason>,
        Vec<Rc<dyn Fn()>>,
    ) {
        // Drain pending seat removals / capability updates before choosing the grab seat.
        let mut wakers = self.drain_pending();
        // SAFETY: caller contract forwarded directly to `open_popup_inner`.
        let res = unsafe { self.open_popup_inner(req, surface_mode) };
        wakers.extend(self.state.take_wakers_to_fire());
        (res, wakers)
    }

    /// # Safety
    /// Same preconditions as [`Self::open_popup`].
    #[allow(unsafe_code)]
    unsafe fn open_popup_inner(
        &mut self,
        req: RawOpenParams<'_>,
        surface_mode: SurfaceMode,
    ) -> Result<OpenWireResult, PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }

        let (parent_xdg, effective_parent_geom) = if let Some(parent_id) = req.parent_popup {
            let parent_key = WirePopupKey {
                host_id: req.key.host_id,
                popup_id: parent_id,
            };
            let (pw, ph) = self
                .state
                .staged
                .get(&parent_key)
                .and_then(|s| s.phase.mapped_size())
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            let proxies = self
                .popups
                .get(&parent_key)
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            (
                proxies.xdg_surface.clone(),
                Some(ParentGeometry::zero_origin(pw, ph)),
            )
        } else {
            let ptr = req
                .parent_xdg_surface
                .ok_or(PopupFallbackReason::ParentNotAvailable)?;
            // SAFETY: guaranteed by `open_popup` caller contract.
            let xdg = unsafe { self.wrap_parent_xdg_surface(ptr) }
                .ok_or(PopupFallbackReason::ParentNotAvailable)?;
            (xdg, req.parent_geometry)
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
            &self.grab_stack,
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
        let gpu_surface = match surface_mode {
            SurfaceMode::Wgpu => {
                // SAFETY: `self.display_ptr` and `wl_surface_ptr` are live on this owning UI
                // thread, and `PopupProxies::destroy` + declaration order drop the `wgpu::Surface`
                // strictly before `wl_surface.destroy` (or forget it if `self.dead`).
                match unsafe { PopupSurface::try_create(self.display_ptr, wl_surface_ptr) } {
                    Ok(s) => Some(s),
                    Err(reason) => {
                        wl_surface.destroy();
                        self.queue.flush().ok();
                        return Err(reason);
                    }
                }
            }
            #[cfg(test)]
            SurfaceMode::Factory(factory) => {
                match factory(self.display_ptr, wl_surface_ptr, surface_protocol_id) {
                    Ok(s) => Some(s),
                    Err(reason) => {
                        wl_surface.destroy();
                        self.queue.flush().ok();
                        return Err(reason);
                    }
                }
            }
            #[cfg(test)]
            SurfaceMode::NoneForWireTest => None,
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
        let xdg_popup = xdg_surface.get_popup(Some(&parent_xdg), &positioner, &qh, req.key);
        positioner.destroy();

        // Explicit grab MUST precede the initial `wl_surface.commit()` (`invalid_grab`).
        let grab_attached = if let Some((seat, serial)) = seat_for_grab {
            xdg_popup.grab(&seat, serial);
            true
        } else {
            false
        };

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
                requested_width: params.width,
                requested_height: params.height,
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
        if grab_attached {
            self.grab_stack.push(req.key);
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

    /// Acknowledges `xdg_surface.configure(serial)`, applies `set_window_geometry` and buffer /
    /// viewport scale atomically right before presenting the rendered `RuntimeCore` buffer, and
    /// transitions the wire phase to [`WirePopupPhase::Mapped`] only after commit succeeds.
    pub(super) fn commit_configured(
        &mut self,
        key: WirePopupKey,
        serial: u32,
        width: f32,
        height: f32,
        scale_factor: f32,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.present_inner(key, Some(serial), width, height, scale_factor, rt)
    }

    /// Presents an updated frame for an already-mapped popup without sending `ack_configure`.
    pub(super) fn present_frame(
        &mut self,
        key: WirePopupKey,
        width: f32,
        height: f32,
        scale_factor: f32,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.present_inner(key, None, width, height, scale_factor, rt)
    }

    fn present_inner(
        &mut self,
        key: WirePopupKey,
        configure_serial: Option<u32>,
        width: f32,
        height: f32,
        scale_factor: f32,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        let Some(staged) = self.state.staged.get_mut(&key) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        match (configure_serial, staged.phase) {
            (_, WirePopupPhase::Done) => return Err(PopupFallbackReason::ParentPopupNotMapped),
            (None, WirePopupPhase::PendingConfigure | WirePopupPhase::Configured { .. }) => {
                return Err(PopupFallbackReason::ParentPopupNotMapped);
            }
            _ => {}
        }
        // Gate subsequent commits on `wl_surface.frame` so hidden/occluded popups do not stall
        // in Mesa's 1 s FIFO acquire wait when `wp_fifo_v1` is absent.
        if !staged.frame_state.ready() {
            return Ok(PresentOutcome::DeferredForFrameCallback);
        }
        let Some(proxies) = self.popups.get_mut(&key) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        let PopupProxies {
            gpu_surface,
            viewport,
            xdg_surface,
            wl_surface,
            ..
        } = proxies;
        let Some(surface) = gpu_surface.as_mut() else {
            return Err(PopupFallbackReason::NoSurfaceRenderer);
        };
        // `wp_fractional_scale_v1` stays the sole authority once reported for this surface.
        let pref_120 = staged.scale_state.preferred_fractional_120();
        let eff_scale = pref_120.map_or(scale_factor, |s| {
            (f64::from(s) / f64::from(FRACTIONAL_SCALE_DENOMINATOR)) as f32
        });
        let layout = compute_popup_buffer_layout(
            width,
            height,
            eff_scale,
            pref_120,
            viewport.is_some(),
            wl_surface.version(),
            surface.max_texture_dim(),
        )?;
        let (queue, qh, backend) = (&self.queue, self.queue.handle(), self.conn.backend());
        let (scale_state, frame_state) = (&mut staged.scale_state, &mut staged.frame_state);
        let frame_callbacks = &mut self.state.frame_callbacks;
        let mut requested_cb = None;
        let res = surface.configure_and_present(layout, rt, &mut || {
            if let Some(serial) = configure_serial {
                xdg_surface.ack_configure(serial);
                xdg_surface.set_window_geometry(0, 0, layout.logical_width, layout.logical_height);
            }
            apply_wire_scale_state(wl_surface, viewport.as_ref(), scale_state, layout);
            requested_cb = request_frame_callback(
                key,
                wl_surface,
                &qh,
                &backend,
                frame_state,
                frame_callbacks,
            );
            queue.flush().ok();
        });
        match res {
            Ok(PresentOutcome::Presented) => {
                staged.phase = WirePopupPhase::Mapped {
                    width: layout.logical_width,
                    height: layout.logical_height,
                };
                if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
                    self.dead = true;
                    return Err(PopupFallbackReason::BackendError);
                }
                Ok(PresentOutcome::Presented)
            }
            Ok(d @ (PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback)) => Ok(d),
            Err(reason) => {
                if let Some(cb_id) = requested_cb {
                    let dead = foreign_connection_is_dead(&self.conn);
                    if dead {
                        self.dead = true;
                    }
                    cancel_frame_callback(key, cb_id, dead, &backend, frame_state, frame_callbacks);
                }
                Err(reason)
            }
        }
    }

    #[cfg(test)]
    pub(super) fn ack_configure(
        &mut self,
        key: WirePopupKey,
        serial: u32,
        width: f32,
        height: f32,
    ) {
        if self.is_dead() {
            return;
        }
        if let Some(proxies) = self.popups.get(&key) {
            proxies.xdg_surface.ack_configure(serial);
            let w = (width.round().clamp(1.0, i32::MAX as f32)) as i32;
            let h = (height.round().clamp(1.0, i32::MAX as f32)) as i32;
            proxies.xdg_surface.set_window_geometry(0, 0, w, h);
            if let Some(staged) = self.state.staged.get_mut(&key)
                && staged.phase != WirePopupPhase::Done
            {
                staged.phase = WirePopupPhase::Mapped {
                    width: w,
                    height: h,
                };
            }
            self.queue.flush().ok();
        }
    }

    pub(super) fn reposition(
        &mut self,
        key: WirePopupKey,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
        root_window_geometry: Option<ParentGeometry>,
    ) -> Result<(), PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        if self
            .state
            .staged
            .get(&key)
            .is_some_and(|s| s.phase == WirePopupPhase::Done)
        {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        let proxies = self
            .popups
            .get(&key)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        let version = proxies.xdg_popup.version();
        if version < XDG_SHELL_V3 {
            return Err(PopupFallbackReason::RepositionUnsupported);
        }
        let parent_geometry =
            reposition_parent_geometry(key, &self.state.staged, root_window_geometry);
        let params =
            XdgPositionerParams::from_placement(placement, scale_factor, version, parent_geometry)
                .ok_or(PopupFallbackReason::InvalidPlacement)?;
        let positioner = build_positioner(&self.wm_base, &self.queue.handle(), &params);
        proxies.xdg_popup.reposition(&positioner, token);
        positioner.destroy();
        if let Some(staged) = self.state.staged.get_mut(&key) {
            staged.parent_geometry = parent_geometry;
            staged.requested_width = params.width;
            staged.requested_height = params.height;
        }
        if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
            self.dead = true;
            return Err(PopupFallbackReason::BackendError);
        }
        Ok(())
    }

    pub(super) fn set_buffer_scale(
        &mut self,
        key: WirePopupKey,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        let Some(proxies) = self.popups.get(&key) else {
            return Ok(());
        };
        if proxies.viewport.is_some() {
            return Ok(());
        }
        if requires_viewport_scale(scale_factor) {
            return Err(PopupFallbackReason::UnsupportedFractionalScale);
        }
        let scale = buffer_scale_for_factor(scale_factor);
        if scale > 1 && proxies.wl_surface.version() < 3 {
            return Err(PopupFallbackReason::UnsupportedFractionalScale);
        }
        if proxies.wl_surface.version() >= 3
            && let Some(staged) = self.state.staged.get_mut(&key)
            && let WireScaleState::Integer { sent_buffer_scale } = &mut staged.scale_state
            && *sent_buffer_scale != Some(scale)
        {
            proxies.wl_surface.set_buffer_scale(scale);
            *sent_buffer_scale = Some(scale);
            self.queue.flush().ok();
        }
        Ok(())
    }

    fn destroy_single_popup(&mut self, key: WirePopupKey, dead: bool) {
        self.creation_order.retain(|k| *k != key);
        self.grab_stack.retain(|k| *k != key);
        self.state.staged.remove(&key);
        self.state.clear_focus_for_popup(key);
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
    pub(super) fn destroy_popup(
        &mut self,
        key: WirePopupKey,
    ) -> (Option<DisplayQueueWatch>, Vec<Rc<dyn Fn()>>) {
        let dead = self.is_dead();
        let extras = collect_unwind_extras(
            key,
            &self.creation_order,
            &self.grab_stack,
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

    /// Destroys or abandons all live popups in reverse `creation_order` (dropping every
    /// `gpu_surface` strictly before any pending frame callback or Wayland role/surface proxy).
    fn drain_all_popups(&mut self, dead: bool) {
        let backend = self.conn.backend();
        self.grab_stack.clear();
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
    pub(super) fn mark_dead(&mut self) -> Option<DisplayQueueWatch> {
        self.dead = true;
        self.state.tearing_down = true;
        self.state.wakers_by_host.clear();
        self.notify_display_lost_once();
        self.drain_all_popups(true);
        self.state.staged.clear();
        self.state.surface_to_popup.clear();
        self.state.active_hosts.clear();
        self.watch.take()
    }

    pub(super) fn drain_for_host(
        &mut self,
        host_id: u64,
    ) -> (Vec<WirePopupEvent>, Vec<Rc<dyn Fn()>>) {
        let wakers = self.drain_pending();
        let events = self
            .state
            .events_by_host
            .remove(&host_id)
            .map(|q| q.into_iter().collect())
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
