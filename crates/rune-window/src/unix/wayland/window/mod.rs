//! Public Wayland window handle ([`WaylandWindow`]) and [`PlatformWindow`] implementation.

pub(crate) mod configure;
pub(crate) mod state;

pub(crate) use self::state::{
    FrameCallbackData, FrameCallbackState, WaylandWindowState, WindowPointerRef,
};

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use raw_window_handle::{
    DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle, WindowHandle,
};
use rune_wayland::{Connection, Proxy};
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;
use rune_wayland::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode as ZxdgDecoMode;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::xdg::shell::client::xdg_toplevel::{ResizeEdge, XdgToplevel};

use crate::backend::WindowBackend;
use crate::cursor::Cursor;
use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
#[cfg(feature = "wayland-full")]
use crate::event_loop::OsError;
use crate::event_loop::{ExternalError, NotSupportedError};
use crate::icon::Icon;
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::unix::poll_loop::WakePipe;
use crate::window::{
    AsyncRequestSerial, CursorGrabMode, Fullscreen, ImePurpose, ResizeDirection, Theme,
    UserAttentionType, WaylandWmState, WindowButtons, WindowId, WindowLevel,
};

use super::output::OutputInfo;
use super::state::ActivationTokenData;
use super::{logical_to_physical_rounded, make_window_id};
#[cfg(feature = "wayland-full")]
use self::configure::position_within_surface;
use self::configure::{XdgWindowStates, accept_requested_inner_size, resolve_has_server_decorations};

static ACTIVATION_SERIAL: AtomicU64 = AtomicU64::new(1);

/// Validates that `child` and `parent` belong to the exact same live `wl_display` connection
/// and are distinct windows before marshalling `xdg_toplevel.set_parent`.
#[inline]
pub(crate) const fn can_set_wayland_parent(
    child_display: usize,
    child_id: WindowId,
    parent_display: usize,
    parent_id: WindowId,
) -> bool {
    child_display != 0 && child_display == parent_display && child_id.0 != parent_id.0
}

/// Public Wayland window handle wrapped by [`crate::window::Window`].
pub struct WaylandWindow {
    pub(crate) window_id: WindowId,
    pub(crate) state: Arc<Mutex<WaylandWindowState>>,
    pub(crate) conn: Connection,
    pub(crate) monitors: Arc<Mutex<Vec<OutputInfo>>>,
    pub(crate) closed: Arc<AtomicBool>,
    pub(crate) redraw_requested: Arc<AtomicBool>,
    pub(crate) wake_pipe: Arc<WakePipe>,
}

impl WaylandWindow {
    pub(crate) fn new(
        state: Arc<Mutex<WaylandWindowState>>,
        conn: Connection,
        monitors: Arc<Mutex<Vec<OutputInfo>>>,
        closed: Arc<AtomicBool>,
        redraw_requested: Arc<AtomicBool>,
        wake_pipe: Arc<WakePipe>,
    ) -> Self {
        let window_id = make_window_id(&state.lock().unwrap().wl_surface);
        Self { window_id, state, conn, monitors, closed, redraw_requested, wake_pipe }
    }

    pub(crate) fn wayland_display_ptr(&self) -> Option<NonNull<c_void>> {
        NonNull::new(self.conn.backend().display_ptr().cast())
    }

    pub(crate) fn has_subcompositor(&self) -> bool {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).has_subcompositor.load(Ordering::Acquire)
    }

    pub(crate) fn wayland_surface_ptr(&self) -> Option<NonNull<c_void>> {
        let guard = self.state.lock().unwrap();
        NonNull::new(guard.wl_surface.id().as_ptr().cast())
    }

    pub(crate) fn wayland_surface_protocol_id(&self) -> u32 {
        self.state.lock().unwrap().wl_surface.id().protocol_id()
    }

    pub(crate) fn wayland_connection(&self) -> Connection {
        self.conn.clone()
    }

    pub(crate) fn wayland_surface(&self) -> WlSurface {
        self.state.lock().unwrap().wl_surface.clone()
    }

    pub(crate) fn wayland_toplevel(&self) -> XdgToplevel {
        self.state.lock().unwrap().xdg_toplevel.clone()
    }

    pub(crate) fn has_server_decorations(&self) -> bool {
        let st = self.state.lock().unwrap();
        resolve_has_server_decorations(st.decoration.is_some(), st.decorate, st.last_configure)
    }

    pub(crate) fn set_wayland_parent(&self, parent: Option<&WaylandWindow>) -> bool {
        let parent_toplevel = match parent {
            Some(p) => {
                let child_disp = self.conn.backend().display_ptr() as usize;
                let parent_disp = p.conn.backend().display_ptr() as usize;
                if !can_set_wayland_parent(child_disp, self.window_id, parent_disp, p.window_id) {
                    return false;
                }
                Some(p.state.lock().unwrap().xdg_toplevel.clone())
            }
            None => None,
        };
        let guard = self.state.lock().unwrap();
        guard.xdg_toplevel.set_parent(parent_toplevel.as_ref());
        self.conn.flush().ok();
        true
    }
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.wake_pipe.wake();
    }
}

impl WindowBackend for WaylandWindow {
    #[allow(unsafe_code)]
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let ptr = {
            let guard = self.state.lock().unwrap();
            NonNull::new(guard.wl_surface.id().as_ptr().cast())
        }
        .ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Wayland(WaylandWindowHandle::new(ptr));
        // SAFETY: `self.state` keeps the `wl_surface` live while `&self` is borrowed.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.conn.backend().display_ptr().cast())
            .ok_or(HandleError::Unavailable)?;
        let raw = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(ptr));
        // SAFETY: `self.conn` keeps the `wl_display*` alive while `&self` is borrowed.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
    fn id(&self) -> WindowId {
        self.window_id
    }

    fn scale_factor(&self) -> f64 {
        self.state.lock().unwrap().scale_factor
    }

    fn request_redraw(&self) {
        if !self.redraw_requested.swap(true, Ordering::AcqRel) {
            self.wake_pipe.wake();
        }
    }

    fn pre_present_notify(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .request_frame_callback(self.window_id);
    }

    fn cancel_present_notify(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancel_frame_callback();
    }

    fn reset_dead_keys(&self) {
        crate::unix::xkb::reset_dead_keys();
    }

    fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        Err(NotSupportedError::with_reason("Wayland does not expose global window positions"))
    }

    fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        Err(NotSupportedError::with_reason("Wayland does not expose global window positions"))
    }

    fn set_outer_position(&self, _position: Position) {}

    fn inner_size(&self) -> PhysicalSize<u32> {
        let st = self.state.lock().unwrap();
        logical_to_physical_rounded(st.size, st.scale_factor)
    }

    fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        let mut st = self.state.lock().unwrap();
        let (floating_target, accepted) = accept_requested_inner_size(
            size.to_logical::<u32>(st.scale_factor),
            st.initial_configure_done,
            st.last_configure,
            st.configured_resize_size,
            st.resizable,
            st.min_inner_size,
            st.max_inner_size,
        );
        st.floating_size = floating_target;
        let Some(logical) = accepted else {
            return Some(logical_to_physical_rounded(st.size, st.scale_factor));
        };
        st.size = logical;
        if !st.resizable {
            st.sync_size_constraints();
        }
        if !st.initial_configure_done {
            st.reload_opaque_region();
            st.conn.flush().ok();
            return None;
        }
        st.apply_window_geometry();
        st.apply_viewport();
        st.reload_opaque_region();
        let phys = logical_to_physical_rounded(logical, st.scale_factor);
        st.conn.flush().ok();
        self.redraw_requested.store(true, Ordering::Release);
        self.wake_pipe.wake();
        Some(phys)
    }

    fn outer_size(&self) -> PhysicalSize<u32> {
        self.inner_size()
    }

    fn set_min_inner_size(&self, min_size: Option<Size>) {
        let mut st = self.state.lock().unwrap();
        st.min_inner_size = min_size.map(|s| s.to_logical::<u32>(st.scale_factor));
        if st.sync_size_constraints() {
            st.conn.flush().ok();
        }
    }

    fn set_max_inner_size(&self, max_size: Option<Size>) {
        let mut st = self.state.lock().unwrap();
        st.max_inner_size = max_size.map(|s| s.to_logical::<u32>(st.scale_factor));
        if st.sync_size_constraints() {
            st.conn.flush().ok();
        }
    }

    fn set_title(&self, title: &str) {
        let mut st = self.state.lock().unwrap();
        st.title = title.to_owned();
        st.xdg_toplevel.set_title(st.title.clone());
        st.conn.flush().ok();
    }

    fn title(&self) -> String {
        self.state.lock().unwrap().title.clone()
    }

    fn set_transparent(&self, transparent: bool) {
        let mut st = self.state.lock().unwrap();
        if st.transparent != transparent {
            st.transparent = transparent;
            st.reload_opaque_region();
            st.conn.flush().ok();
        }
    }

    fn set_visible(&self, _visible: bool) {}

    fn is_visible(&self) -> Option<bool> {
        None
    }

    fn set_resizable(&self, resizable: bool) {
        let mut st = self.state.lock().unwrap();
        if st.resizable != resizable {
            st.resizable = resizable;
            if st.sync_size_constraints() {
                st.conn.flush().ok();
            }
        }
    }

    fn is_resizable(&self) -> bool {
        self.state.lock().unwrap().resizable
    }

    fn set_enabled_buttons(&self, buttons: WindowButtons) {
        self.state.lock().unwrap().enabled_buttons = buttons;
    }

    fn enabled_buttons(&self) -> WindowButtons {
        self.state.lock().unwrap().enabled_buttons
    }

    fn set_minimized(&self, minimized: bool) {
        if minimized {
            let st = self.state.lock().unwrap();
            st.xdg_toplevel.set_minimized();
            st.conn.flush().ok();
        }
    }

    fn is_minimized(&self) -> Option<bool> {
        None
    }

    fn set_maximized(&self, maximized: bool) {
        let st = self.state.lock().unwrap();
        if maximized {
            st.xdg_toplevel.set_maximized();
        } else {
            st.xdg_toplevel.unset_maximized();
        }
        st.conn.flush().ok();
    }

    fn is_maximized(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .last_configure
            .is_some_and(|c| c.states.contains(XdgWindowStates::MAXIMIZED))
    }

    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        let st = self.state.lock().unwrap();
        match fullscreen {
            Some(Fullscreen::Borderless(monitor)) => {
                let output = monitor.and_then(|m| {
                    let MonitorNativeId::Wayland(id) = *m.native_id_info() else {
                        return None;
                    };
                    self.monitors
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|o| o.global_name == id)
                        .map(|o| o.wl_output.clone())
                });
                st.xdg_toplevel.set_fullscreen(output.as_ref());
            }
            Some(Fullscreen::Exclusive(_)) => {
                st.xdg_toplevel.set_fullscreen(None);
            }
            None => st.xdg_toplevel.unset_fullscreen(),
        }
        st.conn.flush().ok();
    }

    fn fullscreen(&self) -> Option<Fullscreen> {
        let is_fs = self
            .state
            .lock()
            .unwrap()
            .last_configure
            .is_some_and(|c| c.states.contains(XdgWindowStates::FULLSCREEN));
        is_fs.then(|| Fullscreen::Borderless(self.current_monitor()))
    }

    fn set_decorations(&self, decorations: bool) {
        let mut st = self.state.lock().unwrap();
        st.decorate = decorations;
        if let Some(deco) = st.decoration.as_ref() {
            deco.set_mode(if decorations {
                ZxdgDecoMode::ServerSide
            } else {
                ZxdgDecoMode::ClientSide
            });
            st.conn.flush().ok();
        }
    }

    fn is_decorated(&self) -> bool {
        self.state.lock().unwrap().decorate
    }

    fn set_window_level(&self, _level: WindowLevel) {}

    fn set_window_icon(&self, window_icon: Option<Icon>) {
        #[cfg(feature = "wayland-full")]
        {
            let mut st = self.state.lock().unwrap();
            st.set_window_icon(window_icon);
            // xdg-toplevel-icon-v1 state is double-buffered; commit once configured so idle
            // windows apply runtime icon updates without waiting for the next drawn frame.
            if st.initial_configure_done {
                st.wl_surface.commit();
            }
            st.conn.flush().ok();
        }
        #[cfg(not(feature = "wayland-full"))]
        let _ = window_icon;
    }

    fn set_ime_cursor_area(&self, position: Position, size: Size) {
        #[cfg(feature = "wayland-full")]
        {
            let mut st = self.state.lock().unwrap();
            let pos = position.to_logical::<i32>(st.scale_factor);
            let sz = size.to_logical::<i32>(st.scale_factor);
            st.ime_cursor_area = Some((pos, sz));
            st.ime_cursor_dirty = true;
            self.wake_pipe.wake();
        }
        #[cfg(not(feature = "wayland-full"))]
        let _ = (position, size);
    }

    fn set_ime_allowed(&self, allowed: bool) {
        #[cfg(feature = "wayland-full")]
        {
            let mut st = self.state.lock().unwrap();
            if !allowed {
                st.ime_reset_pending = true;
            }
            if st.ime_allowed != allowed {
                st.ime_allowed = allowed;
                st.ime_config_dirty = true;
                self.wake_pipe.wake();
            }
        }
        #[cfg(not(feature = "wayland-full"))]
        let _ = allowed;
    }

    fn set_ime_purpose(&self, purpose: ImePurpose) {
        #[cfg(feature = "wayland-full")]
        {
            let mut st = self.state.lock().unwrap();
            if st.ime_purpose != purpose {
                st.ime_purpose = purpose;
                st.ime_config_dirty = true;
                self.wake_pipe.wake();
            }
        }
        #[cfg(not(feature = "wayland-full"))]
        let _ = purpose;
    }

    fn set_ime_private(&self, private: bool) {
        #[cfg(feature = "wayland-full")]
        {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.ime_private != private {
                st.ime_private = private;
                st.ime_config_dirty = true;
                self.wake_pipe.wake();
            }
        }
        #[cfg(not(feature = "wayland-full"))]
        let _ = private;
    }

    fn focus_window(&self) {}

    fn has_focus(&self) -> bool {
        self.state.lock().unwrap().has_focus()
    }

    fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        if request_type.is_none() {
            return;
        }
        let st = self.state.lock().unwrap();
        if let Some(act) = st.xdg_activation.as_ref() {
            let token = act.get_activation_token(&st.qh, ActivationTokenData::Attention(st.wl_surface.clone()));
            token.set_surface(&st.wl_surface);
            token.commit();
            st.conn.flush().ok();
        }
    }

    fn set_theme(&self, theme: Option<Theme>) {
        self.state.lock().unwrap().theme = theme;
    }

    fn theme(&self) -> Option<Theme> {
        self.state.lock().unwrap().theme
    }

    fn set_cursor(&self, cursor: Cursor) {
        let mut st = self.state.lock().unwrap();
        st.cursor = cursor;
        st.cursor_dirty = true;
        self.wake_pipe.wake();
    }

    fn set_cursor_position(&self, position: Position) -> Result<(), ExternalError> {
        #[cfg(not(feature = "wayland-full"))]
        {
            let _ = position;
            Err(ExternalError::NotSupported(NotSupportedError::new()))
        }
        #[cfg(feature = "wayland-full")]
        {
            let mut needs_redraw = false;
            {
                let st = self.state.lock().unwrap();
                let pos = position.to_logical::<f64>(st.scale_factor);
                if !pos.x.is_finite() || !pos.y.is_finite() {
                    return Err(ExternalError::Os(OsError::new("cursor position must be finite.")));
                }
                if st.cursor_grab_mode == CursorGrabMode::Locked {
                    let Some(locked) = st.locked_pointer.as_ref() else {
                        return Err(ExternalError::NotSupported(NotSupportedError::new()));
                    };
                    locked.set_cursor_position_hint(pos.x, pos.y);
                    st.conn.flush().ok();
                    needs_redraw = true;
                } else if let Some(warp) = st.pointer_warp.as_ref() {
                    if !position_within_surface(pos, st.size) {
                        return Err(ExternalError::Os(OsError::new(
                            "cursor position is outside the window.",
                        )));
                    }
                    let mut warped = false;
                    for p in &st.entered_pointers {
                        if let Some(serial) = p.latest_enter_serial {
                            warp.warp_pointer(&st.wl_surface, &p.pointer, pos.x, pos.y, serial);
                            warped = true;
                        }
                    }
                    if !warped {
                        return Err(ExternalError::Os(OsError::new(
                            "pointer is not over this window.",
                        )));
                    }
                    st.conn.flush().ok();
                } else if st.pointer_constraints.is_none() {
                    return Err(ExternalError::NotSupported(NotSupportedError::new()));
                } else {
                    return Err(ExternalError::Os(OsError::new(
                        "cursor position can be set only for locked cursor.",
                    )));
                }
            }
            if needs_redraw {
                self.request_redraw();
            }
            Ok(())
        }
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> {
        #[cfg(not(feature = "wayland-full"))]
        {
            match mode {
                CursorGrabMode::None => Ok(()),
                CursorGrabMode::Locked | CursorGrabMode::Confined => {
                    Err(ExternalError::NotSupported(NotSupportedError::new()))
                }
            }
        }
        #[cfg(feature = "wayland-full")]
        {
            let mut st = self.state.lock().unwrap();
            if st.cursor_grab_mode == mode {
                return Ok(());
            }
            if let Some(locked) = st.locked_pointer.take() {
                locked.destroy();
            }
            if let Some(confined) = st.confined_pointer.take() {
                confined.destroy();
            }
            match mode {
                CursorGrabMode::None => {}
                CursorGrabMode::Locked => {
                    let constraints = st
                        .pointer_constraints
                        .as_ref()
                        .ok_or_else(|| ExternalError::NotSupported(NotSupportedError::new()))?;
                    let pointer = st
                        .entered_pointers
                        .last()
                        .map(|p| p.pointer.clone())
                        .ok_or(ExternalError::Ignored)?;
                    st.locked_pointer = Some(constraints.lock_pointer(
                        &st.wl_surface,
                        &pointer,
                        None,
                        Lifetime::Persistent,
                        &st.qh,
                        (),
                    ));
                }
                CursorGrabMode::Confined => {
                    let constraints = st
                        .pointer_constraints
                        .as_ref()
                        .ok_or_else(|| ExternalError::NotSupported(NotSupportedError::new()))?;
                    let pointer = st
                        .entered_pointers
                        .last()
                        .map(|p| p.pointer.clone())
                        .ok_or(ExternalError::Ignored)?;
                    st.confined_pointer = Some(constraints.confine_pointer(
                        &st.wl_surface,
                        &pointer,
                        None,
                        Lifetime::Persistent,
                        &st.qh,
                        (),
                    ));
                }
            }
            st.cursor_grab_mode = mode;
            st.conn.flush().ok();
            Ok(())
        }
    }

    fn set_cursor_visible(&self, visible: bool) {
        let mut st = self.state.lock().unwrap();
        if st.cursor_visible != visible {
            st.cursor_visible = visible;
            st.cursor_dirty = true;
            self.wake_pipe.wake();
        }
    }

    fn drag_window(&self) -> Result<(), ExternalError> {
        let st = self.state.lock().unwrap();
        st.with_interactive_serial(|seat, serial| {
            st.xdg_toplevel._move(seat, serial);
        });
        st.conn.flush().ok();
        Ok(())
    }

    fn drag_resize_window(&self, direction: ResizeDirection) -> Result<(), ExternalError> {
        let edge = match direction {
            ResizeDirection::East => ResizeEdge::Right,
            ResizeDirection::North => ResizeEdge::Top,
            ResizeDirection::NorthEast => ResizeEdge::TopRight,
            ResizeDirection::NorthWest => ResizeEdge::TopLeft,
            ResizeDirection::South => ResizeEdge::Bottom,
            ResizeDirection::SouthEast => ResizeEdge::BottomRight,
            ResizeDirection::SouthWest => ResizeEdge::BottomLeft,
            ResizeDirection::West => ResizeEdge::Left,
        };
        let st = self.state.lock().unwrap();
        st.with_interactive_serial(|seat, serial| {
            st.xdg_toplevel.resize(seat, serial, edge);
        });
        st.conn.flush().ok();
        Ok(())
    }

    fn show_window_menu(&self, position: Position) {
        let st = self.state.lock().unwrap();
        let pos = position.to_logical::<i32>(st.scale_factor);
        st.with_interactive_serial(|seat, serial| {
            st.xdg_toplevel.show_window_menu(seat, serial, pos.x, pos.y);
        });
        st.conn.flush().ok();
    }

    fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> {
        self.set_input_region(if hittest { None } else { Some(&[]) })
    }

    fn set_input_region(&self, rects: Option<&[[i32; 4]]>) -> Result<(), ExternalError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match rects {
            None => {
                if st.input_region.is_none() {
                    return Ok(());
                }
                st.input_region = None;
                st.wl_surface.set_input_region(None);
            }
            Some(rects) => {
                let valid = || rects.iter().copied().filter(|&[_, _, w, h]| w > 0 && h > 0);
                if st.input_region.as_ref().is_some_and(|prev| valid().eq(prev.iter().copied())) {
                    return Ok(());
                }
                let buf: Vec<[i32; 4]> = valid().collect();
                let region = st.compositor.create_region(&st.qh, ());
                for &[x, y, w, h] in &buf {
                    region.add(x, y, w, h);
                }
                st.wl_surface.set_input_region(Some(&region));
                region.destroy();
                st.input_region = Some(buf);
            }
        }
        if st.initial_configure_done {
            st.wl_surface.commit();
        }
        st.conn.flush().ok();
        Ok(())
    }

    fn current_monitor(&self) -> Option<MonitorHandle> {
        let entered = self.state.lock().unwrap().entered_outputs.clone();
        let monitors = self.monitors.lock().unwrap();
        // Skip destroyed `wl_output`s so compositors like Sway that remove a global without
        // sending `wl_surface.leave` never return a dead monitor.
        entered
            .iter()
            .find_map(|out| monitors.iter().find(|m| m.wl_output == *out))
            .map(OutputInfo::to_monitor_handle)
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        self.monitors.lock().unwrap().iter().map(OutputInfo::to_monitor_handle).collect()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        None
    }
}

impl WaylandWindow {
    pub(crate) fn request_activation_token(&self) -> Result<AsyncRequestSerial, NotSupportedError> {
        let st = self.state.lock().unwrap();
        let Some(act) = st.xdg_activation.as_ref() else {
            return Err(NotSupportedError::with_reason("xdg_activation_v1 is not supported"));
        };
        let serial = AsyncRequestSerial::new(ACTIVATION_SERIAL.fetch_add(1, Ordering::Relaxed));
        let token =
            act.get_activation_token(&st.qh, ActivationTokenData::Request { window_id: self.window_id, serial });
        token.set_surface(&st.wl_surface);
        token.commit();
        st.conn.flush().ok();
        Ok(serial)
    }

    pub(crate) fn wayland_xdg_toplevel(&self) -> Option<NonNull<c_void>> {
        let st = self.state.lock().unwrap();
        NonNull::new(st.xdg_toplevel.id().as_ptr().cast())
    }

    pub(crate) fn wayland_xdg_surface(&self) -> Option<NonNull<c_void>> {
        let st = self.state.lock().unwrap();
        NonNull::new(st.xdg_surface.id().as_ptr().cast())
    }

    pub(crate) fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)> {
        let st = self.state.lock().unwrap();
        Some((0, 0, st.size.width, st.size.height))
    }

    pub(crate) fn wayland_content_corner_radius(&self) -> f32 {
        self.state.lock().unwrap().effective_corner_radius()
    }

    pub(crate) fn wayland_set_content_corner_radius(&self, radius: f32) {
        let mut st = self.state.lock().unwrap();
        let radius = Some(if radius.is_finite() && radius > 0.0 { radius } else { 0.0 });
        if st.content_corner_radius != radius {
            let prev = st.effective_corner_radius();
            st.content_corner_radius = radius;
            if st.effective_corner_radius() != prev {
                st.reload_opaque_region();
                st.conn.flush().ok();
            }
        }
    }

    pub(crate) fn wayland_has_client_side_frame(&self) -> bool {
        false
    }

    pub(crate) fn wayland_wm_state(&self) -> Option<WaylandWmState> {
        let st = self.state.lock().unwrap();
        let version = st.xdg_toplevel.version();
        st.last_configure.map(|c| c.wm_state(version))
    }

    pub(crate) fn wayland_pointer_position(&self) -> Option<(f64, f64)> {
        let pos = {
            let st = self.state.lock().unwrap();
            st.entered_pointers.last().map(|p| p.position)
        }?;
        (pos.x.is_finite() && pos.y.is_finite()).then_some((pos.x, pos.y))
    }
}