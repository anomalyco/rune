//! Linux Wayland window and event-loop configuration and extension traits.

#![forbid(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::event::Ime;
use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::UnixBackendPreference;
use crate::window::{ImePurpose, Window, WindowAttributes, WindowId};

pub use crate::window::{Theme, WaylandTiledEdges, WaylandWmCapabilities, WaylandWmState};

macro_rules! if_wayland {
    ($then:expr, else $fallback:expr) => {{
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
        { $then }
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core"))))]
        { $fallback }
    }};
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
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

    /// Returns `true` when the Wayland compositor currently advertises `wl_subcompositor`.
    fn wayland_has_subcompositor(&self) -> bool;

    /// Returns the `wl_surface` Wayland protocol object ID, or `None` off Wayland.
    fn wayland_surface_protocol_id(&self) -> Option<u32>;

    /// Returns a cloned handle to the window's primary Wayland [`wayland_client::Connection`].
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_connection(&self) -> Option<rune_wayland::Connection>;

    /// Returns a cloned [`wayland_client::protocol::wl_surface::WlSurface`] proxy on Wayland.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_surface(&self) -> Option<rune_wayland::protocol::wl_surface::WlSurface>;

    /// Returns a cloned [`wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel`] proxy.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_toplevel(
        &self,
    ) -> Option<rune_wayland::xdg::shell::client::xdg_toplevel::XdgToplevel>;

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
    /// Returns the most recently active entered pointer's surface-local position on Wayland.
    fn wayland_pointer_position(&self) -> Option<(f64, f64)>;
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
#[inline]
fn as_wayland_window(window: &Window) -> Option<&WaylandWindow> {
    window.inner.as_wayland()
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
#[inline]
fn as_wayland_active_loop(event_loop: &ActiveEventLoop) -> Option<&WaylandActiveLoop> {
    event_loop.inner.as_wayland()
}

impl WindowExtWayland for Window {
    fn is_wayland(&self) -> bool {
        if_wayland!(as_wayland_window(self).is_some(), else false)
    }

    fn wayland_display_ptr(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_display_ptr), else None)
    }

    fn wayland_has_subcompositor(&self) -> bool {
        if_wayland!(as_wayland_window(self).is_some_and(WaylandWindow::has_subcompositor), else false)
    }

    fn wayland_surface_ptr(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_surface_ptr), else None)
    }

    fn wayland_surface_protocol_id(&self) -> Option<u32> {
        if_wayland!(as_wayland_window(self).map(WaylandWindow::wayland_surface_protocol_id), else None)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_connection(&self) -> Option<rune_wayland::Connection> {
        as_wayland_window(self).map(WaylandWindow::wayland_connection)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_surface(&self) -> Option<rune_wayland::protocol::wl_surface::WlSurface> {
        as_wayland_window(self).map(WaylandWindow::wayland_surface)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_toplevel(
        &self,
    ) -> Option<rune_wayland::xdg::shell::client::xdg_toplevel::XdgToplevel> {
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

    fn xdg_toplevel(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_xdg_toplevel), else None)
    }
    fn xdg_surface(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_xdg_surface), else None)
    }
    fn wayland_window_geometry(&self) -> Option<(i32, i32, u32, u32)> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_window_geometry), else None)
    }
    fn content_corner_radius(&self) -> f32 {
        if_wayland!(as_wayland_window(self).map_or(0.0, WaylandWindow::wayland_content_corner_radius), else 0.0)
    }
    fn set_content_corner_radius(&self, radius: f32) {
        if_wayland!(if let Some(w) = as_wayland_window(self) { w.wayland_set_content_corner_radius(radius); }, else { let _ = radius; })
    }

    fn has_server_decorations(&self) -> bool {
        if_wayland!(as_wayland_window(self).is_some_and(WaylandWindow::has_server_decorations), else false)
    }

    fn has_client_side_frame(&self) -> bool {
        if_wayland!(as_wayland_window(self).is_some_and(WaylandWindow::wayland_has_client_side_frame), else false)
    }
    fn wayland_wm_state(&self) -> Option<(bool, Option<[bool; 4]>, Option<u16>)> {
        self.wayland_wm_state_info().map(WaylandWmState::to_tuple)
    }
    fn wayland_wm_state_info(&self) -> Option<WaylandWmState> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_wm_state), else None)
    }
    fn wayland_pointer_position(&self) -> Option<(f64, f64)> {
        if_wayland!(as_wayland_window(self).and_then(WaylandWindow::wayland_pointer_position), else None)
    }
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
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_connection(&self) -> Option<rune_wayland::Connection>;

    /// Controls whether successful Wayland display reads wake `ControlFlow::Wait` for foreign queues.
    fn set_wake_on_wayland_read(&self, wake: bool);

    /// Immediately flushes destruction of already-dropped Wayland windows onto the connection.
    fn reap_closed_wayland_windows(&self);
}

impl ActiveEventLoopExtWayland for ActiveEventLoop {
    fn is_wayland(&self) -> bool {
        if_wayland!(as_wayland_active_loop(self).is_some(), else false)
    }

    fn wayland_display_ptr(&self) -> Option<NonNull<c_void>> {
        if_wayland!(as_wayland_active_loop(self).and_then(WaylandActiveLoop::wayland_display_ptr), else None)
    }

    fn has_server_decorations(&self) -> bool {
        if_wayland!(as_wayland_active_loop(self).is_some_and(WaylandActiveLoop::has_server_decorations), else false)
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")), any(feature = "wayland", feature = "wayland-core")))]
    fn wayland_connection(&self) -> Option<rune_wayland::Connection> {
        as_wayland_active_loop(self).map(WaylandActiveLoop::wayland_connection)
    }

    fn set_wake_on_wayland_read(&self, wake: bool) {
        if_wayland!(if let Some(el) = as_wayland_active_loop(self) { el.set_wake_on_wayland_read(wake); }, else { let _ = wake; })
    }
    fn reap_closed_wayland_windows(&self) {
        if_wayland!(if let Some(el) = as_wayland_active_loop(self) { el.reap_closed_wayland_windows(); }, else ())
    }
}

/// Wayland-specific methods on [`EventLoop`].
pub trait EventLoopExtWayland {
    /// Returns `true` when this event loop uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl<T: Send + 'static> EventLoopExtWayland for EventLoop<T> {
    #[inline]
    fn is_wayland(&self) -> bool {
        if_wayland!(self.inner.is_wayland(), else false)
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
    if_wayland!(wl_serial::latest_input_serial(display_ptr), else { let _ = display_ptr; None })
}

/// Returns the latest press/down serial across all seats (falling back to the latest input serial).
#[doc(hidden)]
pub fn latest_selection_serial(display_ptr: usize) -> Option<WaylandCapturedSerial> {
    if_wayland!(wl_serial::latest_selection_serial(display_ptr), else { let _ = display_ptr; None })
}

/// Injects a protocol-ordered event directly into `rune-window`'s primary Wayland serial tracker
/// for unit/mock-compositor tests that do not construct a `WaylandEventLoop`.
#[doc(hidden)]
pub fn record_test_serial_event(display_ptr: usize, event: WaylandSerialEvent) {
    if_wayland!(wl_serial::record_serial_event_for_test(display_ptr, event), else {
        let _ = (display_ptr, event);
    })
}

/// Records `event` into `rune-window`'s live Wayland serial tracker (no-op if unregistered).
pub fn record_live_serial_event(display_ptr: usize, event: WaylandSerialEvent) {
    if_wayland!(wl_serial::record_live_serial_event(display_ptr, event), else { let _ = (display_ptr, event); })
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

/// Planned Wayland cursor buffer size, scale, optional `wp_viewport` destination, and hotspot.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaylandCursorPlan {
    pub(crate) buffer_width: i32,
    pub(crate) buffer_height: i32,
    pub(crate) buffer_scale: i32,
    pub(crate) viewport_destination: Option<(i32, i32)>,
    pub(crate) hotspot_x: i32,
    pub(crate) hotspot_y: i32,
}

#[inline]
fn round_up_multiple(value: i32, step: i32) -> i32 {
    let step = step.max(1);
    let rem = value % step;
    if rem == 0 { value } else { value.saturating_add(step - rem) }
}

/// Plans `wl_surface` buffer dimensions, integer `buffer_scale` or fractional `wp_viewport`
/// destination, and logical hotspot coordinates for a Wayland pointer cursor.
#[allow(dead_code)]
pub(crate) fn plan_wayland_cursor_surface(
    width: i32,
    height: i32,
    hotspot_x: i32,
    hotspot_y: i32,
    scale_factor: f64,
    surface_version: u32,
    has_viewport: bool,
    allow_fractional_viewport: bool,
) -> WaylandCursorPlan {
    let (w, h) = (width.max(1), height.max(1));
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
    if allow_fractional_viewport && has_viewport && (scale - scale.round()).abs() > 1e-6 {
        let dst_w = (f64::from(w) / scale).round().max(1.0) as i32;
        let dst_h = (f64::from(h) / scale).round().max(1.0) as i32;
        return WaylandCursorPlan {
            buffer_width: w,
            buffer_height: h,
            buffer_scale: 1,
            viewport_destination: Some((dst_w, dst_h)),
            hotspot_x: ((f64::from(hotspot_x) / scale).round() as i32).clamp(0, dst_w - 1),
            hotspot_y: ((f64::from(hotspot_y) / scale).round() as i32).clamp(0, dst_h - 1),
        };
    }
    let eff_scale = if surface_version >= 3 { (scale.ceil() as i32).max(1) } else { 1 };
    WaylandCursorPlan {
        buffer_width: round_up_multiple(w, eff_scale),
        buffer_height: round_up_multiple(h, eff_scale),
        buffer_scale: eff_scale,
        viewport_destination: None,
        hotspot_x: hotspot_x.max(0) / eff_scale,
        hotspot_y: hotspot_y.max(0) / eff_scale,
    }
}

fn pad_pixel_rows(
    src: &[u8],
    src_w: i32,
    src_h: i32,
    dst_w: i32,
    dst_h: i32,
    mut write_row: impl FnMut(&[u8], &mut [u8]),
) -> Vec<u8> {
    let (sw, sh) = (src_w.max(0) as usize, src_h.max(0) as usize);
    let (dw, dh) = (dst_w.max(0) as usize, dst_h.max(0) as usize);
    let mut out = vec![0u8; dw.saturating_mul(dh).saturating_mul(4)];
    let row_bytes = sw.min(dw).saturating_mul(4);
    let (src_stride, dst_stride) = (sw.saturating_mul(4), dw.saturating_mul(4));
    if row_bytes > 0 {
        for row in 0..sh.min(dh) {
            let s0 = row.saturating_mul(src_stride);
            let Some(src_row) = s0.checked_add(row_bytes).and_then(|s1| src.get(s0..s1)) else { break };
            let d0 = row.saturating_mul(dst_stride);
            write_row(src_row, &mut out[d0..d0 + row_bytes]);
        }
    }
    out
}

/// Copies `src_w x src_h` ARGB8888 pixels into the top-left of a transparent `dst_w x dst_h` buffer.
#[allow(dead_code)]
pub(crate) fn pad_argb8888_buffer(
    src: &[u8], src_w: i32, src_h: i32, dst_w: i32, dst_h: i32,
) -> Vec<u8> {
    pad_pixel_rows(src, src_w, src_h, dst_w, dst_h, |s, d| d.copy_from_slice(s))
}

/// Converts unpremultiplied RGBA8888 (`src_w x src_h`) into the top-left of a transparent
/// premultiplied little-endian ARGB8888 buffer (`dst_w x dst_h`).
#[allow(dead_code)]
pub(crate) fn rgba_to_padded_premultiplied_argb8888(
    rgba: &[u8], src_w: i32, src_h: i32, dst_w: i32, dst_h: i32,
) -> Vec<u8> {
    pad_pixel_rows(rgba, src_w, src_h, dst_w, dst_h, |src_row, dst_row| {
        for (dst, px) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
            let a = u32::from(px[3]);
            let r = (u32::from(px[0]) * a + 127) / 255;
            let g = (u32::from(px[1]) * a + 127) / 255;
            let b = (u32::from(px[2]) * a + 127) / 255;
            dst.copy_from_slice(&((a << 24) | (r << 16) | (g << 8) | b).to_le_bytes());
        }
    })
}

/// Gates `xdg_toplevel.wm_capabilities` on protocol version `>= 5` and explicit advertisement.
#[allow(dead_code)]
#[inline]
pub(crate) fn gate_wayland_wm_capabilities(
    xdg_toplevel_version: u32, has_capabilities: bool, capabilities: WaylandWmCapabilities,
) -> Option<WaylandWmCapabilities> {
    (xdg_toplevel_version >= 5 && has_capabilities).then_some(capabilities)
}

/// Sanitizes `zwp_text_input_v3.preedit_string` byte bounds into ordered UTF-8 char boundaries.
#[allow(dead_code)]
#[inline]
pub(crate) fn sanitize_preedit_cursor(
    text: &str, cursor_begin: i32, cursor_end: i32,
) -> Option<(usize, usize)> {
    if cursor_begin < 0 { return None; }
    let raw_end = if cursor_end < 0 { cursor_begin } else { cursor_end };
    let b = text.floor_char_boundary((cursor_begin as usize).min(text.len()));
    let e = text.floor_char_boundary((raw_end as usize).min(text.len()));
    Some((b.min(e), b.max(e)))
}

/// Wire requests emitted by [`WaylandTextInputMachine`] for `zwp_text_input_v3`.
#[allow(dead_code)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaylandTextInputRequests {
    pub(crate) enable: bool,
    pub(crate) disable: bool,
    pub(crate) content_type: Option<ImePurpose>,
    pub(crate) cursor_rectangle: Option<(i32, i32, i32, i32)>,
    pub(crate) commit: bool,
}

/// Combined wire requests and [`Ime`] events produced by a [`WaylandTextInputMachine`] transition.
#[allow(dead_code)]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct WaylandTextInputStep {
    pub(crate) requests: Vec<WaylandTextInputRequests>,
    pub(crate) events: Vec<(WindowId, Ime)>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum WaylandTextInputPhase {
    #[default]
    Disabled,
    Enabled {
        purpose: ImePurpose,
        min_valid_serial: u32,
        had_preedit: bool,
        pending_preedit: Option<(String, Option<(usize, usize)>)>,
        pending_commit: Option<String>,
    },
}

/// Pure-Rust `zwp_text_input_v3` state machine tracking focus, enable/disable lifecycle, wrapping
/// commit serials, and double-buffered preedit/commit state.
#[allow(dead_code)]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct WaylandTextInputMachine {
    focused_window: Option<WindowId>,
    commit_serial: u32,
    phase: WaylandTextInputPhase,
}

#[inline]
fn sanitize_cursor_rect((x, y, w, h): (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    (x, y, w.max(1), h.max(1))
}

#[inline]
fn serial_in_window(serial: u32, min_valid: u32, commit_serial: u32) -> bool {
    serial.wrapping_sub(min_valid) <= commit_serial.wrapping_sub(min_valid)
}

#[allow(dead_code)]
impl WaylandTextInputMachine {
    pub(crate) fn new() -> Self { Self::default() }

    #[inline]
    pub(crate) fn focused_window(&self) -> Option<WindowId> { self.focused_window }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_enabled(&self) -> bool {
        matches!(self.phase, WaylandTextInputPhase::Enabled { .. })
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn commit_serial(&self) -> u32 { self.commit_serial }

    #[cfg(test)]
    pub(crate) fn set_commit_serial_for_test(&mut self, serial: u32) {
        self.commit_serial = serial;
    }

    fn disable_locally(&mut self, window_id: WindowId, events: &mut Vec<(WindowId, Ime)>) -> bool {
        let WaylandTextInputPhase::Enabled { had_preedit, .. } =
            std::mem::replace(&mut self.phase, WaylandTextInputPhase::Disabled)
        else { return false };
        if had_preedit { events.push((window_id, Ime::Preedit(String::new(), None))); }
        events.push((window_id, Ime::Disabled));
        true
    }

    fn disable_on_wire(&mut self, window_id: WindowId, step: &mut WaylandTextInputStep) {
        if !self.disable_locally(window_id, &mut step.events) { return; }
        self.commit_serial = self.commit_serial.wrapping_add(1);
        let req = WaylandTextInputRequests { disable: true, commit: true, ..Default::default() };
        step.requests.push(req);
    }

    pub(crate) fn on_enter(
        &mut self, window_id: WindowId, allowed: bool, purpose: ImePurpose,
        cursor_area: Option<(i32, i32, i32, i32)>,
    ) -> WaylandTextInputStep {
        let mut step = WaylandTextInputStep::default();
        if let Some(prev) = self.focused_window.take() { self.disable_on_wire(prev, &mut step); }
        self.focused_window = Some(window_id);
        let sync = self.sync_for_window(allowed, false, purpose, cursor_area);
        step.requests.extend(sync.requests);
        step.events.extend(sync.events);
        step
    }

    pub(crate) fn on_enter_unknown(&mut self) -> WaylandTextInputStep {
        let mut step = WaylandTextInputStep::default();
        match self.focused_window.take() {
            Some(prev) => self.disable_on_wire(prev, &mut step),
            None => self.phase = WaylandTextInputPhase::Disabled,
        }
        step
    }

    pub(crate) fn on_seat_removed(&mut self) -> Vec<(WindowId, Ime)> {
        let mut events = Vec::new();
        match self.focused_window.take() {
            Some(prev) => { self.disable_locally(prev, &mut events); }
            None => self.phase = WaylandTextInputPhase::Disabled,
        }
        events
    }

    pub(crate) fn on_leave(&mut self, window_id: WindowId) -> WaylandTextInputStep {
        let mut step = WaylandTextInputStep::default();
        if self.focused_window == Some(window_id) {
            self.focused_window = None;
            self.disable_on_wire(window_id, &mut step);
        }
        step
    }

    pub(crate) fn on_window_closed(&mut self, window_id: WindowId) -> WaylandTextInputStep {
        self.on_leave(window_id)
    }

    pub(crate) fn sync_for_window(
        &mut self, allowed: bool, reset_pending: bool, purpose: ImePurpose,
        cursor_area: Option<(i32, i32, i32, i32)>,
    ) -> WaylandTextInputStep {
        let mut step = WaylandTextInputStep::default();
        let Some(window_id) = self.focused_window else { return step };
        if allowed && reset_pending && matches!(self.phase, WaylandTextInputPhase::Enabled { .. }) {
            let dis = self.sync_for_window(false, false, purpose, None);
            let en = self.sync_for_window(true, false, purpose, cursor_area);
            step.requests.extend(dis.requests);
            step.requests.extend(en.requests);
            step.events.extend(dis.events);
            step.events.extend(en.events);
            return step;
        }
        if allowed {
            self.commit_serial = self.commit_serial.wrapping_add(1);
            let serial = self.commit_serial;
            let cursor_rectangle = cursor_area.map(sanitize_cursor_rect);
            match &mut self.phase {
                WaylandTextInputPhase::Disabled => {
                    self.phase = WaylandTextInputPhase::Enabled {
                        purpose, min_valid_serial: serial, had_preedit: false,
                        pending_preedit: None, pending_commit: None,
                    };
                    step.requests.push(WaylandTextInputRequests {
                        enable: true, content_type: Some(purpose), cursor_rectangle, commit: true,
                        ..Default::default()
                    });
                    step.events.push((window_id, Ime::Enabled));
                }
                WaylandTextInputPhase::Enabled {
                    purpose: cur, min_valid_serial, pending_preedit, pending_commit, ..
                } => {
                    if *cur != purpose {
                        *cur = purpose;
                        *min_valid_serial = serial;
                        *pending_preedit = None;
                        *pending_commit = None;
                    }
                    step.requests.push(WaylandTextInputRequests {
                        content_type: Some(purpose), cursor_rectangle, commit: true,
                        ..Default::default()
                    });
                }
            }
        } else { self.disable_on_wire(window_id, &mut step); }
        step
    }

    pub(crate) fn update_cursor_rectangle(
        &mut self, cursor_area: Option<(i32, i32, i32, i32)>,
    ) -> WaylandTextInputRequests {
        if self.focused_window.is_none()
            || !matches!(self.phase, WaylandTextInputPhase::Enabled { .. })
        {
            return WaylandTextInputRequests::default();
        }
        let Some(rect) = cursor_area.map(sanitize_cursor_rect) else {
            return WaylandTextInputRequests::default();
        };
        self.commit_serial = self.commit_serial.wrapping_add(1);
        WaylandTextInputRequests { cursor_rectangle: Some(rect), commit: true, ..Default::default() }
    }

    pub(crate) fn on_preedit_string(
        &mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32,
    ) {
        if let WaylandTextInputPhase::Enabled { pending_preedit, .. } = &mut self.phase {
            let text = text.unwrap_or_default();
            let cursor = sanitize_preedit_cursor(&text, cursor_begin, cursor_end);
            *pending_preedit = Some((text, cursor));
        }
    }

    pub(crate) fn on_commit_string(&mut self, text: Option<String>) {
        if let WaylandTextInputPhase::Enabled { pending_commit, .. } = &mut self.phase {
            *pending_commit = text;
        }
    }

    pub(crate) fn on_done(&mut self, serial: u32) -> Vec<(WindowId, Ime)> {
        let WaylandTextInputPhase::Enabled {
            min_valid_serial, had_preedit, pending_preedit, pending_commit, ..
        } = &mut self.phase else { return Vec::new() };
        let (commit, preedit) = (pending_commit.take(), pending_preedit.take());
        let Some(window_id) = self.focused_window else { return Vec::new() };
        if !serial_in_window(serial, *min_valid_serial, self.commit_serial) {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some(commit) = commit {
            if *had_preedit {
                out.push((window_id, Ime::Preedit(String::new(), None)));
                *had_preedit = false;
            }
            if !commit.is_empty() { out.push((window_id, Ime::Commit(commit))); }
        }
        if let Some((preedit_text, cursor)) = preedit {
            *had_preedit = !preedit_text.is_empty();
            out.push((window_id, Ime::Preedit(preedit_text, cursor)));
        } else if *had_preedit {
            *had_preedit = false;
            out.push((window_id, Ime::Preedit(String::new(), None)));
        }
        out
    }
}

#[cfg(test)]
#[path = "wayland_tests.rs"]
mod tests;
