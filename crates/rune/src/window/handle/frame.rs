//! Outer-frame queries, atomic outer-frame placement, and macOS zoom on [`WindowHandle`].

use super::*;

/// Returns `scale` when positive and finite, otherwise `1.0`.
#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub(crate) fn sanitize_scale(scale: f64) -> f64 {
    if scale > 0.0 && scale.is_finite() { scale } else { 1.0 }
}

/// Converts a physical outer frame `(width, height)` in pixels to logical points at `scale`.
#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub(crate) fn physical_outer_size_to_logical(size: (u32, u32), scale: f64) -> (f32, f32) {
    let scale = sanitize_scale(scale);
    ((f64::from(size.0) / scale) as f32, (f64::from(size.1) / scale) as f32)
}

/// Validates an outer-frame request: finite desktop origin (negative coordinates are valid) and
/// strictly positive, finite outer dimensions.
pub(in crate::window) fn sanitize_outer_frame(
    position: (f64, f64),
    size: (f32, f32),
) -> Option<((f64, f64), (f32, f32))> {
    (position.0.is_finite()
        && position.1.is_finite()
        && size.0.is_finite()
        && size.1.is_finite()
        && size.0 > 0.0
        && size.1 > 0.0)
        .then_some((position, size))
}

/// Converts a top-down global point rect (`position`, `size`) into AppKit's bottom-up screen
/// coordinates `[x, y, width, height]` given the primary screen's height in points.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn top_down_to_appkit_rect(
    primary_height: f64,
    position: (f64, f64),
    size: (f32, f32),
) -> [f64; 4] {
    let w = f64::from(size.0);
    let h = f64::from(size.1);
    [position.0, primary_height - position.1 - h, w, h]
}

/// Derives the target logical content size from a requested logical outer `size`, subtracting the
/// window's current physical frame borders `(current_outer - current_inner)` at `scale` and
/// clamping against `(min, max)`.
#[cfg_attr(any(target_os = "macos", target_os = "windows", target_arch = "wasm32"), allow(dead_code))]
pub(in crate::window) fn outer_to_inner_logical_size(
    requested_outer: (f32, f32),
    current_outer: (u32, u32),
    current_inner: (u32, u32),
    scale: f64,
    min: (f32, f32),
    max: Option<(f32, f32)>,
) -> (f32, f32) {
    let scale = sanitize_scale(scale);
    let border_w = f64::from(current_outer.0.saturating_sub(current_inner.0)) / scale;
    let border_h = f64::from(current_outer.1.saturating_sub(current_inner.1)) / scale;
    let inner_w = (f64::from(requested_outer.0) - border_w).max(1.0) as f32;
    let inner_h = (f64::from(requested_outer.1) - border_h).max(1.0) as f32;
    crate::window::frame::clamp_size((inner_w, inner_h), min, max)
}

/// Which AppKit zoom call [`WindowHandle::zoom`] should perform on a macOS window.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum MacZoomAction {
    /// Invoke `-[NSWindow performZoom:]`.
    PerformZoom,
    /// Invoke `-[NSWindow zoom:]` directly (titled resizable window whose standard traffic lights
    /// are hidden, so custom chrome zooms without AppKit beeping).
    Zoom,
    /// No-op (adopted panel, borderless, non-resizable, full screen, or disabled zoom button).
    Ignore,
}

/// Decides how macOS should carry out [`WindowHandle::zoom`] without beeping or mutating
/// `styleMask` on windows that cannot zoom natively.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(in crate::window) const fn macos_zoom_action(
    is_panel: bool,
    titled: bool,
    resizable: bool,
    full_screen: bool,
    zoom_button_visible: bool,
    zoom_button_enabled: bool,
) -> MacZoomAction {
    if is_panel || !titled || !resizable || full_screen || !zoom_button_enabled {
        return MacZoomAction::Ignore;
    }
    if zoom_button_visible {
        MacZoomAction::PerformZoom
    } else {
        MacZoomAction::Zoom
    }
}

fn native_outer_size(window: &Window) -> Option<(f32, f32)> {
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::current_outer_size(window)
    }
    #[cfg(target_os = "windows")]
    {
        crate::platform::win32::outer_size(window)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let size = window.outer_size();
        Some(physical_outer_size_to_logical((size.width, size.height), window.scale_factor()))
    }
}

impl WindowHandle {
    /// The window's current outer frame size `(width, height)` in logical points, including native
    /// titlebar and window borders.
    ///
    /// - **macOS:** reads `NSWindow.frame.size` (or the adopting `NSPanel.frame.size`) directly in
    ///   AppKit logical points.
    /// - **Windows:** reads `GetWindowRect` divided by the window's scale factor, matching the
    ///   outer-frame coordinate space of [`Self::placement`] and [`Self::set_outer_frame`].
    /// - **X11 / Wayland:** reads the window's outer size (including WM frame extents on X11 and
    ///   client-side frame borders on Wayland) divided by its scale factor.
    ///
    /// Returns `None` before creation, after closing, off the UI thread (on macOS), and on
    /// headless, web, or non-winit runs. Call it on the UI thread.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("editor", AppSpec::new("Editor", (960.0, 640.0), || (), |_, _| el()))
    ///     .on_window(|handle| {
    ///         if let Some((w, h)) = handle.outer_size() {
    ///             let _ = (w, h);
    ///         }
    ///     });
    /// let _ = spec;
    /// ```
    pub fn outer_size(&self) -> Option<(f32, f32)> {
        if let Ok(window) = self.window() {
            return native_outer_size(&window);
        }
        crate::sync::lock_unpoisoned(&self.native.non_winit_placement).as_ref().map(|(_, s)| *s)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn set_non_winit_placement(
        &self,
        placement: Option<crate::windows::WindowPlacement>,
        outer_size: Option<(f32, f32)>,
    ) {
        *crate::sync::lock_unpoisoned(&self.native.non_winit_placement) =
            placement.zip(outer_size);
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn seed_click_through_flag(&self, click_through: bool) {
        self.native.click_through.store(click_through, Ordering::Release);
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn is_click_through_flag(&self) -> bool {
        self.native.click_through.load(Ordering::Acquire)
    }

    /// Moves and resizes the window's outer frame atomically to top-left `position` and outer
    /// `size` in logical desktop points (negative `position` coordinates are valid for displays
    /// left of or above the primary display).
    ///
    /// - **macOS:** converts top-down global points to AppKit screen coordinates and calls
    ///   `NSWindow::setFrame:display:` (or the adopting `NSPanel`) in one atomic step, updating
    ///   Rune's surface and viewport without an intermediate frame jump.
    /// - **Windows:** restores the window if maximized, scales logical origin and size by the
    ///   window's scale factor, and applies both in a single `SetWindowPos` call.
    /// - **X11:** restores if maximized, derives content size from `size` minus current WM frame
    ///   extents (clamped to window size limits), and updates size and outer position.
    /// - **Wayland:** ignores `position` (compositor-owned) and applies the derived content size.
    /// - **Headless:** updates the window origin and size directly.
    ///
    /// Non-finite positions and non-finite or non-positive sizes are ignored. Safe to call from any
    /// thread; requests made before the window starts apply once it does, and the position and
    /// resulting content size are retained across native window recreation.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("inspector", AppSpec::new("Inspector", (480.0, 640.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_outer_frame((120.0, 80.0), (520.0, 700.0)));
    /// let _ = spec;
    /// ```
    pub fn set_outer_frame(&self, position: (f64, f64), size: (f32, f32)) {
        let Some((position, size)) = sanitize_outer_frame(position, size) else { return };
        self.send(move |slot| WakeEvent::OuterFrame(slot, position, size));
    }

    /// [`Tx::set_window_frame`](crate::Tx::set_window_frame) from outside a handler: moves and
    /// resizes the window's content frame to `frame` (`[x, y, width, height]` in top-down
    /// logical desktop points) on `spring`, or jumps immediately when `spring` is `None`,
    /// [`Spring::NONE`](crate::Spring::NONE), or Reduce Motion is enabled.
    ///
    /// Negative `x`/`y` coordinates are valid; non-finite coordinates and non-finite or
    /// non-positive dimensions are ignored. Retargets any in-flight move preserving velocity and
    /// notifies `on_frame_landed` once settled (or `superseded: true` if replaced mid-flight).
    /// Safe to call from any thread.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el, tok};
    ///
    /// let spec = WindowSpec::new("inspector", AppSpec::new("Inspector", (400.0, 300.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_frame([700.0, 400.0, 800.0, 600.0], Some(tok::motion::DEFAULT)));
    /// let _ = spec;
    /// ```
    pub fn set_frame(&self, frame: [f32; 4], spring: Option<crate::Spring>) {
        let Some([x, y, w, h]) = crate::window::frame::sanitize_frame(frame) else { return };
        let spring = spring.and_then(crate::window::frame::sanitize_spring);
        self.frame(crate::window::frame::FrameRequest {
            origin: Some((x, y)),
            size: Some((w, h)),
            animate: spring.is_some(),
            spring,
            ..Default::default()
        });
    }

    /// Triggers standard macOS window zoom (`NSWindow::performZoom:`), or toggles maximized state
    /// on other desktop platforms.
    ///
    /// - **macOS:** invokes `NSWindow::performZoom:` on titled, resizable, non-full-screen
    ///   ordinary windows (falling back to `NSWindow::zoom:` when standard traffic lights are
    ///   hidden via [`Titlebar::controls`](crate::Titlebar::controls) so custom chrome zooms
    ///   without AppKit beeping). Adopted `NSPanel`s, borderless windows, non-resizable windows,
    ///   full-screen windows, and windows with a disabled zoom button ignore it cleanly.
    /// - **Windows / X11 / Wayland:** toggles maximized state (same button and panel guards as
    ///   [`Tx::toggle_maximized`](crate::Tx::toggle_maximized)).
    /// - **Headless / Web / hidden or closed windows:** no-op.
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it shows.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("browser", AppSpec::new("Browser", (960.0, 640.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.zoom());
    /// let _ = spec;
    /// ```
    pub fn zoom(&self) {
        self.send(WakeEvent::Zoom);
    }

    /// Latest per-window CPU/GPU resource residency snapshot published by this window's host.
    ///
    /// Returns `None` before a snapshot is published (per-frame publishing is opt-in via
    /// [`crate::render::set_residency_tracking`]; `trim_unused` / `give_back` also publish),
    /// after GPU release/close, and on `wasm32` web targets.
    pub fn residency(&self) -> Option<crate::render::WindowResidency> {
        crate::sync::lock_unpoisoned(&self.native.residency).0
    }

    /// Latest per-kind GPU texture and buffer byte breakdown published by this window's host.
    ///
    /// Populated on demand via [`crate::Tx::read_gpu_resources`], on rest/trim, and on every drawn
    /// frame when [`crate::render::set_residency_tracking`] is enabled. Returns `None` before any
    /// snapshot is published, after GPU release/close, and on `wasm32` web targets.
    pub fn gpu_resource_usage(&self) -> Option<crate::render::GpuResourceUsage> {
        crate::sync::lock_unpoisoned(&self.native.residency).1
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn set_gpu_resource_usage(&self, usage: Option<crate::render::GpuResourceUsage>) {
        crate::sync::lock_unpoisoned(&self.native.residency).1 = usage;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn sync_gpu_snapshots(
        &self,
        snapshot: Option<crate::render::WindowResidency>,
        usage: Option<crate::render::GpuResourceUsage>,
    ) {
        *crate::sync::lock_unpoisoned(&self.native.residency) = (snapshot, usage);
    }
}
