//! Public X11 window handle ([`X11Window`]) and [`PlatformWindow`] implementation.

pub(crate) mod inner;

pub(crate) use self::inner::{Visibility, X11WindowInner, X11WindowState};

use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;

use raw_window_handle::{
    DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, WindowHandle, XcbDisplayHandle,
    XcbWindowHandle,
};
use rune_x11::{
    self as x11,
    properties::WmHints,
    shape::{SK, SO},
    xproto::{self, ClipOrdering, ConfigureWindowAux, EventMask, PropMode},
};

use crate::backend::WindowBackend;
use crate::cursor::Cursor;
use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use crate::event_loop::{ExternalError, NotSupportedError, OsError};
use crate::icon::Icon;
use crate::monitor::MonitorHandle;
use crate::platform::x11::should_defer_x11_fullscreen;
use crate::window::{
    CursorGrabMode, Fullscreen, ResizeDirection, Theme, UserAttentionType, WindowButtons, WindowId,
    WindowLevel,
};

use super::cursor::free_cursor;
use super::hints::{cast_size_to_hint, move_to_fullscreen_monitor, set_motif_decorations};
use super::make_window_id;
use super::xim::ImeRequest;

/// Updates the saved pre-lock pointer position across a [`CursorGrabMode`] transition and returns
/// the window-local `(x, y)` to warp back to when leaving [`CursorGrabMode::Locked`] while focused.
pub(in crate::unix::x11) fn step_locked_cursor_pos(
    saved: &mut Option<(i16, i16)>,
    prev: CursorGrabMode,
    next: CursorGrabMode,
    queried: Option<(i16, i16)>,
    has_focus: bool,
    inner_size: PhysicalSize<u32>,
) -> Option<(i16, i16)> {
    match (prev, next) {
        (CursorGrabMode::Locked, CursorGrabMode::Locked) => None,
        (_, CursorGrabMode::Locked) => {
            *saved = queried;
            None
        }
        (CursorGrabMode::Locked, _) => {
            let (x, y) = saved.take()?;
            if !has_focus || inner_size.width == 0 || inner_size.height == 0 {
                return None;
            }
            let max_x = (inner_size.width - 1).min(i16::MAX as u32) as i16;
            let max_y = (inner_size.height - 1).min(i16::MAX as u32) as i16;
            Some((x.clamp(0, max_x), y.clamp(0, max_y)))
        }
        _ => {
            *saved = None;
            None
        }
    }
}

/// Public X11 window handle wrapped by [`crate::window::Window`].
pub struct X11Window {
    pub(crate) inner: Arc<X11WindowInner>,
    pub(crate) destroyed_tx: Sender<xproto::Window>,
}

impl Drop for X11Window {
    fn drop(&mut self) {
        self.inner.finish_dnd_offer(None);
        self.inner.destroy_sync_counter();
        if let Some(c) = self.inner.state.lock().unwrap().transient_cursor.take() {
            free_cursor(self.inner.xconn.xcb(), c);
        }
        let xcb = self.inner.xconn.xcb();
        xcb.destroy_window(self.inner.xwindow).ok();
        if let Ok(c) = xcb.free_colormap(self.inner.colormap) {
            c.ignore_error();
        }
        xcb.flush().ok();
        self.destroyed_tx.send(self.inner.xwindow).ok();
        self.inner.wake_pipe.wake();
    }
}

impl WindowBackend for X11Window {
    #[allow(unsafe_code)]
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let win = NonZeroU32::new(self.inner.xwindow).ok_or(HandleError::Unavailable)?;
        let mut handle = XcbWindowHandle::new(win);
        handle.visual_id = NonZeroU32::new(self.inner.visual_id);
        let raw = RawWindowHandle::Xcb(handle);
        // SAFETY: `self.inner` keeps the X11 window alive for the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.inner.xconn.xcb().get_raw_xcb_connection());
        let handle = XcbDisplayHandle::new(ptr, self.inner.xconn.default_screen_index() as i32);
        let raw = RawDisplayHandle::Xcb(handle);
        // SAFETY: `self.inner.xconn` keeps the `xcb_connection_t*` alive for `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
    fn id(&self) -> WindowId {
        make_window_id(self.inner.xwindow)
    }

    fn scale_factor(&self) -> f64 {
        self.inner.state.lock().unwrap().scale_factor
    }

    fn request_redraw(&self) {
        self.inner.redraw_requested.store(true, Ordering::Release);
        self.inner.wake_pipe.wake();
    }

    fn reset_dead_keys(&self) {
        crate::unix::xkb::reset_dead_keys();
    }

    fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        let root = self.inner.xconn.default_root().root;
        if let Ok(c) = self.inner.xconn.xcb().translate_coordinates(self.inner.xwindow, root, 0, 0)
        {
            if let Ok(rep) = c.reply() {
                return Ok(PhysicalPosition::new(i32::from(rep.dst_x), i32::from(rep.dst_y)));
            }
        }
        Ok(self.inner.state.lock().unwrap().inner_position)
    }

    fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        let pos = self.inner_position()?;
        let atoms = self.inner.xconn.atoms();
        if let Some(ext) = self.inner.xconn.get_property_u32(
            self.inner.xwindow,
            atoms._NET_FRAME_EXTENTS,
            xproto::AtomEnum::CARDINAL.into(),
        ) {
            return Ok(outer_pos_from_extents(pos, &ext));
        }
        Ok(pos)
    }

    fn set_outer_position(&self, position: Position) {
        let scale = self.scale_factor();
        let phys = position.to_physical::<i32>(scale);
        let (x, y) = (i32::from(clamp_x11_coord_i16(phys.x)), i32::from(clamp_x11_coord_i16(phys.y)));
        let update_hints = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.visibility != Visibility::Yes {
                st.initial_position = Some((x, y));
                true
            } else {
                false
            }
        };
        self.inner.xconn.xcb().configure_window(
            self.inner.xwindow,
            &ConfigureWindowAux::new().x(x).y(y),
        ).ok();
        if update_hints {
            self.inner.apply_normal_hints();
        }
        self.inner.xconn.xcb().flush().ok();
    }

    fn inner_size(&self) -> PhysicalSize<u32> {
        self.inner.state.lock().unwrap().inner_size
    }

    fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        let scale = self.scale_factor();
        let phys = size.to_physical::<u32>(scale);
        let w = clamp_x11_dim_u16(phys.width);
        let h = clamp_x11_dim_u16(phys.height);
        self.inner.xconn.xcb().configure_window(
            self.inner.xwindow,
            &ConfigureWindowAux::new().width(w).height(h),
        ).ok();
        self.inner.xconn.xcb().flush().ok();
        None
    }

    fn outer_size(&self) -> PhysicalSize<u32> {
        let sz = self.inner_size();
        let atoms = self.inner.xconn.atoms();
        if let Some(ext) = self.inner.xconn.get_property_u32(
            self.inner.xwindow,
            atoms._NET_FRAME_EXTENTS,
            xproto::AtomEnum::CARDINAL.into(),
        ) {
            if ext.len() >= 4 {
                return PhysicalSize::new(
                    sz.width.saturating_add(ext[0]).saturating_add(ext[1]),
                    sz.height.saturating_add(ext[2]).saturating_add(ext[3]),
                );
            }
        }
        sz
    }

    fn set_min_inner_size(&self, min_size: Option<Size>) {
        self.inner.state.lock().unwrap().min_inner_size = min_size;
        self.inner.apply_normal_hints();
        self.inner.xconn.xcb().flush().ok();
    }

    fn set_max_inner_size(&self, max_size: Option<Size>) {
        self.inner.state.lock().unwrap().max_inner_size = max_size;
        self.inner.apply_normal_hints();
        self.inner.xconn.xcb().flush().ok();
    }

    fn resize_increments(&self) -> Option<PhysicalSize<u32>> {
        let st = self.inner.state.lock().unwrap();
        let (w, h) = cast_size_to_hint(st.resize_increments?, st.scale_factor);
        Some(PhysicalSize::new(w.max(0) as u32, h.max(0) as u32))
    }

    fn set_resize_increments(&self, increments: Option<Size>) {
        self.inner.state.lock().unwrap().resize_increments = increments;
        self.inner.apply_normal_hints();
        self.inner.xconn.xcb().flush().ok();
    }

    fn set_title(&self, title: &str) {
        self.inner.state.lock().unwrap().title = title.to_owned();
        self.inner.apply_title(title);
        self.inner.xconn.xcb().flush().ok();
    }

    fn title(&self) -> String {
        self.inner.state.lock().unwrap().title.clone()
    }

    fn set_transparent(&self, _transparent: bool) {}

    fn set_visible(&self, visible: bool) {
        let mut st = self.inner.state.lock().unwrap();
        // Clear only `HIDDEN_UNMAPPED` so `OCCLUDED_REPORTED` survives until the next `MapNotify`.
        if visible {
            if st.visibility == Visibility::No {
                st.visibility = Visibility::YesWait;
                self.inner.hidden_state.fetch_and(!inner::HIDDEN_UNMAPPED, Ordering::AcqRel);
                drop(st);
                self.inner.xconn.xcb().map_window(self.inner.xwindow).ok();
                self.inner.xconn.xcb().flush().ok();
            }
        } else if st.visibility != Visibility::No {
            st.visibility = Visibility::No;
            st.pending_focus = false;
            self.inner.hidden_state.fetch_and(!inner::HIDDEN_UNMAPPED, Ordering::AcqRel);
            drop(st);
            self.inner.xconn.xcb().unmap_window(self.inner.xwindow).ok();
            self.inner.xconn.xcb().flush().ok();
        }
    }

    fn is_visible(&self) -> Option<bool> {
        Some(self.inner.state.lock().unwrap().visibility != Visibility::No)
    }

    fn set_resizable(&self, resizable: bool) {
        self.inner.state.lock().unwrap().resizable = resizable;
        self.inner.apply_normal_hints();
        self.inner.xconn.xcb().flush().ok();
    }

    fn is_resizable(&self) -> bool {
        self.inner.state.lock().unwrap().resizable
    }

    fn set_enabled_buttons(&self, buttons: WindowButtons) {
        self.inner.state.lock().unwrap().enabled_buttons = buttons;
    }

    fn enabled_buttons(&self) -> WindowButtons {
        self.inner.state.lock().unwrap().enabled_buttons
    }

    fn set_minimized(&self, minimized: bool) {
        if minimized {
            let root = self.inner.xconn.default_root().root;
            let atoms = self.inner.xconn.atoms();
            self.inner.xconn.send_client_msg(
                self.inner.xwindow,
                root,
                atoms.WM_CHANGE_STATE,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                [inner::WM_STATE_ICONIC, 0, 0, 0, 0],
            );
            self.inner.xconn.xcb().flush().ok();
        }
    }

    fn is_minimized(&self) -> Option<bool> {
        Some(self.inner.is_minimized())
    }

    fn set_maximized(&self, maximized: bool) {
        self.inner.apply_maximized(maximized);
    }

    fn is_maximized(&self) -> bool {
        let atoms = self.inner.xconn.atoms();
        self.inner
            .xconn
            .get_property_u32(
                self.inner.xwindow,
                atoms._NET_WM_STATE,
                xproto::AtomEnum::ATOM.into(),
            )
            .is_some_and(|s| {
                s.contains(&atoms._NET_WM_STATE_MAXIMIZED_HORZ)
                    && s.contains(&atoms._NET_WM_STATE_MAXIMIZED_VERT)
            })
    }

    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        let want_fs = fullscreen.is_some();
        let mut st = self.inner.state.lock().unwrap();
        if should_defer_x11_fullscreen(st.visibility) {
            let moved = if st.visibility == Visibility::No {
                let moved = move_to_fullscreen_monitor(
                    self.inner.xconn.xcb(),
                    self.inner.xwindow,
                    fullscreen.as_ref(),
                    st.inner_position,
                    st.inner_size,
                );
                if let Some((mx, my)) = moved {
                    let (ix, iy) = (i32::from(mx), i32::from(my));
                    st.inner_position = PhysicalPosition::new(ix, iy);
                    st.initial_position = Some((ix, iy));
                }
                moved.is_some()
            } else {
                false
            };
            st.desired_fullscreen = Some(fullscreen);
            if st.visibility == Visibility::No {
                let atoms = self.inner.xconn.atoms();
                if want_fs {
                    self.inner.update_unmapped_net_wm_state_locked(
                        &st,
                        &[atoms._NET_WM_STATE_FULLSCREEN],
                        &[],
                    );
                } else {
                    self.inner.update_unmapped_net_wm_state_locked(
                        &st,
                        &[],
                        &[atoms._NET_WM_STATE_FULLSCREEN],
                    );
                }
            }
            drop(st);
            if moved {
                self.inner.apply_normal_hints();
                self.inner.xconn.xcb().flush().ok();
            }
            return;
        }
        drop(st);
        self.inner.apply_fullscreen(fullscreen);
    }

    fn fullscreen(&self) -> Option<Fullscreen> {
        let atoms = self.inner.xconn.atoms();
        let is_fs = self
            .inner
            .xconn
            .get_property_u32(
                self.inner.xwindow,
                atoms._NET_WM_STATE,
                xproto::AtomEnum::ATOM.into(),
            )
            .is_some_and(|s| s.contains(&atoms._NET_WM_STATE_FULLSCREEN));
        is_fs.then(|| Fullscreen::Borderless(self.current_monitor()))
    }

    fn set_decorations(&self, decorations: bool) {
        self.inner.state.lock().unwrap().decorated = decorations;
        set_motif_decorations(
            self.inner.xconn.xcb(),
            self.inner.xconn.atoms(),
            self.inner.xwindow,
            decorations,
        );
        self.inner.xconn.xcb().flush().ok();
    }

    fn is_decorated(&self) -> bool {
        self.inner.state.lock().unwrap().decorated
    }

    fn set_window_level(&self, level: WindowLevel) {
        self.inner.apply_window_level(level);
    }

    fn set_window_icon(&self, window_icon: Option<Icon>) {
        self.inner.apply_window_icon(window_icon);
        self.inner.xconn.xcb().flush().ok();
    }

    fn set_ime_cursor_area(&self, position: Position, size: Size) {
        let scale = self.scale_factor();
        let pos = position.to_physical::<i32>(scale);
        let sz = size.to_physical::<i32>(scale);
        let (x, y) = ime_spot_coords(pos, sz);
        self.inner.ime_tx.send(ImeRequest::Position(self.inner.xwindow, x, y)).ok();
        self.inner.wake_pipe.wake();
    }

    fn set_ime_allowed(&self, allowed: bool) {
        self.inner.ime_tx.send(ImeRequest::Allow(self.inner.xwindow, allowed)).ok();
        self.inner.wake_pipe.wake();
    }

    fn focus_window(&self) {
        let vis = {
            let mut st = self.inner.state.lock().unwrap();
            match st.visibility {
                Visibility::YesWait => {
                    st.pending_focus = true;
                    return;
                }
                Visibility::Yes => {
                    st.pending_focus = false;
                    Visibility::Yes
                }
                Visibility::No => Visibility::No,
            }
        };
        if vis != Visibility::Yes {
            return;
        }
        let atoms = self.inner.xconn.atoms();
        let is_minimized = self
            .inner
            .xconn
            .get_property_u32(self.inner.xwindow, atoms.WM_STATE, atoms.CARD32)
            .is_some_and(|s| s.contains(&3 /* IconicState */));
        if !is_minimized {
            self.inner.request_x11_focus();
        }
    }

    fn has_focus(&self) -> bool {
        self.inner.state.lock().unwrap().has_focus
    }

    fn request_user_attention(&self, request_type: Option<UserAttentionType>) {
        let atoms = self.inner.xconn.atoms();
        self.inner.send_net_wm_state(
            u32::from(request_type.is_some()),
            atoms._NET_WM_STATE_DEMANDS_ATTENTION,
            0,
        );
        let mut hints = WmHints::get(self.inner.xconn.xcb(), self.inner.xwindow)
            .ok()
            .and_then(|c| c.reply().ok().flatten())
            .unwrap_or_default();
        hints.urgent = request_type.is_some();
        hints.set(self.inner.xconn.xcb(), self.inner.xwindow).ok();
        self.inner.xconn.xcb().flush().ok();
    }

    fn set_theme(&self, theme: Option<Theme>) {
        self.inner.state.lock().unwrap().theme = theme;
        let atoms = self.inner.xconn.atoms();
        match theme {
            Some(Theme::Dark) => {
                self.inner.xconn.xcb().change_property8(
                    PropMode::REPLACE,
                    self.inner.xwindow,
                    atoms._GTK_THEME_VARIANT,
                    atoms.UTF8_STRING,
                    b"dark",
                ).ok();
            }
            Some(Theme::Light) => {
                self.inner.xconn.xcb().change_property8(
                    PropMode::REPLACE,
                    self.inner.xwindow,
                    atoms._GTK_THEME_VARIANT,
                    atoms.UTF8_STRING,
                    b"light",
                ).ok();
            }
            None => {
                self.inner.xconn.xcb().delete_property(
                    self.inner.xwindow,
                    atoms._GTK_THEME_VARIANT,
                ).ok();
            }
        }
        self.inner.xconn.xcb().flush().ok();
    }

    fn theme(&self) -> Option<Theme> {
        self.inner.state.lock().unwrap().theme
    }

    fn set_cursor(&self, cursor: Cursor) {
        let visible = {
            let mut st = self.inner.state.lock().unwrap();
            st.cursor = cursor.clone();
            st.cursor_visible
        };
        self.inner.apply_cursor(&cursor, visible);
    }

    fn set_cursor_position(&self, position: Position) -> Result<(), ExternalError> {
        let scale = self.scale_factor();
        let phys = position.to_physical::<i32>(scale);
        let x = phys.x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let y = phys.y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        self.inner
            .xconn
            .xcb()
            .warp_pointer(x11::NONE, self.inner.xwindow, 0, 0, 0, 0, x, y)
            .map_err(|e| ExternalError::Os(OsError::new(format!("X11 warp_pointer failed: {e}"))))?
            .ignore_error();
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.cursor_grab == CursorGrabMode::Locked {
                st.locked_cursor_pos = Some((x, y));
            }
        }
        self.inner.xconn.xcb().flush().ok();
        Ok(())
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> {
        let xcb = self.inner.xconn.xcb();
        let prev = self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).cursor_grab;
        let queried = if mode == CursorGrabMode::Locked && prev != CursorGrabMode::Locked {
            xcb.query_pointer(self.inner.xwindow)
                .ok()
                .and_then(|c| c.reply().ok())
                .filter(|p| p.same_screen)
                .map(|p| (p.win_x, p.win_y))
        } else {
            None
        };
        let warp_back = |x: i16, y: i16| {
            if let Ok(c) = xcb.warp_pointer(x11::NONE, self.inner.xwindow, 0, 0, 0, 0, x, y) {
                c.ignore_error();
            }
        };
        match mode {
            CursorGrabMode::None => {
                let restore = {
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    let prev_mode = st.cursor_grab;
                    let (has_focus, inner_size) = (st.has_focus, st.inner_size);
                    st.cursor_grab = mode;
                    step_locked_cursor_pos(&mut st.locked_cursor_pos, prev_mode, mode, None, has_focus, inner_size)
                };
                if let Some((x, y)) = restore {
                    warp_back(x, y);
                }
                xcb.ungrab_pointer(x11::CURRENT_TIME).ok();
            }
            CursorGrabMode::Confined | CursorGrabMode::Locked => {
                let mask = EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION;
                xcb.grab_pointer(
                    true,
                    self.inner.xwindow,
                    mask,
                    xproto::GrabMode::ASYNC,
                    xproto::GrabMode::ASYNC,
                    self.inner.xwindow,
                    x11::NONE,
                    x11::CURRENT_TIME,
                )
                .map_err(|e| ExternalError::Os(OsError::new(format!("X11 grab_pointer failed: {e}"))))?
                .reply()
                .map_err(|e| ExternalError::Os(OsError::new(format!("X11 grab_pointer reply failed: {e}"))))?;
                let restore = {
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    let prev_mode = st.cursor_grab;
                    let (has_focus, inner_size) = (st.has_focus, st.inner_size);
                    st.cursor_grab = mode;
                    step_locked_cursor_pos(&mut st.locked_cursor_pos, prev_mode, mode, queried, has_focus, inner_size)
                };
                if let Some((x, y)) = restore {
                    warp_back(x, y);
                }
            }
        }
        xcb.flush().ok();
        Ok(())
    }

    fn set_cursor_visible(&self, visible: bool) {
        let cursor = {
            let mut st = self.inner.state.lock().unwrap();
            if st.cursor_visible == visible {
                return;
            }
            st.cursor_visible = visible;
            st.cursor.clone()
        };
        self.inner.apply_cursor(&cursor, visible);
    }

    fn drag_window(&self) -> Result<(), ExternalError> {
        let root = self.inner.xconn.default_root().root;
        let ptr = self
            .inner
            .xconn
            .xcb()
            .query_pointer(root)
            .map_err(|e| ExternalError::Os(OsError::new(format!("X11 query_pointer failed: {e}"))))?
            .reply()
            .map_err(|e| ExternalError::Os(OsError::new(format!("X11 query_pointer reply failed: {e}"))))?;
        self.inner.xconn.xcb().ungrab_pointer(x11::CURRENT_TIME).ok();
        let atoms = self.inner.xconn.atoms();
        self.inner.xconn.send_client_msg(
            self.inner.xwindow,
            root,
            atoms._NET_WM_MOVERESIZE,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            pack_net_wm_moveresize(ptr.root_x, ptr.root_y, 8 /* MOVE */),
        );
        self.inner.xconn.xcb().flush().ok();
        Ok(())
    }

    fn drag_resize_window(&self, direction: ResizeDirection) -> Result<(), ExternalError> {
        let dir = match direction {
            ResizeDirection::NorthWest => 0,
            ResizeDirection::North => 1,
            ResizeDirection::NorthEast => 2,
            ResizeDirection::East => 3,
            ResizeDirection::SouthEast => 4,
            ResizeDirection::South => 5,
            ResizeDirection::SouthWest => 6,
            ResizeDirection::West => 7,
        };
        let root = self.inner.xconn.default_root().root;
        let ptr = self
            .inner
            .xconn
            .xcb()
            .query_pointer(root)
            .map_err(|e| ExternalError::Os(OsError::new(format!("X11 query_pointer failed: {e}"))))?
            .reply()
            .map_err(|e| ExternalError::Os(OsError::new(format!("X11 query_pointer reply failed: {e}"))))?;
        self.inner.xconn.xcb().ungrab_pointer(x11::CURRENT_TIME).ok();
        let atoms = self.inner.xconn.atoms();
        self.inner.xconn.send_client_msg(
            self.inner.xwindow,
            root,
            atoms._NET_WM_MOVERESIZE,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            pack_net_wm_moveresize(ptr.root_x, ptr.root_y, dir),
        );
        self.inner.xconn.xcb().flush().ok();
        Ok(())
    }

    fn show_window_menu(&self, position: Position) {
        let scale = self.scale_factor();
        let pos = position.to_physical::<i32>(scale);
        let origin = self.inner_position().unwrap_or_default();
        let root = self.inner.xconn.default_root().root;
        let atoms = self.inner.xconn.atoms();
        self.inner.xconn.send_client_msg(
            self.inner.xwindow,
            root,
            atoms._GTK_SHOW_WINDOW_MENU,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            [2, origin.x.saturating_add(pos.x) as u32, origin.y.saturating_add(pos.y) as u32, 0, 0],
        );
        self.inner.xconn.xcb().flush().ok();
    }

    fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> {
        if !self.inner.xconn.shape_supported() {
            return Err(ExternalError::NotSupported(NotSupportedError::with_reason(
                "X11 SHAPE >= 1.1 is not supported",
            )));
        }
        let xcb = self.inner.xconn.xcb();
        if hittest {
            xcb.shape_mask(SO::SET, SK::INPUT, self.inner.xwindow, 0, 0, x11::NONE)
                .map_err(|e| ExternalError::Os(OsError::new(format!("X11 shape_mask failed: {e}"))))?
                .ignore_error();
        } else {
            xcb.shape_rectangles(
                SO::SET,
                SK::INPUT,
                ClipOrdering::UNSORTED,
                self.inner.xwindow,
                0,
                0,
                &[],
            )
            .map_err(|e| {
                ExternalError::Os(OsError::new(format!("X11 shape_rectangles failed: {e}")))
            })?
            .ignore_error();
        }
        xcb.flush().ok();
        Ok(())
    }

    fn current_monitor(&self) -> Option<MonitorHandle> {
        let pos = self.inner_position().unwrap_or_default();
        let sz = self.inner_size();
        let (cx, cy) = window_center_point(pos, sz);
        self.inner.xconn.monitor_at_point(cx, cy)
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        self.inner.xconn.available_monitors()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        self.inner.xconn.primary_monitor()
    }
}

/// Packs a `_NET_WM_MOVERESIZE` client-message payload, sign-extending negative root coordinates
/// into 32-bit two's-complement words instead of zero-extending through `u16`.
pub(crate) fn pack_net_wm_moveresize(root_x: i16, root_y: i16, direction: u32) -> [u32; 5] {
    [i32::from(root_x) as u32, i32::from(root_y) as u32, direction, 1, 1]
}

/// Clamps a 32-bit coordinate into the signed 16-bit X11 `INT16` range.
pub(crate) fn clamp_x11_coord_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Clamps a window dimension into the valid X11 `CARD16` range (`1..=u16::MAX`).
pub(crate) fn clamp_x11_dim_u16(v: u32) -> u32 {
    v.clamp(1, u32::from(u16::MAX))
}

/// Subtracts `_NET_FRAME_EXTENTS` (`[left, right, top, bottom]`) from an inner position without
/// wrapping large `CARDINAL` values into negative `i32` offsets.
pub(crate) fn outer_pos_from_extents(
    pos: PhysicalPosition<i32>,
    ext: &[u32],
) -> PhysicalPosition<i32> {
    if ext.len() < 4 {
        return pos;
    }
    let left = i32::try_from(ext[0]).unwrap_or(i32::MAX);
    let top = i32::try_from(ext[2]).unwrap_or(i32::MAX);
    PhysicalPosition::new(pos.x.saturating_sub(left), pos.y.saturating_sub(top))
}

/// Computes the clamped XIM spot location `(x, y)` from a physical cursor-area origin and size.
pub(crate) fn ime_spot_coords(pos: PhysicalPosition<i32>, sz: PhysicalSize<i32>) -> (i16, i16) {
    let x = clamp_x11_coord_i16(pos.x);
    let y = clamp_x11_coord_i16(pos.y.saturating_add(sz.height.max(0)));
    (x, y)
}

/// Returns the saturating center point of a window for monitor lookup.
pub(crate) fn window_center_point(pos: PhysicalPosition<i32>, sz: PhysicalSize<u32>) -> (i32, i32) {
    (
        pos.x.saturating_add((sz.width / 2) as i32),
        pos.y.saturating_add((sz.height / 2) as i32),
    )
}
