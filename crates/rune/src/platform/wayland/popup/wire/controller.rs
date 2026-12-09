//! Per-display `DisplayPopups` Wayland controller (`wl_compositor`, `xdg_wm_base`, display-wide
//! topmost `grab_stack`, lazy `wl_seat` input observation, and `DisplayQueueWatch` lifecycle).

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;

use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, EventQueue, Proxy};
use wayland_protocols::xdg::shell::client::xdg_positioner::{self, XdgPositioner};
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;

use super::super::positioner::{
    ParentGeometry, XDG_SHELL_V3, XdgPositionerParams, buffer_scale_for_factor,
    requires_viewport_scale,
};
use super::dispatch::{
    OpenWireResult, PopupProxies, QueueState, StagedConfigure, WireGrabRequest, WirePopupEvent,
    WirePopupKey,
};
use super::{CONTROLLERS, DisplaySlot, PENDING_WAKERS, RawOpenParams, drain_pending_and_wake};
use crate::platform::wayland::drop::watch::{destroy_globals, seat_globals};
use crate::platform::wayland::{
    drain_queue, foreign_connection_is_dead, forget_foreign_connection,
};
use crate::popup::{
    PopupAnchorEdge, PopupConstraintAdjustment, PopupFallbackReason, PopupGravity, PopupId,
    PopupPlacement,
};
use crate::window::display_queue::{DisplayQueueWatch, watch_display_queue};

pub(super) struct DisplayPopups {
    display_ptr: usize,
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    pub(super) state: QueueState,
    compositor: WlCompositor,
    wm_base: XdgWmBase,
    popups: HashMap<WirePopupKey, PopupProxies>,
    creation_order: Vec<WirePopupKey>,
    /// Single display-wide stack of grabbing popups (bottom-to-top) shared across all hosts on
    /// this `wl_display` to uphold Wayland's topmost-popup invariant.
    grab_stack: Vec<WirePopupKey>,
    watch: Option<DisplayQueueWatch>,
    pub(super) dead: bool,
    display_lost_emitted: bool,
}

impl DisplayPopups {
    /// Wraps a foreign `wl_display` pointer and binds `wl_compositor`, `xdg_wm_base`, and seats.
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

    fn build_positioner(&self, params: &XdgPositionerParams) -> XdgPositioner {
        let qh = self.queue.handle();
        let pos = self.wm_base.create_positioner(&qh, ());
        pos.set_size(params.width, params.height);
        pos.set_anchor_rect(
            params.anchor_x,
            params.anchor_y,
            params.anchor_width,
            params.anchor_height,
        );
        pos.set_anchor(to_wl_anchor(params.anchor));
        pos.set_gravity(to_wl_gravity(params.gravity));
        pos.set_constraint_adjustment(to_wl_constraints(params.constraints));
        pos.set_offset(params.offset_x, params.offset_y);
        if pos.version() >= XDG_SHELL_V3 {
            if params.reactive {
                pos.set_reactive();
            }
            if let Some((pw, ph)) = params.parent_size {
                pos.set_parent_size(pw, ph);
            }
            if let Some(serial) = params.parent_configure_serial {
                pos.set_parent_configure(serial);
            }
        }
        pos
    }

    /// # Safety
    /// `ptr` must be a live `xdg_surface*` on `self.conn` owned by the same UI thread.
    #[allow(unsafe_code)]
    unsafe fn wrap_parent_xdg_surface(&self, ptr: NonNull<c_void>) -> Option<XdgSurface> {
        // SAFETY: caller guarantees `ptr` is a live `xdg_surface*` on this display for the
        // duration of this synchronous call; dropping the Rust proxy does not send `.destroy()`.
        let id = unsafe { ObjectId::from_ptr(XdgSurface::interface(), ptr.as_ptr().cast()) }.ok()?;
        XdgSurface::from_id(&self.conn, id).ok()
    }

    fn resolve_seat_grab(
        &self,
        key: WirePopupKey,
        parent_popup: Option<PopupId>,
        grab: Option<WireGrabRequest>,
    ) -> Result<Option<(WlSeat, u32)>, PopupFallbackReason> {
        let Some(req) = grab else {
            return Ok(None);
        };
        let topmost_ok = match (self.grab_stack.last().copied(), parent_popup) {
            (None, None) => true,
            (Some(top), Some(pid)) => top == WirePopupKey { host_id: key.host_id, popup_id: pid },
            (None, Some(_)) | (Some(_), None) => false,
        };
        if !topmost_ok {
            return if req.required {
                let reason = if parent_popup.is_some() && self.grab_stack.is_empty() {
                    PopupFallbackReason::ParentNotGrabbed
                } else {
                    PopupFallbackReason::GrabNotTopmost
                };
                Err(reason)
            } else {
                Ok(None)
            };
        }
        match self.state.seats.get(&req.seat) {
            Some(entry) => Ok(Some((entry.seat.clone(), req.serial))),
            None if req.required => Err(PopupFallbackReason::StaleSerial),
            None => Ok(None),
        }
    }

    /// # Safety
    /// If `req.parent_popup` is `None`, `req.parent_xdg_surface` (when `Some`) must be a valid,
    /// live `xdg_surface*` belonging to `self.conn`.
    #[allow(unsafe_code)]
    pub(super) unsafe fn open_popup(
        &mut self,
        req: RawOpenParams<'_>,
    ) -> (Result<OpenWireResult, PopupFallbackReason>, Vec<Rc<dyn Fn()>>) {
        // Drain pending seat removals / capability updates before choosing the grab seat.
        let mut wakers = self.drain_pending();
        // SAFETY: caller contract forwarded directly to `open_popup_inner`.
        let res = unsafe { self.open_popup_inner(req) };
        wakers.extend(self.state.take_wakers_to_fire());
        (res, wakers)
    }

    /// # Safety
    /// Same preconditions as [`Self::open_popup`].
    #[allow(unsafe_code)]
    unsafe fn open_popup_inner(
        &mut self,
        req: RawOpenParams<'_>,
    ) -> Result<OpenWireResult, PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }

        let (parent_xdg, effective_parent_geom) = if let Some(parent_id) = req.parent_popup {
            let parent_key = WirePopupKey { host_id: req.key.host_id, popup_id: parent_id };
            let staged = self
                .state
                .staged
                .get(&parent_key)
                .filter(|s| s.configured)
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            let proxies = self
                .popups
                .get(&parent_key)
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            (
                proxies.xdg_surface.clone(),
                Some(ParentGeometry::zero_origin(staged.configured_width, staged.configured_height)),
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

        let seat_for_grab = self.resolve_seat_grab(req.key, req.parent_popup, req.grab)?;

        let qh = self.queue.handle();
        // Bind `wl_pointer` and `wl_keyboard` strictly BEFORE `get_popup`, `xdg_popup.grab`, and
        // initial `wl_surface.commit()` so focus-enter events emitted on map/grab are not missed.
        self.state.sync_seat_input(&self.conn, &qh, true);

        let wl_surface = self.compositor.create_surface(&qh, req.key);
        let surface_protocol_id = wl_surface.id().protocol_id();
        let xdg_surface = self.wm_base.get_xdg_surface(&wl_surface, &qh, req.key);
        let positioner = self.build_positioner(&params);
        let xdg_popup = xdg_surface.get_popup(Some(&parent_xdg), &positioner, &qh, req.key);
        positioner.destroy();

        // Explicit grab MUST precede the initial `wl_surface.commit()` (`invalid_grab`).
        let grab_attached = if let Some((seat, serial)) = seat_for_grab {
            xdg_popup.grab(&seat, serial);
            true
        } else {
            false
        };

        if wl_surface.version() >= 3 {
            wl_surface.set_buffer_scale(params.buffer_scale);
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
                configured: false,
                configured_width: params.width,
                configured_height: params.height,
                x: 0,
                y: 0,
                width: params.width,
                height: params.height,
                has_popup_configure: false,
            },
        );
        self.state.surface_to_popup.insert(surface_protocol_id, req.key);
        *self.state.active_hosts.entry(req.key.host_id).or_insert(0) += 1;
        self.popups.insert(
            req.key,
            PopupProxies { wl_surface, surface_protocol_id, xdg_surface, xdg_popup },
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

    pub(super) fn ack_configure(&mut self, key: WirePopupKey, serial: u32, width: f32, height: f32) {
        if self.is_dead() {
            return;
        }
        if let Some(proxies) = self.popups.get(&key) {
            proxies.xdg_surface.ack_configure(serial);
            let w = (width.round().clamp(1.0, i32::MAX as f32)) as i32;
            let h = (height.round().clamp(1.0, i32::MAX as f32)) as i32;
            proxies.xdg_surface.set_window_geometry(0, 0, w, h);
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
        let proxies = self
            .popups
            .get(&key)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        let version = proxies.xdg_popup.version();
        if version < XDG_SHELL_V3 {
            return Err(PopupFallbackReason::RepositionUnsupported);
        }
        // Nested popups clamp against their parent popup's zero-origin configured geometry, never
        // the root toplevel's CSD window geometry.
        let parent_geometry = match self.state.staged.get(&key).and_then(|s| s.parent_popup) {
            Some(parent_id) => {
                let pkey = WirePopupKey { host_id: key.host_id, popup_id: parent_id };
                self.state
                    .staged
                    .get(&pkey)
                    .map(|p| ParentGeometry::zero_origin(p.configured_width, p.configured_height))
                    .or_else(|| self.state.staged.get(&key).and_then(|s| s.parent_geometry))
            }
            None => root_window_geometry
                .or_else(|| self.state.staged.get(&key).and_then(|s| s.parent_geometry)),
        };
        let params =
            XdgPositionerParams::from_placement(placement, scale_factor, version, parent_geometry)
                .ok_or(PopupFallbackReason::InvalidPlacement)?;
        let positioner = self.build_positioner(&params);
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

    pub(super) fn set_buffer_scale(&mut self, key: WirePopupKey, scale_factor: f32) {
        if self.is_dead() {
            return;
        }
        if let Some(proxies) = self.popups.get(&key)
            && proxies.wl_surface.version() >= 3
        {
            let scale = if requires_viewport_scale(scale_factor) {
                1
            } else {
                buffer_scale_for_factor(scale_factor)
            };
            proxies.wl_surface.set_buffer_scale(scale);
            self.queue.flush().ok();
        }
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
        self.state.surface_to_popup.remove(&proxies.surface_protocol_id);
        if !dead {
            proxies.xdg_popup.destroy();
            proxies.xdg_surface.destroy();
            proxies.wl_surface.destroy();
        }
    }

    /// Destroys `key` strictly topmost-first on `grab_stack`; any grabbing popup above `key` is
    /// destroyed first and notified with `PopupDone` so `not_the_topmost_popup` never fires.
    pub(super) fn destroy_popup(
        &mut self,
        key: WirePopupKey,
    ) -> (Option<DisplayQueueWatch>, Vec<Rc<dyn Fn()>>) {
        let dead = self.is_dead();
        if let Some(pos) = self.grab_stack.iter().position(|k| *k == key) {
            let above: Vec<WirePopupKey> = self.grab_stack.drain((pos + 1)..).collect();
            for upper in above.into_iter().rev() {
                self.destroy_single_popup(upper, dead);
                self.state
                    .push_event(upper.host_id, WirePopupEvent::PopupDone { id: upper.popup_id });
            }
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
            forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        for key in self.grab_stack.drain(..).rev() {
            if let Some(proxies) = self.popups.remove(&key) {
                proxies.xdg_popup.destroy();
                proxies.xdg_surface.destroy();
                proxies.wl_surface.destroy();
            }
        }
        for key in self.creation_order.drain(..).rev() {
            if let Some(proxies) = self.popups.remove(&key) {
                proxies.xdg_popup.destroy();
                proxies.xdg_surface.destroy();
                proxies.wl_surface.destroy();
            }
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

fn to_wl_anchor(edge: PopupAnchorEdge) -> xdg_positioner::Anchor {
    match edge {
        PopupAnchorEdge::None => xdg_positioner::Anchor::None,
        PopupAnchorEdge::Top => xdg_positioner::Anchor::Top,
        PopupAnchorEdge::Bottom => xdg_positioner::Anchor::Bottom,
        PopupAnchorEdge::Left => xdg_positioner::Anchor::Left,
        PopupAnchorEdge::Right => xdg_positioner::Anchor::Right,
        PopupAnchorEdge::TopLeft => xdg_positioner::Anchor::TopLeft,
        PopupAnchorEdge::BottomLeft => xdg_positioner::Anchor::BottomLeft,
        PopupAnchorEdge::TopRight => xdg_positioner::Anchor::TopRight,
        PopupAnchorEdge::BottomRight => xdg_positioner::Anchor::BottomRight,
    }
}

fn to_wl_gravity(gravity: PopupGravity) -> xdg_positioner::Gravity {
    match gravity {
        PopupGravity::None => xdg_positioner::Gravity::None,
        PopupGravity::Top => xdg_positioner::Gravity::Top,
        PopupGravity::Bottom => xdg_positioner::Gravity::Bottom,
        PopupGravity::Left => xdg_positioner::Gravity::Left,
        PopupGravity::Right => xdg_positioner::Gravity::Right,
        PopupGravity::TopLeft => xdg_positioner::Gravity::TopLeft,
        PopupGravity::BottomLeft => xdg_positioner::Gravity::BottomLeft,
        PopupGravity::TopRight => xdg_positioner::Gravity::TopRight,
        PopupGravity::BottomRight => xdg_positioner::Gravity::BottomRight,
    }
}

fn to_wl_constraints(adj: PopupConstraintAdjustment) -> xdg_positioner::ConstraintAdjustment {
    let mut out = xdg_positioner::ConstraintAdjustment::empty();
    if adj.contains(PopupConstraintAdjustment::SLIDE_X) {
        out |= xdg_positioner::ConstraintAdjustment::SlideX;
    }
    if adj.contains(PopupConstraintAdjustment::SLIDE_Y) {
        out |= xdg_positioner::ConstraintAdjustment::SlideY;
    }
    if adj.contains(PopupConstraintAdjustment::FLIP_X) {
        out |= xdg_positioner::ConstraintAdjustment::FlipX;
    }
    if adj.contains(PopupConstraintAdjustment::FLIP_Y) {
        out |= xdg_positioner::ConstraintAdjustment::FlipY;
    }
    if adj.contains(PopupConstraintAdjustment::RESIZE_X) {
        out |= xdg_positioner::ConstraintAdjustment::ResizeX;
    }
    if adj.contains(PopupConstraintAdjustment::RESIZE_Y) {
        out |= xdg_positioner::ConstraintAdjustment::ResizeY;
    }
    out
}