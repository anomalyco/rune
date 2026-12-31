//! Concrete Unix desktop backend enums dispatching statically between Wayland and X11.

use raw_window_handle::{DisplayHandle, HandleError, WindowHandle};

use crate::backend::{
    ActiveLoopBackend, DisplayBackend, EventLoopBackend, ProxyBackend, WindowBackend,
};
use crate::cursor::Cursor;
use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use crate::event::DeviceEvents;
use crate::event_loop::{
    ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError, EventLoopProxy,
    ExternalError, NotSupportedError, OsError, OwnedDisplayHandle,
};
use crate::icon::Icon;
use crate::monitor::MonitorHandle;
use crate::window::{
    CursorGrabMode, Fullscreen, ImePurpose, ResizeDirection, Theme, UserAttentionType,
    WindowAttributes, WindowButtons, WindowId, WindowLevel,
};

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
use super::wayland::{
    WaylandOwnedDisplay, WaylandWindow,
    event_loop::{WaylandActiveLoop, WaylandEventLoop, WaylandProxy},
};
#[cfg(feature = "x11")]
use super::x11::{
    X11OwnedDisplay, X11Window,
    event_loop::{X11ActiveLoop, X11EventLoop, X11Proxy},
};

macro_rules! match_unix {
    ($self:expr, $inner:ident => $body:expr) => {
        match $self {
            #[cfg(any(feature = "wayland", feature = "wayland-core"))]
            Self::Wayland($inner) => $body,
            #[cfg(feature = "x11")]
            Self::X11($inner) => $body,
        }
    };
}

/// Concrete Unix display handle (Wayland and/or X11).
#[derive(Clone)]
pub(crate) enum UnixDisplayHandle {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    Wayland(WaylandOwnedDisplay),
    #[cfg(feature = "x11")]
    X11(X11OwnedDisplay),
}

impl DisplayBackend for UnixDisplayHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        match_unix!(self, inner => inner.display_handle())
    }
}

/// Concrete Unix event-loop wake proxy (Wayland and/or X11).
pub(crate) enum UnixProxy<T: Send + 'static> {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    Wayland(WaylandProxy<T>),
    #[cfg(feature = "x11")]
    X11(X11Proxy<T>),
}

impl<T: Send + 'static> Clone for UnixProxy<T> {
    fn clone(&self) -> Self {
        match self {
            #[cfg(any(feature = "wayland", feature = "wayland-core"))]
            Self::Wayland(p) => Self::Wayland(p.clone()),
            #[cfg(feature = "x11")]
            Self::X11(p) => Self::X11(p.clone()),
        }
    }
}

impl<T: Send + 'static> ProxyBackend<T> for UnixProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        match_unix!(self, inner => inner.send_event(event))
    }
}

/// Concrete Unix top-level event loop (Wayland and/or X11).
pub(crate) enum UnixEventLoop<T: Send + 'static> {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    Wayland(WaylandEventLoop<T>),
    #[cfg(feature = "x11")]
    X11(X11EventLoop<T>),
}

impl<T: Send + 'static> UnixEventLoop<T> {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    #[inline]
    pub(crate) fn is_wayland(&self) -> bool {
        matches!(self, Self::Wayland(_))
    }

    #[cfg(feature = "x11")]
    #[inline]
    pub(crate) fn is_x11(&self) -> bool {
        matches!(self, Self::X11(_))
    }
}

impl<T: Send + 'static> EventLoopBackend<T> for UnixEventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        match_unix!(self, inner => inner.create_proxy())
    }
    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        match_unix!(self, inner => inner.owned_display_handle())
    }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        match_unix!(self, inner => inner.display_handle())
    }
    fn listen_device_events(&self, allowed: DeviceEvents) {
        match_unix!(self, inner => inner.listen_device_events(allowed))
    }
    fn set_control_flow(&self, control_flow: ControlFlow) {
        match_unix!(self, inner => inner.set_control_flow(control_flow))
    }
    fn io_source_registry(&self) -> Option<crate::io_source::IoSourceRegistry> {
        match_unix!(self, inner => inner.io_source_registry())
    }
    fn run_app(self, app: &mut dyn ApplicationHandler<T>) -> Result<(), EventLoopError> {
        match_unix!(self, inner => inner.run_app(app))
    }
}

/// Concrete Unix active event-loop handle (Wayland and/or X11).
pub(crate) enum UnixActiveLoop {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    Wayland(WaylandActiveLoop),
    #[cfg(feature = "x11")]
    X11(X11ActiveLoop),
}

impl UnixActiveLoop {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    #[inline]
    pub(crate) fn as_wayland(&self) -> Option<&WaylandActiveLoop> {
        match self {
            Self::Wayland(w) => Some(w),
            #[cfg(feature = "x11")]
            Self::X11(_) => None,
        }
    }

    #[cfg(feature = "x11")]
    #[inline]
    pub(crate) fn is_x11(&self) -> bool {
        matches!(self, Self::X11(_))
    }

    pub(crate) fn read_activation_token_from_env(&self) -> Option<crate::window::ActivationToken> {
        match_unix!(self, inner => inner.read_activation_token_from_env())
    }
}

impl ActiveLoopBackend for UnixActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<UnixWindow, OsError> {
        match self {
            #[cfg(any(feature = "wayland", feature = "wayland-core"))]
            Self::Wayland(inner) => inner.create_window(attrs),
            #[cfg(feature = "x11")]
            Self::X11(inner) => inner.create_window(attrs),
        }
    }
    fn available_monitors(&self) -> Vec<MonitorHandle> {
        match_unix!(self, inner => inner.available_monitors())
    }
    fn primary_monitor(&self) -> Option<MonitorHandle> {
        match_unix!(self, inner => inner.primary_monitor())
    }
    fn listen_device_events(&self, allowed: DeviceEvents) {
        match_unix!(self, inner => inner.listen_device_events(allowed))
    }
    fn system_theme(&self) -> Option<Theme> {
        match_unix!(self, inner => inner.system_theme())
    }
    fn set_control_flow(&self, control_flow: ControlFlow) {
        match_unix!(self, inner => inner.set_control_flow(control_flow))
    }
    fn control_flow(&self) -> ControlFlow {
        match_unix!(self, inner => inner.control_flow())
    }
    fn exit(&self) {
        match_unix!(self, inner => inner.exit())
    }
    fn exiting(&self) -> bool {
        match_unix!(self, inner => inner.exiting())
    }
    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        match_unix!(self, inner => inner.owned_display_handle())
    }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        match_unix!(self, inner => inner.display_handle())
    }
}

/// Concrete Unix live window handle (Wayland and/or X11).
pub(crate) enum UnixWindow {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    Wayland(WaylandWindow),
    #[cfg(feature = "x11")]
    X11(X11Window),
}

impl UnixWindow {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    #[inline]
    pub(crate) fn as_wayland(&self) -> Option<&WaylandWindow> {
        match self {
            Self::Wayland(w) => Some(w),
            #[cfg(feature = "x11")]
            Self::X11(_) => None,
        }
    }

    #[cfg(feature = "x11")]
    #[inline]
    pub(crate) fn as_x11(&self) -> Option<&X11Window> {
        match self {
            Self::X11(w) => Some(w),
            #[cfg(any(feature = "wayland", feature = "wayland-core"))]
            Self::Wayland(_) => None,
        }
    }
}

impl WindowBackend for UnixWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> { match_unix!(self, w => w.window_handle()) }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { match_unix!(self, w => w.display_handle()) }
    fn id(&self) -> WindowId { match_unix!(self, w => w.id()) }
    fn scale_factor(&self) -> f64 { match_unix!(self, w => w.scale_factor()) }
    fn request_redraw(&self) { match_unix!(self, w => w.request_redraw()) }
    fn pre_present_notify(&self) { match_unix!(self, w => w.pre_present_notify()) }
    fn cancel_present_notify(&self) { match_unix!(self, w => w.cancel_present_notify()) }
    fn reset_dead_keys(&self) { match_unix!(self, w => w.reset_dead_keys()) }
    fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> { match_unix!(self, w => w.inner_position()) }
    fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> { match_unix!(self, w => w.outer_position()) }
    fn set_outer_position(&self, position: Position) { match_unix!(self, w => w.set_outer_position(position)) }
    fn inner_size(&self) -> PhysicalSize<u32> { match_unix!(self, w => w.inner_size()) }
    fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> { match_unix!(self, w => w.request_inner_size(size)) }
    fn outer_size(&self) -> PhysicalSize<u32> { match_unix!(self, w => w.outer_size()) }
    fn set_min_inner_size(&self, min_size: Option<Size>) { match_unix!(self, w => w.set_min_inner_size(min_size)) }
    fn set_max_inner_size(&self, max_size: Option<Size>) { match_unix!(self, w => w.set_max_inner_size(max_size)) }
    fn resize_increments(&self) -> Option<PhysicalSize<u32>> { match_unix!(self, w => w.resize_increments()) }
    fn set_resize_increments(&self, increments: Option<Size>) { match_unix!(self, w => w.set_resize_increments(increments)) }
    fn set_title(&self, title: &str) { match_unix!(self, w => w.set_title(title)) }
    fn title(&self) -> String { match_unix!(self, w => w.title()) }
    fn set_transparent(&self, transparent: bool) { match_unix!(self, w => w.set_transparent(transparent)) }
    fn set_blur(&self, blur: bool) { match_unix!(self, w => w.set_blur(blur)) }
    fn set_visible(&self, visible: bool) { match_unix!(self, w => w.set_visible(visible)) }
    fn is_visible(&self) -> Option<bool> { match_unix!(self, w => w.is_visible()) }
    fn set_resizable(&self, resizable: bool) { match_unix!(self, w => w.set_resizable(resizable)) }
    fn is_resizable(&self) -> bool { match_unix!(self, w => w.is_resizable()) }
    fn set_enabled_buttons(&self, buttons: WindowButtons) { match_unix!(self, w => w.set_enabled_buttons(buttons)) }
    fn enabled_buttons(&self) -> WindowButtons { match_unix!(self, w => w.enabled_buttons()) }
    fn set_minimized(&self, minimized: bool) { match_unix!(self, w => w.set_minimized(minimized)) }
    fn is_minimized(&self) -> Option<bool> { match_unix!(self, w => w.is_minimized()) }
    fn set_maximized(&self, maximized: bool) { match_unix!(self, w => w.set_maximized(maximized)) }
    fn is_maximized(&self) -> bool { match_unix!(self, w => w.is_maximized()) }
    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) { match_unix!(self, w => w.set_fullscreen(fullscreen)) }
    fn fullscreen(&self) -> Option<Fullscreen> { match_unix!(self, w => w.fullscreen()) }
    fn set_decorations(&self, decorations: bool) { match_unix!(self, w => w.set_decorations(decorations)) }
    fn is_decorated(&self) -> bool { match_unix!(self, w => w.is_decorated()) }
    fn set_window_level(&self, level: WindowLevel) { match_unix!(self, w => w.set_window_level(level)) }
    fn set_window_icon(&self, window_icon: Option<Icon>) { match_unix!(self, w => w.set_window_icon(window_icon)) }
    fn set_ime_cursor_area(&self, position: Position, size: Size) { match_unix!(self, w => w.set_ime_cursor_area(position, size)) }
    fn set_ime_allowed(&self, allowed: bool) { match_unix!(self, w => w.set_ime_allowed(allowed)) }
    fn set_ime_purpose(&self, purpose: ImePurpose) { match_unix!(self, w => w.set_ime_purpose(purpose)) }
    fn set_ime_private(&self, private: bool) { match_unix!(self, w => w.set_ime_private(private)) }
    fn focus_window(&self) { match_unix!(self, w => w.focus_window()) }
    fn has_focus(&self) -> bool { match_unix!(self, w => w.has_focus()) }
    fn request_user_attention(&self, request_type: Option<UserAttentionType>) { match_unix!(self, w => w.request_user_attention(request_type)) }
    fn set_theme(&self, theme: Option<Theme>) { match_unix!(self, w => w.set_theme(theme)) }
    fn theme(&self) -> Option<Theme> { match_unix!(self, w => w.theme()) }
    fn set_content_protected(&self, protected: bool) { match_unix!(self, w => w.set_content_protected(protected)) }
    fn set_cursor(&self, cursor: Cursor) { match_unix!(self, w => w.set_cursor(cursor)) }
    fn set_cursor_position(&self, position: Position) -> Result<(), ExternalError> { match_unix!(self, w => w.set_cursor_position(position)) }
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> { match_unix!(self, w => w.set_cursor_grab(mode)) }
    fn set_cursor_visible(&self, visible: bool) { match_unix!(self, w => w.set_cursor_visible(visible)) }
    fn drag_window(&self) -> Result<(), ExternalError> { match_unix!(self, w => w.drag_window()) }
    fn drag_resize_window(&self, direction: ResizeDirection) -> Result<(), ExternalError> { match_unix!(self, w => w.drag_resize_window(direction)) }
    fn show_window_menu(&self, position: Position) { match_unix!(self, w => w.show_window_menu(position)) }
    fn set_cursor_hittest(&self, hittest: bool) -> Result<(), ExternalError> { match_unix!(self, w => w.set_cursor_hittest(hittest)) }
    fn set_input_region(&self, rects: Option<&[[i32; 4]]>) -> Result<(), ExternalError> { match_unix!(self, w => w.set_input_region(rects)) }
    fn current_monitor(&self) -> Option<MonitorHandle> { match_unix!(self, w => w.current_monitor()) }
    fn available_monitors(&self) -> Vec<MonitorHandle> { match_unix!(self, w => w.available_monitors()) }
    fn primary_monitor(&self) -> Option<MonitorHandle> { match_unix!(self, w => w.primary_monitor()) }
}