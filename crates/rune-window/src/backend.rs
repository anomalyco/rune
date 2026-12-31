//! Concrete platform backend dispatch for `rune-window` (zero `Box<dyn>`, zero `Any` downcasts).

use raw_window_handle::{DisplayHandle, HandleError, WindowHandle};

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

/// Conditional `Send + Sync` bound: required on native targets for `wgpu::Surface` ownership,
/// relaxed on `wasm32` where DOM handles (`HtmlCanvasElement`) are single-threaded.
#[cfg(not(target_arch = "wasm32"))]
pub trait PlatformSendSync: Send + Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + Sync + ?Sized> PlatformSendSync for T {}

/// Conditional `Send + Sync` bound (no-op on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub trait PlatformSendSync {}
#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> PlatformSendSync for T {}

/// Static-dispatch display handle contract implemented by each OS backend.
pub(crate) trait DisplayBackend: Clone + Send + Sync {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError>;
}

/// Static-dispatch wake proxy contract implemented by each OS backend.
pub(crate) trait ProxyBackend<T: Send + 'static>: Clone + Send + Sync {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>>;
}

/// Static-dispatch top-level event loop contract implemented by each OS backend.
pub(crate) trait EventLoopBackend<T: Send + 'static>: Sized {
    fn create_proxy(&self) -> EventLoopProxy<T>;
    fn owned_display_handle(&self) -> OwnedDisplayHandle;
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError>;
    fn listen_device_events(&self, allowed: DeviceEvents);
    fn set_control_flow(&self, control_flow: ControlFlow);
    fn io_source_registry(&self) -> Option<crate::io_source::IoSourceRegistry> {
        None
    }
    fn run_app(
        self,
        app: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError>;
}

/// Static-dispatch active event-loop contract implemented by each OS backend.
pub(crate) trait ActiveLoopBackend {
    fn create_window(&self, attrs: WindowAttributes) -> Result<WindowInner, OsError>;
    fn available_monitors(&self) -> Vec<MonitorHandle>;
    fn primary_monitor(&self) -> Option<MonitorHandle>;
    fn listen_device_events(&self, allowed: DeviceEvents);
    fn system_theme(&self) -> Option<Theme>;
    fn set_control_flow(&self, control_flow: ControlFlow);
    fn control_flow(&self) -> ControlFlow;
    fn exit(&self);
    fn exiting(&self) -> bool;
    fn owned_display_handle(&self) -> OwnedDisplayHandle;
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError>;
}

/// Static-dispatch live OS window contract implemented by each OS backend.
///
/// Only cross-platform operations live here; platform-specific methods live directly as inherent
/// methods on each concrete backend handle and are called by `platform::<os>` traits without
/// vtables or `Any` downcasts.
pub(crate) trait WindowBackend: Send + Sync {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError>;
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError>;
    fn id(&self) -> WindowId;
    fn scale_factor(&self) -> f64;
    fn request_redraw(&self);
    fn pre_present_notify(&self) {}
    fn cancel_present_notify(&self) {}
    fn reset_dead_keys(&self) {}
    fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError>;
    fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError>;
    fn set_outer_position(&self, position: Position);
    fn inner_size(&self) -> PhysicalSize<u32>;
    fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>>;
    fn outer_size(&self) -> PhysicalSize<u32>;
    fn set_min_inner_size(&self, min_size: Option<Size>);
    fn set_max_inner_size(&self, max_size: Option<Size>);
    fn resize_increments(&self) -> Option<PhysicalSize<u32>> {
        None
    }
    fn set_resize_increments(&self, _increments: Option<Size>) {}
    fn set_title(&self, title: &str);
    fn title(&self) -> String;
    fn set_transparent(&self, transparent: bool);
    fn set_blur(&self, _blur: bool) {}
    fn set_visible(&self, visible: bool);
    fn is_visible(&self) -> Option<bool>;
    fn set_resizable(&self, resizable: bool);
    fn is_resizable(&self) -> bool;
    fn set_enabled_buttons(&self, buttons: WindowButtons);
    fn enabled_buttons(&self) -> WindowButtons;
    fn set_minimized(&self, minimized: bool);
    fn is_minimized(&self) -> Option<bool>;
    fn set_maximized(&self, maximized: bool);
    fn is_maximized(&self) -> bool;
    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>);
    fn fullscreen(&self) -> Option<Fullscreen>;
    fn set_decorations(&self, decorations: bool);
    fn is_decorated(&self) -> bool;
    fn set_window_level(&self, level: WindowLevel);
    fn set_window_icon(&self, _window_icon: Option<Icon>) {}
    fn set_ime_cursor_area(&self, position: Position, size: Size);
    fn set_ime_allowed(&self, allowed: bool);
    fn set_ime_purpose(&self, _purpose: ImePurpose) {}
    fn set_ime_private(&self, _private: bool) {}
    fn focus_window(&self);
    fn has_focus(&self) -> bool;
    fn request_user_attention(&self, _request_type: Option<UserAttentionType>) {}
    fn set_theme(&self, _theme: Option<Theme>) {}
    fn theme(&self) -> Option<Theme>;
    fn set_content_protected(&self, _protected: bool) {}
    fn set_cursor(&self, cursor: Cursor);
    fn set_cursor_position(&self, _position: Position) -> Result<(), ExternalError> {
        Err(ExternalError::NotSupported(NotSupportedError::new()))
    }
    fn set_cursor_grab(&self, _mode: CursorGrabMode) -> Result<(), ExternalError> {
        Err(ExternalError::NotSupported(NotSupportedError::new()))
    }
    fn set_cursor_visible(&self, visible: bool);
    fn drag_window(&self) -> Result<(), ExternalError> {
        Err(ExternalError::NotSupported(NotSupportedError::new()))
    }
    fn drag_resize_window(&self, _direction: ResizeDirection) -> Result<(), ExternalError> {
        Err(ExternalError::NotSupported(NotSupportedError::new()))
    }
    fn show_window_menu(&self, _position: Position) {}
    fn set_cursor_hittest(&self, _hittest: bool) -> Result<(), ExternalError> {
        Err(ExternalError::NotSupported(NotSupportedError::new()))
    }
    fn set_input_region(&self, _rects: Option<&[[i32; 4]]>) -> Result<(), ExternalError> {
        Err(ExternalError::NotSupported(NotSupportedError::new()))
    }
    fn current_monitor(&self) -> Option<MonitorHandle>;
    fn available_monitors(&self) -> Vec<MonitorHandle>;
    fn primary_monitor(&self) -> Option<MonitorHandle>;
}

#[cfg(all(target_os = "macos", feature = "macos"))]
pub(crate) use crate::macos::{
    event_loop::{
        MacOsActiveLoop as ActiveLoopInner, MacOsDisplayHandle as DisplayHandleInner,
        MacOsEventLoop as EventLoopInner, MacOsProxy as ProxyInner,
    },
    window::MacOsWindow as WindowInner,
};

#[cfg(all(target_os = "windows", feature = "windows"))]
pub(crate) use crate::win32::{
    event_loop::{
        Win32ActiveLoop as ActiveLoopInner, Win32DisplayHandle as DisplayHandleInner,
        Win32EventLoop as EventLoopInner, Win32EventLoopProxy as ProxyInner,
    },
    window::Win32Window as WindowInner,
};

#[cfg(all(target_arch = "wasm32", feature = "web"))]
pub(crate) use crate::web::{
    WebActiveLoop as ActiveLoopInner, WebDisplayHandleImpl as DisplayHandleInner,
    WebEventLoop as EventLoopInner, WebProxy as ProxyInner, WebWindow as WindowInner,
};

#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox",
    )),
    any(feature = "wayland", feature = "wayland-core", feature = "x11"),
))]
pub(crate) use crate::unix::{
    UnixActiveLoop as ActiveLoopInner, UnixDisplayHandle as DisplayHandleInner,
    UnixEventLoop as EventLoopInner, UnixProxy as ProxyInner, UnixWindow as WindowInner,
};

#[cfg(not(any(
    all(target_os = "macos", feature = "macos"),
    all(target_os = "windows", feature = "windows"),
    all(target_arch = "wasm32", feature = "web"),
    all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
        any(feature = "wayland", feature = "wayland-core", feature = "x11"),
    ),
)))]
mod stub {
    use std::marker::PhantomData;

    use raw_window_handle::{DisplayHandle, HandleError, WindowHandle};

    use crate::cursor::Cursor;
    use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
    use crate::event::DeviceEvents;
    use crate::event_loop::{
        ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError, EventLoopProxy, OsError,
        OwnedDisplayHandle,
    };
    use crate::monitor::MonitorHandle;
    use crate::window::{
        Fullscreen, Theme, WindowAttributes, WindowButtons, WindowId, WindowLevel,
    };

    use super::{
        ActiveLoopBackend, DisplayBackend, EventLoopBackend, ProxyBackend, WindowBackend,
    };

    /// Uninhabited zero-sized backend used when no OS backend feature is enabled.
    #[derive(Clone, Copy)]
    pub(crate) enum StubBackend {}

    /// Generic uninhabited backend for `EventLoop<T>` and `EventLoopProxy<T>` when stubbed.
    pub(crate) struct StubBackendGeneric<T>(StubBackend, PhantomData<fn() -> T>);

    impl<T> Clone for StubBackendGeneric<T> {
        fn clone(&self) -> Self {
            match self.0 {}
        }
    }

    impl DisplayBackend for StubBackend {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { match *self {} }
    }

    impl<T: Send + 'static> ProxyBackend<T> for StubBackendGeneric<T> {
        fn send_event(&self, _event: T) -> Result<(), EventLoopClosed<T>> { match self.0 {} }
    }

    impl<T: Send + 'static> EventLoopBackend<T> for StubBackendGeneric<T> {
        fn create_proxy(&self) -> EventLoopProxy<T> { match self.0 {} }
        fn owned_display_handle(&self) -> OwnedDisplayHandle { match self.0 {} }
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { match self.0 {} }
        fn listen_device_events(&self, _allowed: DeviceEvents) { match self.0 {} }
        fn set_control_flow(&self, _control_flow: ControlFlow) { match self.0 {} }
        fn run_app(self, _app: &mut dyn ApplicationHandler<T>) -> Result<(), EventLoopError> {
            match self.0 {}
        }
    }

    impl ActiveLoopBackend for StubBackend {
        fn create_window(&self, _attrs: WindowAttributes) -> Result<Self, OsError> { match *self {} }
        fn available_monitors(&self) -> Vec<MonitorHandle> { match *self {} }
        fn primary_monitor(&self) -> Option<MonitorHandle> { match *self {} }
        fn listen_device_events(&self, _allowed: DeviceEvents) { match *self {} }
        fn system_theme(&self) -> Option<Theme> { match *self {} }
        fn set_control_flow(&self, _control_flow: ControlFlow) { match *self {} }
        fn control_flow(&self) -> ControlFlow { match *self {} }
        fn exit(&self) { match *self {} }
        fn exiting(&self) -> bool { match *self {} }
        fn owned_display_handle(&self) -> OwnedDisplayHandle { match *self {} }
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { match *self {} }
    }

    impl WindowBackend for StubBackend {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> { match *self {} }
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> { match *self {} }
        fn id(&self) -> WindowId { match *self {} }
        fn scale_factor(&self) -> f64 { match *self {} }
        fn request_redraw(&self) { match *self {} }
        fn inner_position(&self) -> Result<PhysicalPosition<i32>, crate::event_loop::NotSupportedError> { match *self {} }
        fn outer_position(&self) -> Result<PhysicalPosition<i32>, crate::event_loop::NotSupportedError> { match *self {} }
        fn set_outer_position(&self, _position: Position) { match *self {} }
        fn inner_size(&self) -> PhysicalSize<u32> { match *self {} }
        fn request_inner_size(&self, _size: Size) -> Option<PhysicalSize<u32>> { match *self {} }
        fn outer_size(&self) -> PhysicalSize<u32> { match *self {} }
        fn set_min_inner_size(&self, _min_size: Option<Size>) { match *self {} }
        fn set_max_inner_size(&self, _max_size: Option<Size>) { match *self {} }
        fn set_title(&self, _title: &str) { match *self {} }
        fn title(&self) -> String { match *self {} }
        fn set_transparent(&self, _transparent: bool) { match *self {} }
        fn set_visible(&self, _visible: bool) { match *self {} }
        fn is_visible(&self) -> Option<bool> { match *self {} }
        fn set_resizable(&self, _resizable: bool) { match *self {} }
        fn is_resizable(&self) -> bool { match *self {} }
        fn set_enabled_buttons(&self, _buttons: WindowButtons) { match *self {} }
        fn enabled_buttons(&self) -> WindowButtons { match *self {} }
        fn set_minimized(&self, _minimized: bool) { match *self {} }
        fn is_minimized(&self) -> Option<bool> { match *self {} }
        fn set_maximized(&self, _maximized: bool) { match *self {} }
        fn is_maximized(&self) -> bool { match *self {} }
        fn set_fullscreen(&self, _fullscreen: Option<Fullscreen>) { match *self {} }
        fn fullscreen(&self) -> Option<Fullscreen> { match *self {} }
        fn set_decorations(&self, _decorations: bool) { match *self {} }
        fn is_decorated(&self) -> bool { match *self {} }
        fn set_window_level(&self, _level: WindowLevel) { match *self {} }
        fn set_ime_cursor_area(&self, _position: Position, _size: Size) { match *self {} }
        fn set_ime_allowed(&self, _allowed: bool) { match *self {} }
        fn focus_window(&self) { match *self {} }
        fn has_focus(&self) -> bool { match *self {} }
        fn theme(&self) -> Option<Theme> { match *self {} }
        fn set_cursor(&self, _cursor: Cursor) { match *self {} }
        fn set_cursor_visible(&self, _visible: bool) { match *self {} }
        fn current_monitor(&self) -> Option<MonitorHandle> { match *self {} }
        fn available_monitors(&self) -> Vec<MonitorHandle> { match *self {} }
        fn primary_monitor(&self) -> Option<MonitorHandle> { match *self {} }
    }
}

#[cfg(not(any(
    all(target_os = "macos", feature = "macos"),
    all(target_os = "windows", feature = "windows"),
    all(target_arch = "wasm32", feature = "web"),
    all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
        any(feature = "wayland", feature = "wayland-core", feature = "x11"),
    ),
)))]
pub(crate) use stub::{
    StubBackend as ActiveLoopInner, StubBackend as DisplayHandleInner,
    StubBackend as WindowInner, StubBackendGeneric as EventLoopInner,
    StubBackendGeneric as ProxyInner,
};