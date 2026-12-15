//! Platform backend traits implemented by OS windowing backends (macOS, Win32, Web, Wayland/X11).

use std::any::Any;
use std::ffi::c_void;
use std::ptr::NonNull;

use raw_window_handle::{DisplayHandle, HandleError, WindowHandle};

use crate::cursor::{Cursor, CustomCursor, CustomCursorSource};
use crate::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use crate::event::DeviceEvents;
use crate::event_loop::{
    ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError, EventLoopProxy,
    ExternalError, NotSupportedError, OsError, OwnedDisplayHandle,
};
use crate::icon::Icon;
use crate::monitor::MonitorHandle;
use crate::platform::macos::OptionAsAlt;
use crate::platform::web::{PollStrategy, WaitUntilStrategy, WebCanvasHandle};
use crate::platform::windows::{BackdropType, Color as WinColor, CornerPreference};
use crate::window::{
    ActivationToken, AsyncRequestSerial, CursorGrabMode, Fullscreen, ImePurpose, ResizeDirection,
    Theme, UserAttentionType, WaylandWmState, WindowAttributes, WindowButtons, WindowId,
    WindowLevel,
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

/// Backend-owned display connection handle exposed via [`OwnedDisplayHandle`].
pub trait PlatformDisplayHandle: Send + Sync + Any {
    /// Borrows a raw display handle for graphics surface creation.
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError>;
}

/// Raw window and display handle provider implemented by every [`PlatformWindow`].
pub trait PlatformWindowHandle {
    /// Borrows the OS window handle (e.g. `NSView`, `HWND`, `wl_surface`, `Window`, canvas).
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError>;

    /// Borrows the OS display handle associated with this window.
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError>;
}

/// Thread-safe backend wake channel backing [`EventLoopProxy<T>`].
pub trait PlatformEventLoopProxy<T: Send + 'static>: Send + Sync {
    /// Enqueues a user event and wakes the platform event loop.
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>>;
}

/// Top-level OS event loop implemented by each platform backend and wrapped by [`EventLoop<T>`](crate::event_loop::EventLoop).
pub trait PlatformEventLoop<T: Send + 'static>: Any {
    /// Creates a thread-safe proxy for sending `T` events into this loop.
    fn create_proxy(&self) -> EventLoopProxy<T>;

    /// Returns a reference-counted display handle keeping the OS connection alive.
    fn owned_display_handle(&self) -> OwnedDisplayHandle;

    /// Borrows the OS display handle for this event loop.
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError>;

    /// Configures raw hardware device-event delivery.
    fn listen_device_events(&self, allowed: DeviceEvents);

    /// Sets the initial event-loop control flow.
    fn set_control_flow(&self, control_flow: ControlFlow);

    /// Runs the event loop until exit, dispatching lifecycle and input callbacks to `app`.
    fn run_app_dyn(
        self: Box<Self>,
        app: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError>;

    /// Spawns a non-blocking event loop owned by the browser host (`wasm32` Web backend).
    fn spawn_app_dyn(self: Box<Self>, _app: Box<dyn ApplicationHandler<T>>) {
        log::warn!("PlatformEventLoop::spawn_app_dyn is only supported on the Web backend");
    }

    // --- Optional platform-specific event-loop hooks ---

    fn is_wayland(&self) -> bool {
        false
    }
    fn is_x11(&self) -> bool {
        false
    }
    fn set_web_poll_strategy(&self, _strategy: PollStrategy) {}
    fn web_poll_strategy(&self) -> PollStrategy {
        PollStrategy::IdleCallback
    }
    fn set_web_wait_until_strategy(&self, _strategy: WaitUntilStrategy) {}
    fn web_wait_until_strategy(&self) -> WaitUntilStrategy {
        WaitUntilStrategy::Scheduler
    }
}

/// Active event-loop contract passed to [`ApplicationHandler`] via [`ActiveEventLoop`](crate::event_loop::ActiveEventLoop).
pub trait PlatformActiveLoop: Any {
    fn create_window(&self, attrs: WindowAttributes) -> Result<Box<dyn PlatformWindow>, OsError>;
    fn create_custom_cursor(&self, source: CustomCursorSource) -> CustomCursor;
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

    // --- Optional platform-specific active-loop hooks ---

    fn is_wayland(&self) -> bool {
        false
    }
    fn set_wake_on_wayland_read(&self, _wake: bool) {}
    fn reap_closed_wayland_windows(&self) {}
    fn is_x11(&self) -> bool {
        false
    }
    fn hide_application(&self) {}
    fn hide_other_applications(&self) {}
    fn set_allows_automatic_window_tabbing(&self, _enabled: bool) {}
    fn allows_automatic_window_tabbing(&self) -> bool {
        false
    }
    fn read_activation_token_from_env(&self) -> Option<ActivationToken> {
        None
    }
    fn set_web_poll_strategy(&self, _strategy: PollStrategy) {}
    fn web_poll_strategy(&self) -> PollStrategy {
        PollStrategy::IdleCallback
    }
    fn set_web_wait_until_strategy(&self, _strategy: WaitUntilStrategy) {}
    fn web_wait_until_strategy(&self) -> WaitUntilStrategy {
        WaitUntilStrategy::Scheduler
    }
}

/// Live OS window contract implemented by each platform backend.
pub trait PlatformWindow: PlatformWindowHandle + Send + Sync + Any {
    fn id(&self) -> WindowId;
    fn scale_factor(&self) -> f64;
    fn request_redraw(&self);
    fn pre_present_notify(&self) {}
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
    fn current_monitor(&self) -> Option<MonitorHandle>;
    fn available_monitors(&self) -> Vec<MonitorHandle>;
    fn primary_monitor(&self) -> Option<MonitorHandle>;

    // --- Optional platform-specific window hooks ---

    fn request_activation_token(&self) -> Result<AsyncRequestSerial, NotSupportedError> {
        Err(NotSupportedError::new())
    }

    // macOS hooks
    fn macos_simple_fullscreen(&self) -> bool {
        false
    }
    fn macos_set_simple_fullscreen(&self, _fullscreen: bool) -> bool {
        false
    }
    fn macos_has_shadow(&self) -> bool {
        true
    }
    fn macos_set_has_shadow(&self, _has_shadow: bool) {}
    fn macos_set_tabbing_identifier(&self, _identifier: &str) {}
    fn macos_tabbing_identifier(&self) -> String {
        String::new()
    }
    fn macos_select_next_tab(&self) {}
    fn macos_select_previous_tab(&self) {}
    fn macos_select_tab_at_index(&self, _index: usize) {}
    fn macos_num_tabs(&self) -> usize {
        1
    }
    fn macos_is_document_edited(&self) -> bool {
        false
    }
    fn macos_set_document_edited(&self, _edited: bool) {}
    fn macos_set_option_as_alt(&self, _option_as_alt: OptionAsAlt) {}
    fn macos_option_as_alt(&self) -> OptionAsAlt {
        OptionAsAlt::None
    }
    fn macos_set_borderless_game(&self, _borderless_game: bool) {}
    fn macos_is_borderless_game(&self) -> bool {
        false
    }
    fn macos_cancel_pending_hide(&self) {}

    // Windows hooks
    fn windows_set_enable(&self, _enabled: bool) {}
    fn windows_set_taskbar_icon(&self, _taskbar_icon: Option<Icon>) {}
    fn windows_set_skip_taskbar(&self, _skip: bool) {}
    fn windows_set_undecorated_shadow(&self, _shadow: bool) {}
    fn windows_set_system_backdrop(&self, _backdrop_type: BackdropType) {}
    fn windows_set_border_color(&self, _color: Option<WinColor>) {}
    fn windows_set_title_background_color(&self, _color: Option<WinColor>) {}
    fn windows_set_title_text_color(&self, _color: WinColor) {}
    fn windows_set_corner_preference(&self, _preference: CornerPreference) {}

    // Wayland hooks
    fn wayland_xdg_toplevel(&self) -> Option<NonNull<c_void>> {
        None
    }
    fn wayland_xdg_surface(&self) -> Option<NonNull<c_void>> {
        None
    }
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)> {
        None
    }
    fn wayland_content_corner_radius(&self) -> f32 {
        0.0
    }
    fn wayland_set_content_corner_radius(&self, _radius: f32) {}
    fn wayland_has_client_side_frame(&self) -> bool {
        false
    }
    fn wayland_wm_state(&self) -> Option<WaylandWmState> {
        None
    }

    // X11 hooks
    fn x11_take_wm_state_changed(&self) -> bool {
        false
    }
    fn x11_ack_sync_request(&self) -> bool {
        false
    }

    // Web hooks
    fn web_canvas(&self) -> Option<WebCanvasHandle> {
        None
    }
    fn web_prevent_default(&self) -> bool {
        true
    }
    fn web_set_prevent_default(&self, _prevent_default: bool) {}
    fn web_canvas_id(&self) -> Option<String> {
        None
    }
}