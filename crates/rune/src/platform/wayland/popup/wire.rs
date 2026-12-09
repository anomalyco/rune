//! Wayland wire backend for `platform/wayland/popup`: one shared `wl_compositor` / `xdg_wm_base`
//! controller per `wl_display` on winit's single event loop via [`watch_display_queue`].
//!
//! Lifetime & protocol invariants:
//! - Never spawns a second event loop or background reader thread.
//! - Keeps `wl_pointer` and `wl_keyboard` bound only while at least one popup is live, releasing
//!   both and dropping `DisplayQueueWatch` as soon as the last popup closes (zero idle wakeups).
//! - Destroys `xdg_positioner` immediately after `get_popup` or `reposition`.
//! - Calls `xdg_popup.grab` strictly before initial `wl_surface.commit()` (avoiding `invalid_grab`).
//! - Never attaches a buffer before `xdg_surface.configure` (avoiding `unconfigured_buffer`).
//! - Responds to `xdg_wm_base.ping` with `pong` immediately.
//! - Destroys each popup in strict `xdg_popup -> xdg_surface -> wl_surface` order, and destroys
//!   remaining popups in reverse creation order (topmost-first) before `xdg_wm_base.destroy()`.
//! - Routes queued events per owning host id so multi-window apps on one `wl_display` never steal
//!   each other's configure or dismissal events.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle, RawWindowHandle, WaylandWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::{Connection, EventQueue, Proxy};
use wayland_protocols::xdg::shell::client::xdg_positioner::{self, XdgPositioner};
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;
use winit::platform::wayland::WindowExtWayland;
use winit::window::Window;

mod dispatch;
pub(crate) use dispatch::{OpenWireResult, WireGrabRequest, WirePopupEvent, WirePopupKey};
use dispatch::{PopupProxies, QueueState, StagedConfigure};

use super::positioner::{XDG_SHELL_V3, XdgPositionerParams, buffer_scale_for_factor};
use crate::platform::wayland::drop::watch::{destroy_globals, seat_globals, wayland_ids};
use crate::platform::wayland::serial::{InputKind, wire as serial_wire};
use crate::platform::wayland::{
    drain_queue, foreign_connection_is_dead, forget_foreign_connection,
};
use crate::popup::{
    PopupAnchorEdge, PopupConstraintAdjustment, PopupFallbackReason, PopupGravity, PopupId,
    PopupInputKind, PopupPlacement,
};
use crate::window::display_queue::{DisplayQueueWatch, watch_display_queue};

thread_local! {
    /// One cached `xdg_wm_base` + `wl_compositor` popup controller per `wl_display` pointer on
    /// the UI thread, torn down in [`shutdown`] strictly before winit closes the display.
    static CONTROLLERS: RefCell<HashMap<usize, DisplaySlot>> = RefCell::new(HashMap::new());
}

enum DisplaySlot {
    Unsupported,
    Live(Box<DisplayPopups>),
}

struct DisplayPopups {
    display_ptr: usize,
    conn: Connection,
    globals: Option<GlobalList>,
    queue: EventQueue<QueueState>,
    state: QueueState,
    compositor: WlCompositor,
    wm_base: XdgWmBase,
    popups: HashMap<WirePopupKey, PopupProxies>,
    creation_order: Vec<WirePopupKey>,
    watch: Option<DisplayQueueWatch>,
    dead: bool,
    display_lost_emitted: bool,
}

impl DisplayPopups {
    #[allow(unsafe_code)]
    fn open(display_ptr: usize) -> DisplaySlot {
        // SAFETY: winit owns this `wl_display` for the lifetime of the event loop; all live
        // controllers are marked dead on display error / unwind and dropped in `shutdown()` before
        // winit closes `wl_display`.
        let backend = unsafe { Backend::from_foreign_display((display_ptr as *mut c_void).cast()) };
        let conn = Connection::from_backend(backend);
        let Ok((globals, mut queue)) = registry_queue_init::<QueueState>(&conn) else {
            return DisplaySlot::Unsupported;
        };
        let qh = queue.handle();
        let compositor = globals.bind::<WlCompositor, _, _>(&qh, 1..=6, ()).ok();
        let wm_base = globals.bind::<XdgWmBase, _, _>(&qh, 1..=6, ()).ok();
        let (Some(compositor), Some(wm_base)) = (compositor, wm_base) else {
            destroy_globals(&conn, globals);
            queue.flush().ok();
            return DisplaySlot::Unsupported;
        };
        let mut state = QueueState::new();
        for (name, version) in seat_globals(&globals) {
            state.bind_seat(globals.registry(), &qh, name, version);
        }
        // One initial roundtrip on lazy creation so initial `wl_seat.capabilities` are known.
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

    fn has_pending(&self) -> bool {
        !self.dead && self.queue.prepare_read().is_none()
    }

    fn notify_display_lost_once(&mut self) {
        if !self.display_lost_emitted {
            self.display_lost_emitted = true;
            self.state.broadcast_event(WirePopupEvent::DisplayLost);
        }
    }

    fn drain_pending(&mut self) {
        if self.is_dead() {
            self.notify_display_lost_once();
            return;
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
            self.notify_display_lost_once();
            return;
        }
        if self.state.needs_flush {
            self.state.needs_flush = false;
            if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
                self.dead = true;
                self.notify_display_lost_once();
            }
        }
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
                CONTROLLERS
                    .try_with(|map| {
                        if let Ok(mut m) = map.try_borrow_mut()
                            && let Some(DisplaySlot::Live(c)) = m.get_mut(&ptr)
                        {
                            c.drain_pending();
                        }
                    })
                    .ok();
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

    #[allow(unsafe_code)]
    fn wrap_parent_xdg_surface(&self, ptr: NonNull<c_void>) -> Option<XdgSurface> {
        // SAFETY: `ptr` is a live `xdg_surface` owned by winit on the same `wl_display`, borrowed
        // strictly for this synchronous UI-thread `get_popup` request. Dropping the Rust `XdgSurface`
        // proxy handle does not send `xdg_surface.destroy` over the wire.
        let id = unsafe { ObjectId::from_ptr(XdgSurface::interface(), ptr.as_ptr().cast()) }.ok()?;
        XdgSurface::from_id(&self.conn, id).ok()
    }

    fn open_popup(
        &mut self,
        key: WirePopupKey,
        root_parent_xdg: Option<NonNull<c_void>>,
        parent_popup: Option<PopupId>,
        placement: &PopupPlacement,
        scale_factor: f32,
        grab: Option<WireGrabRequest>,
    ) -> Result<OpenWireResult, PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        let version = self.wm_base.version();
        let params = XdgPositionerParams::from_placement(placement, scale_factor, version)
            .ok_or(PopupFallbackReason::InvalidPlacement)?;

        let parent_xdg = if let Some(parent_id) = parent_popup {
            let parent_key = WirePopupKey { host_id: key.host_id, popup_id: parent_id };
            self.popups
                .get(&parent_key)
                .map(|p| p.xdg_surface.clone())
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?
        } else {
            let ptr = root_parent_xdg.ok_or(PopupFallbackReason::ParentNotAvailable)?;
            self.wrap_parent_xdg_surface(ptr)
                .ok_or(PopupFallbackReason::ParentNotAvailable)?
        };

        let seat_for_grab = match grab {
            Some(req) => match self.state.seats.get(&req.seat) {
                Some(entry) => Some((entry.seat.clone(), req.serial)),
                None if req.required => return Err(PopupFallbackReason::StaleSerial),
                None => None,
            },
            None => None,
        };

        let qh = self.queue.handle();
        let wl_surface = self.compositor.create_surface(&qh, key);
        let surface_protocol_id = wl_surface.id().protocol_id();
        let xdg_surface = self.wm_base.get_xdg_surface(&wl_surface, &qh, key);
        let positioner = self.build_positioner(&params);
        let xdg_popup = xdg_surface.get_popup(Some(&parent_xdg), &positioner, &qh, key);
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
            key,
            StagedConfigure {
                requested_width: params.width,
                requested_height: params.height,
                x: 0,
                y: 0,
                width: params.width,
                height: params.height,
                has_popup_configure: false,
            },
        );
        self.state.surface_to_popup.insert(surface_protocol_id, key);
        *self.state.active_hosts.entry(key.host_id).or_insert(0) += 1;
        self.popups.insert(
            key,
            PopupProxies { wl_surface, surface_protocol_id, xdg_surface, xdg_popup },
        );
        self.creation_order.push(key);

        // Attach pointer/keyboard observation and display-queue watch lazily while popups live.
        self.state.sync_seat_input(&self.conn, &qh, true);
        self.ensure_watch();

        if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
            self.dead = true;
            let stale_watch = self.destroy_popup(key);
            drop(stale_watch);
            return Err(PopupFallbackReason::BackendError);
        }
        Ok(OpenWireResult {
            display_ptr: self.display_ptr,
            grab_attached,
            protocol_version: version,
        })
    }

    fn ack_configure(&mut self, key: WirePopupKey, serial: u32, width: f32, height: f32) {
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

    fn reposition(
        &mut self,
        key: WirePopupKey,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        let Some(proxies) = self.popups.get(&key) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        let version = proxies.xdg_popup.version();
        if version < XDG_SHELL_V3 {
            return Err(PopupFallbackReason::RepositionUnsupported);
        }
        let params = XdgPositionerParams::from_placement(placement, scale_factor, version)
            .ok_or(PopupFallbackReason::InvalidPlacement)?;
        let positioner = self.build_positioner(&params);
        proxies.xdg_popup.reposition(&positioner, token);
        positioner.destroy();
        if let Some(staged) = self.state.staged.get_mut(&key) {
            staged.requested_width = params.width;
            staged.requested_height = params.height;
        }
        if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
            self.dead = true;
            return Err(PopupFallbackReason::BackendError);
        }
        Ok(())
    }

    fn set_buffer_scale(&mut self, key: WirePopupKey, scale_factor: f32) {
        if self.is_dead() {
            return;
        }
        if let Some(proxies) = self.popups.get(&key)
            && proxies.wl_surface.version() >= 3
        {
            proxies
                .wl_surface
                .set_buffer_scale(buffer_scale_for_factor(scale_factor));
            self.queue.flush().ok();
        }
    }

    fn destroy_popup(&mut self, key: WirePopupKey) -> Option<DisplayQueueWatch> {
        self.creation_order.retain(|k| *k != key);
        self.state.staged.remove(&key);
        self.state.clear_focus_for_popup(key);
        if let Some(count) = self.state.active_hosts.get_mut(&key.host_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.state.active_hosts.remove(&key.host_id);
            }
        }
        let Some(proxies) = self.popups.remove(&key) else {
            return None;
        };
        self.state.surface_to_popup.remove(&proxies.surface_protocol_id);
        if !self.is_dead() {
            // Strict Wayland role teardown order: role -> xdg_surface -> wl_surface.
            proxies.xdg_popup.destroy();
            proxies.xdg_surface.destroy();
            proxies.wl_surface.destroy();
            if self.popups.is_empty() {
                let qh = self.queue.handle();
                self.state.sync_seat_input(&self.conn, &qh, false);
            }
            self.queue.flush().ok();
        }
        if self.popups.is_empty() {
            self.watch.take()
        } else {
            None
        }
    }

    fn with_raw_surface<R>(&self, key: WirePopupKey, f: impl FnOnce(RawWindowHandle) -> R) -> Option<R> {
        if self.dead {
            return None;
        }
        let proxies = self.popups.get(&key)?;
        let ptr = NonNull::new(proxies.wl_surface.id().as_ptr().cast())?;
        Some(f(RawWindowHandle::Wayland(WaylandWindowHandle::new(ptr))))
    }

    fn drain_for_host(&mut self, host_id: u64) -> Vec<WirePopupEvent> {
        self.drain_pending();
        self.state
            .events_by_host
            .remove(&host_id)
            .map(|q| q.into_iter().collect())
            .unwrap_or_default()
    }
}

impl Drop for DisplayPopups {
    fn drop(&mut self) {
        self.state.tearing_down = true;
        drop(self.watch.take());
        if self.dead || foreign_connection_is_dead(&self.conn) {
            forget_foreign_connection(&self.conn);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        // Destroy any surviving popups in strict reverse creation order (topmost-first).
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

/// Returns whether `window` is backed by a Wayland display with an `xdg_surface`.
pub(crate) fn window_is_wayland(window: &Window) -> bool {
    let Ok(display) = window.display_handle() else {
        return false;
    };
    matches!(display.as_raw(), RawDisplayHandle::Wayland(_)) && window.xdg_surface().is_some()
}

/// Attaches the shared unwatched `serial::wire` listener to `window` so trigger input serials are
/// recorded on winit's `wl_display` without spawning a second loop or waking on pointer motion.
pub(crate) fn attach_serial_guard(window: &Window) -> Option<serial_wire::SerialGuard> {
    serial_wire::attach_window(window)
}

/// Reads the latest user input serial captured on `window`'s display (draining only already-read
/// buffered events without blocking or touching the socket).
pub(crate) fn latest_window_serial(window: &Window) -> Option<(u32, u32, PopupInputKind)> {
    let (display_ptr, _) = wayland_ids(window)?;
    let cap = serial_wire::latest_input(display_ptr)?;
    let kind = match cap.kind {
        InputKind::Pointer => PopupInputKind::Pointer,
        InputKind::Touch => PopupInputKind::Touch,
        InputKind::Keyboard => PopupInputKind::Keyboard,
    };
    Some((cap.seat, cap.serial, kind))
}

/// Opens a Wayland `xdg_popup` parented either to `window`'s `xdg_surface` or to an existing open
/// `parent_popup` on the same display.
pub(crate) fn open_for_window(
    key: WirePopupKey,
    window: &Window,
    parent_popup: Option<PopupId>,
    placement: &PopupPlacement,
    scale_factor: f32,
    grab: Option<WireGrabRequest>,
) -> Result<OpenWireResult, PopupFallbackReason> {
    let display = window
        .display_handle()
        .map_err(|_| PopupFallbackReason::ParentNotAvailable)?;
    let raw_display = display.as_raw();
    if !matches!(raw_display, RawDisplayHandle::Wayland(_)) {
        return Err(PopupFallbackReason::UnsupportedBackend);
    }
    let parent_xdg = if parent_popup.is_none() {
        Some(window.xdg_surface().ok_or(PopupFallbackReason::ParentNotAvailable)?)
    } else {
        None
    };
    open_raw(key, raw_display, parent_xdg, parent_popup, placement, scale_factor, grab)
}

/// Low-level entry point for creating an `xdg_popup` from a raw Wayland display handle and parent
/// `xdg_surface` pointer (shared by [`open_for_window`] and Unix-socket-pair wire tests).
pub(crate) fn open_raw(
    key: WirePopupKey,
    display: RawDisplayHandle,
    parent_xdg_surface: Option<NonNull<c_void>>,
    parent_popup: Option<PopupId>,
    placement: &PopupPlacement,
    scale_factor: f32,
    grab: Option<WireGrabRequest>,
) -> Result<OpenWireResult, PopupFallbackReason> {
    let RawDisplayHandle::Wayland(wl_display) = display else {
        return Err(PopupFallbackReason::UnsupportedBackend);
    };
    let display_ptr = wl_display.display.as_ptr() as usize;
    CONTROLLERS.with(|cell| {
        let mut map = cell.borrow_mut();
        let slot = map
            .entry(display_ptr)
            .or_insert_with(|| DisplayPopups::open(display_ptr));
        match slot {
            DisplaySlot::Unsupported => Err(PopupFallbackReason::MissingCompositorProtocol),
            DisplaySlot::Live(controller) => controller.open_popup(
                key,
                parent_xdg_surface,
                parent_popup,
                placement,
                scale_factor,
                grab,
            ),
        }
    })
}

pub(crate) fn ack_configure(display_ptr: usize, key: WirePopupKey, serial: u32, width: f32, height: f32) {
    CONTROLLERS
        .try_with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut()
                && let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr)
            {
                controller.ack_configure(key, serial, width, height);
            }
        })
        .ok();
}

pub(crate) fn reposition(
    display_ptr: usize,
    key: WirePopupKey,
    placement: &PopupPlacement,
    scale_factor: f32,
    token: u32,
) -> Result<(), PopupFallbackReason> {
    CONTROLLERS
        .try_with(|cell| {
            let mut map = cell.borrow_mut();
            let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr) else {
                return Err(PopupFallbackReason::BackendError);
            };
            controller.reposition(key, placement, scale_factor, token)
        })
        .unwrap_or(Err(PopupFallbackReason::BackendError))
}

pub(crate) fn set_buffer_scale(display_ptr: usize, key: WirePopupKey, scale_factor: f32) {
    CONTROLLERS
        .try_with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut()
                && let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr)
            {
                controller.set_buffer_scale(key, scale_factor);
            }
        })
        .ok();
}

pub(crate) fn destroy_popup(display_ptr: usize, key: WirePopupKey) {
    let dropped_watch = CONTROLLERS
        .try_with(|cell| {
            let mut map = cell.try_borrow_mut().ok()?;
            let DisplaySlot::Live(controller) = map.get_mut(&display_ptr)? else {
                return None;
            };
            controller.destroy_popup(key)
        })
        .ok()
        .flatten();
    drop(dropped_watch);
}

pub(crate) fn with_raw_surface<R>(
    display_ptr: usize,
    key: WirePopupKey,
    f: impl FnOnce(RawWindowHandle) -> R,
) -> Option<R> {
    CONTROLLERS
        .try_with(|cell| {
            let map = cell.try_borrow().ok()?;
            let DisplaySlot::Live(controller) = map.get(&display_ptr)? else {
                return None;
            };
            controller.with_raw_surface(key, f)
        })
        .ok()
        .flatten()
}

pub(crate) fn drain_events(display_ptr: usize, host_id: u64) -> Vec<WirePopupEvent> {
    CONTROLLERS
        .try_with(|cell| {
            let Ok(mut map) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr) else {
                return Vec::new();
            };
            controller.drain_for_host(host_id)
        })
        .unwrap_or_default()
}

/// Drops any queued events retained for a dropped `PopupHost` instance.
pub(crate) fn forget_host(display_ptr: usize, host_id: u64) {
    CONTROLLERS
        .try_with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut()
                && let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr)
            {
                controller.state.events_by_host.remove(&host_id);
                controller.state.active_hosts.remove(&host_id);
            }
        })
        .ok();
}

/// Marks the popup controller for `display_ptr` dead so `Drop` never touches a freed `wl_display`.
pub(crate) fn mark_display_dead(display_ptr: usize) {
    CONTROLLERS
        .try_with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut()
                && let Some(DisplaySlot::Live(controller)) = map.get_mut(&display_ptr)
            {
                controller.dead = true;
            }
        })
        .ok();
}

/// Tears down all cached per-display Wayland popup controllers strictly before winit closes
/// `wl_display`.
pub(crate) fn shutdown() {
    let drained = CONTROLLERS
        .try_with(|cell| std::mem::take(&mut *cell.borrow_mut()))
        .unwrap_or_default();
    drop(drained);
}