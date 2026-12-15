//! Linux Wayland window and event-loop configuration and extension traits.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::UnixBackendPreference;
use crate::window::{Window, WindowAttributes};

pub use crate::window::{Theme, WaylandTiledEdges, WaylandWmCapabilities, WaylandWmState};

macro_rules! if_wayland {
    ($then:expr, else $fallback:expr) => {{
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
        { $then }
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland")))]
        { $fallback }
    }};
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
use crate::unix::wayland::{WaylandWindow, event_loop::WaylandActiveLoop, seat::serial as wl_serial};

/// Input device kind that produced a captured Wayland serial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylandSerialKind {
    Pointer,
    Touch,
    Keyboard,
}

/// Protocol-ordered input event consumed by `rune-window`'s primary Wayland serial tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylandSerialEvent {
    SeatAdded { seat: u32 },
    SeatRemoved { seat: u32 },
    PointerRemoved { seat: u32 },
    TouchRemoved { seat: u32 },
    KeyboardRemoved { seat: u32 },
    PointerEnter { seat: u32, surface: u32 },
    PointerLeave { seat: u32, surface: u32 },
    PointerButton { seat: u32, serial: u32, pressed: bool },
    TouchDown { seat: u32, surface: u32, serial: u32 },
    KeyboardEnter { seat: u32, surface: u32 },
    KeyboardLeave { seat: u32, surface: u32 },
    KeyboardKey { seat: u32, serial: u32, pressed: bool },
    SurfaceDestroyed { surface: u32 },
}

/// Captured Wayland input serial with its owning `wl_seat` global name, kind, and source surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaylandCapturedSerial {
    pub seat: u32,
    pub serial: u32,
    pub kind: WaylandSerialKind,
    pub source_surface: Option<u32>,
}

/// Live snapshot of one `wl_output` / `zxdg_output_v1` global tracked by `WaylandState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaylandOutputSnapshot {
    pub global_name: u32,
    pub physical_position: (i32, i32),
    pub physical_size: (i32, i32),
    pub logical_position: Option<(i32, i32)>,
    pub logical_size: Option<(i32, i32)>,
    pub scale_factor: i32,
    /// `wl_output::Transform` protocol discriminant (`0..=7`).
    pub transform: u8,
    pub refresh_millihertz: i32,
}

/// Wayland-specific window creation options stored in [`WindowAttributes::wayland`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WaylandWindowAttributes {
    /// XDG desktop application ID (`xdg_toplevel.set_app_id`).
    pub app_id: Option<String>,
    /// Optional instance identifier kept alongside `app_id`.
    pub instance_name: Option<String>,
}

/// Wayland-specific builders on [`WindowAttributes`].
pub trait WindowAttributesExtWayland {
    /// Sets the Wayland application ID (`general`) and optional instance name.
    fn with_name(self, general: impl Into<String>, instance: impl Into<String>) -> Self;
}

impl WindowAttributesExtWayland for WindowAttributes {
    fn with_name(mut self, general: impl Into<String>, instance: impl Into<String>) -> Self {
        self.wayland.app_id = Some(general.into());
        self.wayland.instance_name = Some(instance.into());
        self
    }
}

/// Wayland-specific methods on [`Window`].
pub trait WindowExtWayland {
    /// Returns `true` when this window is backed by Wayland.
    fn is_wayland(&self) -> bool;

    /// Returns the raw `wl_display*` pointer on Wayland, or `None` on other backends.
    fn wayland_display_ptr(&self) -> Option<NonNull<c_void>>;

    /// Returns the raw `wl_surface*` pointer on Wayland, or `None` on other backends.
    fn wayland_surface_ptr(&self) -> Option<NonNull<c_void>>;

    /// Returns the `wl_surface` Wayland protocol object ID, or `None` off Wayland.
    fn wayland_surface_protocol_id(&self) -> Option<u32>;

    /// Returns a cloned handle to the window's primary Wayland [`wayland_client::Connection`].
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_connection(&self) -> Option<wayland_client::Connection>;

    /// Returns a cloned [`wayland_client::protocol::wl_surface::WlSurface`] proxy on Wayland.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_surface(&self) -> Option<wayland_client::protocol::wl_surface::WlSurface>;

    /// Returns a cloned [`wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel`] proxy.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_toplevel(
        &self,
    ) -> Option<wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel>;

    /// Sets or clears this toplevel's parent (`xdg_toplevel.set_parent`) directly on the primary
    /// Wayland connection. Returns `false` off Wayland, when `parent` is not Wayland, or when
    /// `parent` is the same window as `self`.
    fn set_wayland_parent(&self, parent: Option<&Window>) -> bool;

    /// Returns the raw `xdg_toplevel` pointer on Wayland, or `None` on other backends.
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>>;

    /// Returns the raw `xdg_surface` pointer on Wayland, or `None` on other backends.
    fn xdg_surface(&self) -> Option<NonNull<c_void>>;

    /// Returns logical `(x, y, width, height)` matching `xdg_surface.set_window_geometry`.
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)>;

    /// Returns the floating bottom corner radius in logical points (`0.0` off Wayland CSD).
    fn content_corner_radius(&self) -> f32;

    /// Sets the floating bottom corner radius in logical points for opaque-region updates.
    fn set_content_corner_radius(&self, radius: f32);

    /// Returns `true` when the Wayland compositor advertised `zxdg_decoration_manager_v1`.
    fn has_server_decorations(&self) -> bool;

    /// Returns `true` when a client-side frame draws the window's decorations.
    fn has_client_side_frame(&self) -> bool;

    /// Returns confirmed Wayland `xdg_toplevel` / `xdg-decoration` configure state as
    /// `(is_server_decoration, tiled_edges [top, right, bottom, left], wm_capabilities bits)`.
    fn wayland_wm_state(&self) -> Option<(bool, Option<[bool; 4]>, Option<u16>)>;

    /// Returns the structured [`WaylandWmState`] configure snapshot, if configured.
    fn wayland_wm_state_info(&self) -> Option<WaylandWmState>;
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
#[inline]
fn as_wayland_window(window: &Window) -> Option<&WaylandWindow> {
    (window.platform() as &dyn std::any::Any).downcast_ref::<WaylandWindow>()
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
#[inline]
fn as_wayland_active_loop(event_loop: &ActiveEventLoop) -> Option<&WaylandActiveLoop> {
    (event_loop.platform() as &dyn std::any::Any).downcast_ref::<WaylandActiveLoop>()
}

impl WindowExtWayland for Window {
    fn is_wayland(&self) -> bool {
        if_wayland!(as_wayland_window(self).is_some(), else false)
    }

    fn wayland_display_ptr(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_display_ptr), else None)
    }

    fn wayland_surface_ptr(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_surface_ptr), else None)
    }

    fn wayland_surface_protocol_id(&self) -> Option<u32> {
        if_wayland!(as_wayland_window(self).map(WaylandWindow::wayland_surface_protocol_id), else None)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_connection(&self) -> Option<wayland_client::Connection> {
        as_wayland_window(self).map(WaylandWindow::wayland_connection)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_surface(&self) -> Option<wayland_client::protocol::wl_surface::WlSurface> {
        as_wayland_window(self).map(WaylandWindow::wayland_surface)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_toplevel(
        &self,
    ) -> Option<wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel> {
        as_wayland_window(self).map(WaylandWindow::wayland_toplevel)
    }

    fn set_wayland_parent(&self, parent: Option<&Window>) -> bool {
        if_wayland!({
            let Some(child) = as_wayland_window(self) else { return false };
            let parent_wl = match parent {
                Some(p) => match as_wayland_window(p) {
                    Some(pw) => Some(pw),
                    None => return false,
                },
                None => None,
            };
            child.set_wayland_parent(parent_wl)
        }, else {
            let _ = parent;
            false
        })
    }

    fn xdg_toplevel(&self) -> Option<NonNull<c_void>> { self.platform().wayland_xdg_toplevel() }
    fn xdg_surface(&self) -> Option<NonNull<c_void>> { self.platform().wayland_xdg_surface() }
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)> { self.platform().wayland_window_geometry() }
    fn content_corner_radius(&self) -> f32 { self.platform().wayland_content_corner_radius() }
    fn set_content_corner_radius(&self, radius: f32) { self.platform().wayland_set_content_corner_radius(radius); }

    fn has_server_decorations(&self) -> bool {
        if_wayland!(as_wayland_window(self).is_some_and(WaylandWindow::has_server_decorations), else false)
    }

    fn has_client_side_frame(&self) -> bool { self.platform().wayland_has_client_side_frame() }
    fn wayland_wm_state(&self) -> Option<(bool, Option<[bool; 4]>, Option<u16>)> {
        self.platform().wayland_wm_state().map(WaylandWmState::to_tuple)
    }
    fn wayland_wm_state_info(&self) -> Option<WaylandWmState> { self.platform().wayland_wm_state() }
}

/// Wayland-specific methods on [`ActiveEventLoop`].
pub trait ActiveEventLoopExtWayland {
    /// Returns `true` when this event loop is running on Wayland.
    fn is_wayland(&self) -> bool;

    /// Returns the raw `wl_display*` pointer on Wayland, or `None` off Wayland.
    fn wayland_display_ptr(&self) -> Option<NonNull<c_void>>;

    /// Returns `true` when the Wayland compositor advertised `zxdg_decoration_manager_v1`.
    fn has_server_decorations(&self) -> bool;

    /// Returns a cloned handle to the primary Wayland [`wayland_client::Connection`].
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_connection(&self) -> Option<wayland_client::Connection>;

    /// Controls whether successful Wayland display reads wake `ControlFlow::Wait` for foreign queues.
    fn set_wake_on_wayland_read(&self, wake: bool);

    /// Immediately flushes destruction of already-dropped Wayland windows onto the connection.
    fn reap_closed_wayland_windows(&self);
}

impl ActiveEventLoopExtWayland for ActiveEventLoop {
    fn is_wayland(&self) -> bool { self.platform().is_wayland() }

    fn wayland_display_ptr(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_active_loop(self).and_then(WaylandActiveLoop::wayland_display_ptr), else None)
    }

    fn has_server_decorations(&self) -> bool {
        if_wayland!(as_wayland_active_loop(self).is_some_and(WaylandActiveLoop::has_server_decorations), else false)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), feature = "wayland"))]
    fn wayland_connection(&self) -> Option<wayland_client::Connection> {
        as_wayland_active_loop(self).map(WaylandActiveLoop::wayland_connection)
    }

    fn set_wake_on_wayland_read(&self, wake: bool) { self.platform().set_wake_on_wayland_read(wake); }
    fn reap_closed_wayland_windows(&self) { self.platform().reap_closed_wayland_windows(); }
}

/// Wayland-specific methods on [`EventLoop`].
pub trait EventLoopExtWayland {
    /// Returns `true` when this event loop uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl<T: Send + 'static> EventLoopExtWayland for EventLoop<T> {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.platform().is_wayland()
    }
}

/// Wayland-specific builders on [`EventLoopBuilder`].
pub trait EventLoopBuilderExtWayland {
    /// Selects Wayland as the preferred Unix display backend (last call wins).
    fn with_wayland(&mut self) -> &mut Self;
    /// Allows creating the event loop off the main thread.
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
}

impl<T: Send + 'static> EventLoopBuilderExtWayland for EventLoopBuilder<T> {
    fn with_wayland(&mut self) -> &mut Self {
        self.unix.backend = UnixBackendPreference::Wayland;
        self
    }
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self {
        self.unix.any_thread = any_thread;
        self
    }
}

/// Wayland-specific monitor identifier accessors on [`MonitorHandle`].
pub trait MonitorHandleExtWayland {
    /// Returns the Wayland `wl_output` global registry name (or `0` off Wayland).
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtWayland for MonitorHandle {
    fn native_id(&self) -> u32 {
        match *self.native_id_info() {
            MonitorNativeId::Wayland(id) => id,
            _ => 0,
        }
    }
}

/// Returns the latest pointer-press or touch-down serial matching `surface_protocol_id` on the
/// live `WaylandEventLoop` owning `display_ptr`, or `None` off Wayland.
pub fn latest_press_serial(
    display_ptr: usize,
    surface_protocol_id: u32,
) -> Option<WaylandCapturedSerial> {
    if_wayland!(wl_serial::latest_press_serial(display_ptr, surface_protocol_id), else {
        let _ = (display_ptr, surface_protocol_id);
        None
    })
}

/// Returns the latest press/down serial (pointer, touch, or keyboard) strictly scoped to
/// `surface_protocol_id` on the live `WaylandEventLoop` owning `display_ptr`.
pub fn latest_popup_grab_serial(
    display_ptr: usize,
    surface_protocol_id: u32,
) -> Option<WaylandCapturedSerial> {
    if_wayland!(wl_serial::latest_popup_grab_serial(display_ptr, surface_protocol_id), else {
        let _ = (display_ptr, surface_protocol_id);
        None
    })
}

/// Returns the latest input serial (pointer, touch, or keyboard) across all seats on the live
/// `WaylandEventLoop` owning `display_ptr`.
pub fn latest_input_serial(display_ptr: usize) -> Option<WaylandCapturedSerial> {
    if_wayland!(wl_serial::latest_input_serial(display_ptr), else {
        let _ = display_ptr;
        None
    })
}

/// Injects a protocol-ordered event directly into `rune-window`'s primary Wayland serial tracker
/// for unit/mock-compositor tests that do not construct a `WaylandEventLoop`.
#[doc(hidden)]
pub fn record_test_serial_event(display_ptr: usize, event: WaylandSerialEvent) {
    if_wayland!(wl_serial::record_serial_event_for_test(display_ptr, event), else {
        let _ = (display_ptr, event);
    })
}

/// Removes a synthetic test serial tracker entry created by `record_test_serial_event`.
#[doc(hidden)]
pub fn clear_test_serial_display(display_ptr: usize) {
    if_wayland!(wl_serial::unregister_test_display(display_ptr), else {
        let _ = display_ptr;
    })
}

/// Clears cached focus/serial references to a destroyed `wl_surface` on `display_ptr`.
pub fn note_surface_destroyed(display_ptr: usize, surface_protocol_id: u32) {
    if_wayland!(wl_serial::note_surface_destroyed(display_ptr, surface_protocol_id), else {
        let _ = (display_ptr, surface_protocol_id);
    })
}

/// Returns live `wl_output` / `zxdg_output_v1` snapshots tracked by the live `WaylandEventLoop`
/// owning `display_ptr`, with zero blocking roundtrips.
pub fn query_outputs(display_ptr: usize) -> Option<Vec<WaylandOutputSnapshot>> {
    if_wayland!(wl_serial::query_outputs(display_ptr), else {
        let _ = display_ptr;
        None
    })
}

/// Returns the monotonically increasing output topology/geometry generation counter for the live
/// `WaylandEventLoop` owning `display_ptr`, bumped on every `wl_output`/`zxdg_output_v1` `done`
/// and `GlobalRemove`.
pub fn outputs_generation(display_ptr: usize) -> Option<u64> {
    if_wayland!(wl_serial::outputs_generation(display_ptr), else {
        let _ = display_ptr;
        None
    })
}