//! Linux X11 window and event-loop configuration and extension traits.

use crate::dpi::Size;
use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::UnixBackendPreference;
use crate::window::{Window, WindowAttributes, WindowLevel};

macro_rules! if_x11 {
    ($then:expr, else $fallback:expr) => {{
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
        { $then }
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11")))]
        { $fallback }
    }};
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
use crate::unix::x11::{X11Window, connection::XConnection, ops as x11_ops};

/// X11 visual identifier (`VisualID`).
pub type XVisualID = u32;

/// X11 window XID.
pub type XWindow = u32;

/// Connection-bound handle to the exact `XConnection` that created a window.
///
/// Holding this handle guarantees follow-up X11 requests (appmenu properties, overlay input SHAPE
/// regions, input focus, stacking order, root geometry) always target the originating connection
/// even if another `X11EventLoop` is constructed later.
#[derive(Clone)]
pub struct X11ConnectionHandle {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
    xconn: std::sync::Arc<XConnection>,
}

impl X11ConnectionHandle {
    /// Sets or clears `_KDE_NET_WM_APPMENU_*` properties for `xwindow` on this connection.
    pub fn set_appmenu(&self, xwindow: XWindow, service_and_path: Option<(&str, &str)>) -> bool {
        if_x11!(x11_ops::set_appmenu_on(&self.xconn, xwindow, service_and_path), else {
            let _ = (xwindow, service_and_path);
            false
        })
    }

    /// Sets X11 SHAPE input rectangles (`None` resets to full window) for `xwindow`.
    pub fn set_input_shape_rects(
        &self,
        xwindow: XWindow,
        rects: Option<&[(i16, i16, u16, u16)]>,
    ) -> bool {
        if_x11!(x11_ops::set_input_shape_on(&self.xconn, xwindow, rects), else {
            let _ = (xwindow, rects);
            false
        })
    }

    /// Sets X11 keyboard input focus (`InputFocus::PARENT`) on `xwindow`.
    pub fn set_input_focus(&self, xwindow: XWindow) -> bool {
        if_x11!(x11_ops::set_input_focus_on(&self.xconn, xwindow), else {
            let _ = xwindow;
            false
        })
    }

    /// Returns `(root_x, root_y, width, height)` for `xwindow` on this connection.
    pub fn root_geometry(&self, xwindow: XWindow) -> Option<(i32, i32, u32, u32)> {
        if_x11!(x11_ops::root_geometry_on(&self.xconn, xwindow), else {
            let _ = xwindow;
            None
        })
    }

    /// Returns `(root_x, root_y)` for `xwindow` on this connection.
    pub fn root_origin(&self, xwindow: XWindow) -> Option<(i32, i32)> {
        if_x11!(x11_ops::root_origin_on(&self.xconn, xwindow), else {
            let _ = xwindow;
            None
        })
    }

    /// Raises each window in `xwindows` in stacking order (`StackMode::ABOVE`) on this connection.
    pub fn raise_windows_in_order(&self, xwindows: &[XWindow]) {
        if_x11!(x11_ops::raise_windows_in_order_on(&self.xconn, xwindows), else {
            let _ = xwindows;
        })
    }
}

/// Raw EWMH / GTK window-manager properties read in one pipelined round-trip on the primary X11
/// connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11WmProperties {
    pub net_supported: Option<Vec<u32>>,
    pub frame_extents: Option<Vec<u32>>,
    pub client_edge_constraints: Option<Vec<u32>>,
    pub frame_edge_constraints: Option<Vec<u32>>,
    pub wm_state: Option<Vec<u32>>,
    pub allowed_actions: Option<Vec<u32>>,
    pub net_workarea: Option<Vec<u32>>,
    pub current_desktop: Option<u32>,
    pub has_wm_frame: bool,
    pub root_x: i32,
    pub root_y: i32,
    pub width: u32,
    pub height: u32,
    pub atom_gtk_edge_constraints: u32,
    pub atom_gtk_show_window_menu: u32,
    pub atom_action_minimize: u32,
    pub atom_action_maximize_horz: u32,
    pub atom_action_maximize_vert: u32,
    pub atom_action_fullscreen: u32,
    pub atom_action_close: u32,
    pub atom_state_maximized_horz: u32,
    pub atom_state_maximized_vert: u32,
    pub atom_state_fullscreen: u32,
}

/// EWMH `_NET_WM_WINDOW_TYPE` hint values.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum WindowType {
    Desktop,
    Dock,
    Toolbar,
    Menu,
    Utility,
    Splash,
    Dialog,
    DropdownMenu,
    PopupMenu,
    Tooltip,
    Notification,
    Combo,
    Dnd,
    #[default]
    Normal,
}

/// X11-specific window creation options stored in [`WindowAttributes::x11`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct X11WindowAttributes {
    pub visual_id: Option<XVisualID>,
    pub screen_id: Option<i32>,
    pub general_name: Option<String>,
    pub instance_name: Option<String>,
    pub override_redirect: bool,
    pub window_types: Vec<WindowType>,
    pub base_size: Option<Size>,
    pub embed_parent_window: Option<XWindow>,
}

/// X11-specific builders on [`WindowAttributes`].
pub trait WindowAttributesExtX11 {
    fn with_x11_visual(self, visual_id: XVisualID) -> Self;
    fn with_x11_screen(self, screen_id: i32) -> Self;
    fn with_name(self, general: impl Into<String>, instance: impl Into<String>) -> Self;
    fn with_override_redirect(self, override_redirect: bool) -> Self;
    fn with_x11_window_type(self, x11_window_types: Vec<WindowType>) -> Self;
    fn with_base_size<S: Into<Size>>(self, base_size: S) -> Self;
    fn with_embed_parent_window(self, parent_window_id: XWindow) -> Self;
}

impl WindowAttributesExtX11 for WindowAttributes {
    fn with_x11_visual(mut self, visual_id: XVisualID) -> Self { self.x11.visual_id = Some(visual_id); self }
    fn with_x11_screen(mut self, screen_id: i32) -> Self { self.x11.screen_id = Some(screen_id); self }
    fn with_name(mut self, general: impl Into<String>, instance: impl Into<String>) -> Self {
        self.x11.general_name = Some(general.into());
        self.x11.instance_name = Some(instance.into());
        self
    }
    fn with_override_redirect(mut self, override_redirect: bool) -> Self { self.x11.override_redirect = override_redirect; self }
    fn with_x11_window_type(mut self, x11_window_types: Vec<WindowType>) -> Self { self.x11.window_types = x11_window_types; self }
    fn with_base_size<S: Into<Size>>(mut self, base_size: S) -> Self { self.x11.base_size = Some(base_size.into()); self }
    fn with_embed_parent_window(mut self, parent_window_id: XWindow) -> Self { self.x11.embed_parent_window = Some(parent_window_id); self }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "x11"))]
#[inline]
fn as_x11_window(window: &Window) -> Option<&X11Window> {
    (window.platform() as &dyn std::any::Any).downcast_ref::<X11Window>()
}

/// X11-specific methods on [`Window`].
pub trait WindowExtX11 {
    fn x11_window_id(&self) -> Option<XWindow>;
    fn x11_visual_id(&self) -> Option<XVisualID>;
    fn x11_screen_id(&self) -> Option<usize>;
    fn x11_connection_handle(&self) -> Option<X11ConnectionHandle>;
    fn x11_ungrab_pointer(&self);
    fn set_x11_aspect_ratio(&self, ratio: Option<(i32, i32)>);
    fn set_x11_transient_for(&self, parent_xid: XWindow, modal: bool) -> Result<(), bool>;
    fn set_x11_skip_taskbar(&self, skip: Option<bool>, level: Option<WindowLevel>, before_remap: bool);
    fn set_x11_appmenu(&self, service_and_path: Option<(&str, &str)>) -> bool;
    fn has_x11_gtk_window_menu(&self) -> bool;
    fn show_x11_window_menu_at_root_or_offset(&self, window_offset: Option<(i32, i32)>) -> bool;
    fn activate_x11_startup(&self, active_data: [u32; 5], startup_chunks: &[(bool, [u8; 20])]) -> bool;
    fn read_x11_wm_properties(&self) -> Option<X11WmProperties>;
    fn has_x11_shape_extension(&self) -> bool;
    fn set_x11_input_shape_rects(&self, rects: Option<&[(i16, i16, u16, u16)]>) -> bool;
    fn set_x11_input_focus(&self) -> bool;
    fn raise_x11_above(&self);
    fn x11_root_geometry(&self) -> Option<(i32, i32, u32, u32)>;
    fn take_wm_state_changed(&self) -> bool;
    fn ack_sync_request(&self) -> bool;
}

impl WindowExtX11 for Window {
    fn x11_window_id(&self) -> Option<XWindow> {
        if_x11!(as_x11_window(self).map(|w| w.inner.xwindow), else None)
    }
    fn x11_visual_id(&self) -> Option<XVisualID> {
        if_x11!(as_x11_window(self).map(|w| w.inner.visual_id), else None)
    }
    fn x11_screen_id(&self) -> Option<usize> {
        if_x11!(as_x11_window(self).map(|w| w.inner.xconn.default_screen_index()), else None)
    }
    fn x11_connection_handle(&self) -> Option<X11ConnectionHandle> {
        if_x11!(
            as_x11_window(self).map(|w| X11ConnectionHandle {
                xconn: std::sync::Arc::clone(&w.inner.xconn),
            }),
            else None
        )
    }
    fn x11_ungrab_pointer(&self) {
        if_x11!(if let Some(w) = as_x11_window(self) { x11_ops::ungrab_pointer(&w.inner); }, else ())
    }
    fn set_x11_aspect_ratio(&self, ratio: Option<(i32, i32)>) {
        if_x11!(if let Some(w) = as_x11_window(self) { x11_ops::set_aspect_ratio(&w.inner, ratio); }, else { let _ = ratio; })
    }
    fn set_x11_transient_for(&self, parent_xid: XWindow, modal: bool) -> Result<(), bool> {
        if_x11!(
            as_x11_window(self).map_or(Err(false), |w| x11_ops::set_transient_for(&w.inner, parent_xid, modal)),
            else { let _ = (parent_xid, modal); Err(false) }
        )
    }
    fn set_x11_skip_taskbar(&self, skip: Option<bool>, level: Option<WindowLevel>, before_remap: bool) {
        if_x11!(
            if let Some(w) = as_x11_window(self) { x11_ops::set_skip_taskbar(&w.inner, skip, level, before_remap); },
            else { let _ = (skip, level, before_remap); }
        )
    }
    fn set_x11_appmenu(&self, service_and_path: Option<(&str, &str)>) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::set_appmenu(&w.inner, service_and_path)),
            else { let _ = service_and_path; false }
        )
    }
    fn has_x11_gtk_window_menu(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| x11_ops::has_gtk_window_menu(&w.inner)), else false)
    }
    fn show_x11_window_menu_at_root_or_offset(&self, window_offset: Option<(i32, i32)>) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::show_window_menu_at(&w.inner, window_offset)),
            else { let _ = window_offset; false }
        )
    }
    fn activate_x11_startup(&self, active_data: [u32; 5], startup_chunks: &[(bool, [u8; 20])]) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::activate_startup(&w.inner, active_data, startup_chunks)),
            else { let _ = (active_data, startup_chunks); false }
        )
    }
    fn read_x11_wm_properties(&self) -> Option<X11WmProperties> {
        if_x11!(as_x11_window(self).and_then(|w| x11_ops::read_wm_properties(&w.inner)), else None)
    }
    fn has_x11_shape_extension(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| w.inner.xconn.shape_supported()), else false)
    }
    fn set_x11_input_shape_rects(&self, rects: Option<&[(i16, i16, u16, u16)]>) -> bool {
        if_x11!(
            as_x11_window(self).is_some_and(|w| x11_ops::set_input_shape_rects(&w.inner, rects)),
            else { let _ = rects; false }
        )
    }
    fn set_x11_input_focus(&self) -> bool {
        if_x11!(as_x11_window(self).is_some_and(|w| x11_ops::set_input_focus(&w.inner)), else false)
    }
    fn raise_x11_above(&self) {
        if_x11!(if let Some(w) = as_x11_window(self) { x11_ops::raise_above(&w.inner); }, else ())
    }
    fn x11_root_geometry(&self) -> Option<(i32, i32, u32, u32)> {
        if_x11!(as_x11_window(self).and_then(|w| x11_ops::root_geometry(&w.inner)), else None)
    }
    fn take_wm_state_changed(&self) -> bool { self.platform().x11_take_wm_state_changed() }
    fn ack_sync_request(&self) -> bool { self.platform().x11_ack_sync_request() }
}

/// X11-specific methods on [`ActiveEventLoop`].
pub trait ActiveEventLoopExtX11 {
    fn is_x11(&self) -> bool;
}

impl ActiveEventLoopExtX11 for ActiveEventLoop {
    fn is_x11(&self) -> bool { self.platform().is_x11() }
}

/// X11-specific methods on [`EventLoop`].
pub trait EventLoopExtX11 {
    fn is_x11(&self) -> bool;
}

impl<T: Send + 'static> EventLoopExtX11 for EventLoop<T> {
    #[inline]
    fn is_x11(&self) -> bool { self.platform().is_x11() }
}

/// X11-specific builders on [`EventLoopBuilder`].
pub trait EventLoopBuilderExtX11 {
    fn with_x11(&mut self) -> &mut Self;
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
}

impl<T: Send + 'static> EventLoopBuilderExtX11 for EventLoopBuilder<T> {
    fn with_x11(&mut self) -> &mut Self {
        self.unix.backend = UnixBackendPreference::X11;
        self
    }
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self {
        self.unix.any_thread = any_thread;
        self
    }
}

/// X11-specific monitor identifier accessors on [`MonitorHandle`].
pub trait MonitorHandleExtX11 {
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtX11 for MonitorHandle {
    fn native_id(&self) -> u32 {
        match *self.native_id_info() {
            MonitorNativeId::X11(id) => id,
            _ => 0,
        }
    }
}

pub fn x11_query_root_pointer() -> Option<(i32, i32)> {
    if_x11!(x11_ops::query_root_pointer(), else None)
}
pub fn x11_randr_output_crtc(output: u32) -> Option<u32> {
    if_x11!(x11_ops::randr_output_crtc(output), else { let _ = output; None })
}
pub fn x11_work_area_raw() -> Option<(Vec<u32>, Option<u32>)> {
    if_x11!(x11_ops::work_area_raw(), else None)
}
pub fn x11_xsettings_and_resources(screen: Option<usize>) -> Option<(Option<Vec<u8>>, Option<String>)> {
    if_x11!(x11_ops::xsettings_and_resources(screen), else { let _ = screen; None })
}