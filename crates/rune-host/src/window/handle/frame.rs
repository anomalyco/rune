//! Outer-frame queries, atomic outer-frame placement, and macOS zoom on [`WindowHandle`].

use super::*;
use crate::render::GpuResourceUsage;
use crate::render::residency::{
    LayerSurfacePools, ResidencyDetail, ResidencySample, WindowResidency,
};

/// Returns `scale` when positive and finite, otherwise `1.0`.
#[cfg_attr(all(target_os = "macos", not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn sanitize_scale(scale: f64) -> f64 {
    if scale > 0.0 && scale.is_finite() { scale } else { 1.0 }
}

/// Converts a physical outer frame `(width, height)` in pixels to logical points at `scale`.
#[cfg_attr(all(target_os = "macos", not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn physical_outer_size_to_logical(size: (u32, u32), scale: f64) -> (f32, f32) {
    let scale = sanitize_scale(scale);
    ((f64::from(size.0) / scale) as f32, (f64::from(size.1) / scale) as f32)
}

/// Validates an outer-frame request: finite desktop origin (negative coordinates are valid) and
/// strictly positive, finite outer dimensions.
#[doc(hidden)] pub fn sanitize_outer_frame(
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
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn top_down_to_appkit_rect(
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
#[doc(hidden)] pub fn outer_to_inner_logical_size(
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
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MacZoomAction {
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
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn macos_zoom_action(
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

/// A window's last residency publication and the detail its publications carry.
///
/// Owner totals, GPU usage, and the optional `LayerSurfaces` breakdown sit under one lock and a
/// publication replaces them together, so a reader never pairs owners from one sample with
/// classes from another.
#[derive(Default)]
#[doc(hidden)] pub struct ResidencyCell {
    slot: Mutex<ResidencySlot>,
    /// [`ResidencyDetail::as_u8`]. Read once per publication; untracked drawn frames never read it.
    #[doc(hidden)] pub detail: std::sync::atomic::AtomicU8,
}

#[derive(Default)]
#[doc(hidden)] pub struct ResidencySlot {
    #[doc(hidden)] pub residency: Option<WindowResidency>,
    #[doc(hidden)] pub usage: Option<GpuResourceUsage>,
    /// From the same walk as `residency`, and `Some` only while it is. Boxed, so a window that
    /// never asks for detail holds one pointer instead of nine owner rows.
    #[doc(hidden)] pub layer_pools: Option<Box<LayerSurfacePools>>,
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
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

/// Pre-hide snapshot captured when `Host::vanish` hides a window for quit, before `Win::hide` can
/// trigger a platform transition (such as macOS exiting a native full-screen Space on
/// `set_visible(false)`) that would clobber state read by `on_quit` or `on_close` hooks.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct VanishSnapshot {
    #[doc(hidden)] pub placement: Option<crate::windows::WindowPlacement>,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub restorable_state: Option<Vec<u8>>,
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
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if let Ok(window) = self.window() {
            return native_outer_size(&window);
        }
        crate::sync::lock_unpoisoned(&self.native.non_winit_placement).as_ref().map(|(_, s)| *s)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn set_non_winit_placement(
        &self,
        placement: Option<crate::windows::WindowPlacement>,
        outer_size: Option<(f32, f32)>,
    ) {
        *crate::sync::lock_unpoisoned(&self.native.non_winit_placement) =
            placement.zip(outer_size);
    }

    /// Records the window's pre-vanish state once before `Host::vanish` hides it. Repeated
    /// `vanish` calls during the same quit keep the first snapshot so a later call cannot
    /// overwrite it with an already-hidden or exiting-fullscreen window.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn capture_vanish_snapshot(&self, sample: impl FnOnce() -> VanishSnapshot) {
        if crate::sync::lock_unpoisoned(&self.native.vanished).is_some() {
            return;
        }
        let snapshot = sample();
        let mut slot = crate::sync::lock_unpoisoned(&self.native.vanished);
        if slot.is_none() {
            *slot = Some(snapshot);
        }
    }

    /// Clears any pre-vanish snapshot when the window is shown again, recreated, or detached.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn clear_vanish_snapshot(&self) {
        *crate::sync::lock_unpoisoned(&self.native.vanished) = None;
    }

    /// Whether `Host::vanish` has hidden this window and it has not been shown again.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn is_vanished(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.native.vanished).is_some()
    }

    /// Returns the captured pre-vanish placement while vanished, or calls `sample_live` otherwise.
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn resolve_live_placement(
        &self,
        sample_live: impl FnOnce() -> Option<crate::windows::WindowPlacement>,
    ) -> Option<crate::windows::WindowPlacement> {
        let cached = crate::sync::lock_unpoisoned(&self.native.vanished)
            .as_ref()
            .and_then(|snap| snap.placement);
        cached.or_else(sample_live)
    }

    /// Returns the captured pre-vanish macOS restorable state on the main thread, if any.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn vanished_restorable_state(&self) -> Option<Vec<u8>> {
        if !crate::platform::macos::is_main_thread() {
            return None;
        }
        crate::sync::lock_unpoisoned(&self.native.vanished)
            .as_ref()
            .and_then(|snap| snap.restorable_state.clone())
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn seed_click_through_flag(&self, click_through: bool) {
        self.seed_click_through(click_through);
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn is_click_through_flag(&self) -> bool {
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
    /// or after GPU release/loss/close.
    pub fn residency(&self) -> Option<WindowResidency> {
        crate::sync::lock_unpoisoned(&self.native.residency.slot).residency
    }

    /// The latest residency publication with its `LayerSurfaces` breakdown, read in one lock.
    ///
    /// `layer_pools()` is `Some` only when that publication captured it (see
    /// [`Self::set_residency_detail`]); it always comes from the same walk as `residency()` and
    /// is never kept from an earlier publication. `None` whenever [`Self::residency`] is.
    pub fn residency_sample(&self) -> Option<ResidencySample> {
        let slot = crate::sync::lock_unpoisoned(&self.native.residency.slot);
        let pools = slot.layer_pools.as_deref().copied();
        slot.residency.map(|r| ResidencySample::new(r, pools))
    }

    /// Sets how much detail this window's residency publications carry ([`ResidencyDetail::Owners`]
    /// by default). Each window chooses its own; other windows keep publishing owner totals only.
    ///
    /// [`ResidencyDetail::LayerPools`] adds the `LayerSurfaces` breakdown to every later
    /// publication from this window (per drawn frame while
    /// [`crate::render::set_residency_tracking`] is on, on rest, trim, and park) from the same walk,
    /// with no second walk. It does not turn on per-frame publishing by itself.
    /// [`ResidencyDetail::Owners`] drops any stored breakdown at once.
    pub fn set_residency_detail(&self, detail: ResidencyDetail) {
        self.native
            .residency
            .detail
            .store(detail.as_u8(), Ordering::Relaxed);
        if detail == ResidencyDetail::Owners {
            crate::sync::lock_unpoisoned(&self.native.residency.slot).layer_pools = None;
        }
    }

    /// The detail this window's residency publications carry.
    #[inline]
    pub fn residency_detail(&self) -> ResidencyDetail {
        ResidencyDetail::from_u8(self.native.residency.detail.load(Ordering::Relaxed))
    }

    /// Latest per-kind GPU texture and buffer byte breakdown published by this window's host.
    ///
    /// Populated on demand via [`crate::Tx::read_gpu_resources`], on rest/trim, and on every drawn
    /// frame when [`crate::render::set_residency_tracking`] is enabled. Returns `None` before any
    /// snapshot is published, or after GPU release/loss/close.
    pub fn gpu_resource_usage(&self) -> Option<GpuResourceUsage> {
        crate::sync::lock_unpoisoned(&self.native.residency.slot).usage
    }

    /// Usage-only update: the residency publication and its breakdown stay as they are.
    #[doc(hidden)] pub fn set_gpu_resource_usage(&self, usage: Option<GpuResourceUsage>) {
        crate::sync::lock_unpoisoned(&self.native.residency.slot).usage = usage;
    }

    /// Replaces the residency publication, its breakdown, and GPU usage together under one lock.
    /// `None` clears them (GPU release, loss, or close). A kept breakdown box is reused.
    #[doc(hidden)] pub fn sync_gpu_snapshots(
        &self,
        sample: Option<ResidencySample>,
        usage: Option<GpuResourceUsage>,
    ) {
        let mut slot = crate::sync::lock_unpoisoned(&self.native.residency.slot);
        slot.residency = sample.map(|s| s.residency());
        slot.usage = usage;
        match (sample.and_then(|s| s.layer_pools()), &mut slot.layer_pools) {
            (Some(pools), Some(kept)) => **kept = pools,
            (pools, kept) => *kept = pools.map(Box::new),
        }
    }

    /// Publishes the runtime's reading (GPU owners plus fresh CPU counters) with `layer_pools`
    /// from the walk that produced its GPU owners.
    #[doc(hidden)] pub fn sync_runtime_residency(
        &self,
        rt: &crate::runtime::RuntimeCore,
        layer_pools: Option<LayerSurfacePools>,
    ) {
        let sample = ResidencySample::new(rt.residency_snapshot(), layer_pools);
        self.sync_gpu_snapshots(Some(sample), rt.gpu_resource_usage());
    }
}
