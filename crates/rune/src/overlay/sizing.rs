//! Declarative content-driven sizing for overlays (`ContentSizing`, `ConfiguredOverlay::sizing`,
//! `min_size`, `max_size`, and `ConfiguredOverlay::fit_content_height`), pure clamping/rounding
//! helpers, an explicit Wayland layer-shell `PendingConfigure` state machine, and `OverlayCore`
//! pre-show measurement and same-frame resize integration.

#[cfg(not(target_arch = "wasm32"))]
use crate::machine::Effects;
#[cfg(not(target_arch = "wasm32"))]
use crate::OverlayPlacement;

/// How an overlay derives its surface size from its layout content.
///
/// Pass to [`ConfiguredOverlay::sizing`](crate::ConfiguredOverlay::sizing) (default
/// [`ContentSizing::Fixed`]), optionally bounded by
/// [`ConfiguredOverlay::min_size`](crate::ConfiguredOverlay::min_size) and
/// [`ConfiguredOverlay::max_size`](crate::ConfiguredOverlay::max_size).
/// [`ConfiguredOverlay::fit_content_height`](crate::ConfiguredOverlay::fit_content_height) is
/// shorthand for `.sizing(ContentSizing::FitHeight)`.
///
/// ```no_run
/// use rune::{ContentSizing, OverlayOptions, OverlaySpec, col, text};
///
/// let _candidates = OverlaySpec::new("candidates", (0.0, 0.0), |items: &Vec<String>, _| {
///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
/// })
/// .options(OverlayOptions::default())
/// .sizing(ContentSizing::Fit)
/// .max_size((420.0, 320.0));
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentSizing {
    /// Explicit fixed dimensions from [`OverlaySpec::size`](crate::OverlaySpec::size) or
    /// [`OverlayHandle::resize`](crate::OverlayHandle::resize) (the default).
    #[default]
    Fixed,
    /// Fit both width and height to the root element's natural layout size, clamped to
    /// `min_size`, `max_size`, and the target display's sizing bounds (on Windows,
    /// [`Display::work_area`](crate::Display::work_area) for edge placements and full display
    /// bounds for [`OverlayPlacement::Rect`](crate::OverlayPlacement::Rect); full display bounds
    /// on other platforms).
    Fit,
    /// Keep width fixed and fit height to the root element's natural layout height, clamped to
    /// `min_size`, `max_size`, and the target display's sizing bounds (see [`Self::Fit`]).
    FitHeight,
    /// Fit width to the root element's natural layout width and keep height fixed, clamped to
    /// `min_size`, `max_size`, and the target display's sizing bounds (see [`Self::Fit`]).
    FitWidth,
}

impl ContentSizing {
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn is_fixed(self) -> bool {
        matches!(self, Self::Fixed)
    }

    #[inline]
    pub(crate) const fn fits_width(self) -> bool {
        matches!(self, Self::Fit | Self::FitWidth)
    }

    #[inline]
    pub(crate) const fn fits_height(self) -> bool {
        matches!(self, Self::Fit | Self::FitHeight)
    }

    #[inline]
    pub(crate) const fn fits_any(self) -> bool {
        !matches!(self, Self::Fixed)
    }

    /// Strips any axis owned by the compositor (`stretched`) so content sizing fits only
    /// client-sized axes and never fights a compositor-stretched bar or dock axis.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) const fn without_compositor_axes(self, stretched: super::wayland_layer::CompositorSizedAxes) -> Self {
        match (self.fits_width() && !stretched.width, self.fits_height() && !stretched.height) {
            (true, true) => Self::Fit,
            (false, true) => Self::FitHeight,
            (true, false) => Self::FitWidth,
            (false, false) => Self::Fixed,
        }
    }
}

/// Optional `(min_size, max_size)` logical-point bounds for a content-sized root.
pub(crate) type SizeLimits = (Option<(f32, f32)>, Option<(f32, f32)>);

/// Configured content-sizing mode and optional logical-point bounds for an overlay.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SizingConfig {
    pub mode: ContentSizing,
    pub min_size: Option<(f32, f32)>,
    pub max_size: Option<(f32, f32)>,
}

/// Default GPU physical texture dimension fallback before a GPU adapter is created.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const DEFAULT_MAX_PHYS_DIM: u32 = 8192;

/// Rounds a logical-point dimension up to a whole number of physical pixels at `scale` so text
/// and borders never clip on fractional DPI scales (`1.0`, `1.25`, `1.5`, `2.0`, `3.0`).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn ceil_logical_to_pixels(points: f32, scale: f32) -> f32 {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let p = if points.is_finite() && points > 0.0 { points } else { 0.0 };
    (p * s).ceil() / s
}

/// Computes effective logical-point `(min, max)` bounds from `config`, target `work_area`,
/// backing `scale`, and physical surface limit `max_phys_dim`. When `min > max`, `min` clamps to
/// `max`. Always guarantees `1.0 <= min <= max`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn effective_bounds(
    config: SizingConfig,
    work_area: Option<(f32, f32)>,
    scale: f32,
    max_phys_dim: u32,
) -> ((f32, f32), (f32, f32)) {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let phys_max = ((max_phys_dim.max(1) as f32) / s).max(1.0);
    let cap = |limit: f32, opt: Option<f32>| match opt {
        Some(v) if v.is_finite() && v > 0.0 => limit.min(v),
        _ => limit,
    };
    let mut max_w = cap(phys_max, work_area.map(|a| a.0));
    let mut max_h = cap(phys_max, work_area.map(|a| a.1));
    max_w = cap(max_w, config.max_size.map(|m| m.0)).max(1.0);
    max_h = cap(max_h, config.max_size.map(|m| m.1)).max(1.0);

    let clean_min = |opt: Option<f32>, hi: f32| match opt {
        Some(v) if v.is_finite() && v > 0.0 => v.max(1.0).min(hi),
        _ => 1.0_f32.min(hi),
    };
    let min_w = clean_min(config.min_size.map(|m| m.0), max_w);
    let min_h = clean_min(config.min_size.map(|m| m.1), max_h);
    ((min_w, min_h), (max_w, max_h))
}

/// Root `(min_size, max_size)` layout constraints passed to Taffy so wrapping text wraps at
/// effective `max_w` instead of laying out on one unbounded line.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn layout_limits(
    config: SizingConfig,
    work_area: Option<(f32, f32)>,
    scale: f32,
    max_phys_dim: u32,
) -> SizeLimits {
    if config.mode.is_fixed() {
        return (None, None);
    }
    let (min, max) = effective_bounds(config, work_area, scale, max_phys_dim);
    (Some(min), Some(max))
}

/// Resolves the final logical overlay size `(width, height)` for a `ContentSizing` overlay.
///
/// - `OverlayPlacement::FullScreen` always overrides content sizing.
/// - `ContentSizing::Fixed` preserves `fixed_size` (clamped `>= 1.0`).
/// - Fitted axes round up to whole physical pixels (`ceil_logical_to_pixels`) and clamp to
///   `[min_size.max(1.0), min(max_size, work_area, max_phys_dim / scale)]`. Zero-size content
///   clamps to the 1 pt floor so transparent overlays stay live and clear.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_content_size(
    config: SizingConfig,
    placement: Option<OverlayPlacement>,
    fixed_size: (f32, f32),
    measured: (f32, f32),
    work_area: Option<(f32, f32)>,
    scale: f32,
    max_phys_dim: u32,
) -> (f32, f32) {
    if matches!(placement, Some(OverlayPlacement::FullScreen)) {
        let full = work_area.unwrap_or(fixed_size);
        return (full.0.max(1.0), full.1.max(1.0));
    }
    let base = match placement {
        Some(OverlayPlacement::Rect { width, height, .. }) => (width.max(1.0), height.max(1.0)),
        _ => (fixed_size.0.max(1.0), fixed_size.1.max(1.0)),
    };
    if config.mode.is_fixed() {
        return base;
    }
    let (min, max) = effective_bounds(config, work_area, scale, max_phys_dim);
    let fit_axis = |v: f32, lo: f32, hi: f32| ceil_logical_to_pixels(v, scale).clamp(lo, hi);
    let w = if config.mode.fits_width() { fit_axis(measured.0, min.0, max.0) } else { base.0 };
    let h = if config.mode.fits_height() { fit_axis(measured.1, min.1, max.1) } else { base.1 };
    (w.max(1.0), h.max(1.0))
}

/// Whether `next` differs materially from `current` at backing `scale` (avoids floating-point
/// churn at repeating fractional scales such as `1.5`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn size_changed(current: (f32, f32), next: (f32, f32), scale: f32) -> bool {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let cur_px = ((current.0 * s).round() as i64, (current.1 * s).round() as i64);
    let nxt_px = ((next.0 * s).round() as i64, (next.1 * s).round() as i64);
    cur_px != nxt_px || (current.0 - next.0).abs() > 1e-3 || (current.1 - next.1).abs() > 1e-3
}

/// Like `overlay::options::local_rect_with_pointer`, preserving `(x, y)` on
/// `OverlayPlacement::Rect` while substituting `at.size` on axes fitted by `sizing`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn local_rect_for_pointer(
    at: crate::overlay::Placement,
    placement: Option<OverlayPlacement>,
    area: (f32, f32),
    sizing: ContentSizing,
    pointer: Option<(f32, f32)>,
) -> [f32; 4] {
    if let Some(OverlayPlacement::Rect { x, y, width, height }) = placement {
        let w = if sizing.fits_width() { at.size.0.max(1.0) } else { width.max(1.0) };
        let h = if sizing.fits_height() { at.size.1.max(1.0) } else { height.max(1.0) };
        return [x, y, w, h];
    }
    crate::overlay::options::local_rect_with_pointer(at, placement, area, pointer)
}

/// Like `overlay::options::local_rect`, preserving `(x, y)` on `OverlayPlacement::Rect` while
/// substituting `at.size` on axes fitted by `sizing`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn local_rect_for(
    at: crate::overlay::Placement,
    placement: Option<OverlayPlacement>,
    area: (f32, f32),
    sizing: ContentSizing,
) -> [f32; 4] {
    local_rect_for_pointer(at, placement, area, sizing, None)
}

/// Explicit state machine for Wayland `zwlr_layer_surface_v1` asynchronous content-driven resize
/// configures: after sending `set_size` + `commit`, holds the previous frame until the compositor
/// answers with `configure` (including when the compositor clamps or keeps the old size).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WaylandResize {
    #[default]
    Ready,
    PendingConfigure { target: (u32, u32) },
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaylandResizeEvent {
    RequestResize((u32, u32)),
    Configured((u32, u32)),
    Reset,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaylandResizeEffect {
    CommitAndHold((u32, u32)),
    ApplyConfigured((u32, u32)),
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
impl WaylandResize {
    pub(crate) fn step(&mut self, event: WaylandResizeEvent) -> Effects<WaylandResizeEffect> {
        match (*self, event) {
            (_, WaylandResizeEvent::Reset) => {
                *self = Self::Ready;
                Effects::none()
            }
            (Self::Ready, WaylandResizeEvent::RequestResize(target)) => {
                let target = (target.0.max(1), target.1.max(1));
                *self = Self::PendingConfigure { target };
                Effects::one(WaylandResizeEffect::CommitAndHold(target))
            }
            (Self::PendingConfigure { target }, WaylandResizeEvent::RequestResize(next)) => {
                let next = (next.0.max(1), next.1.max(1));
                if next == target {
                    Effects::none()
                } else {
                    *self = Self::PendingConfigure { target: next };
                    Effects::one(WaylandResizeEffect::CommitAndHold(next))
                }
            }
            (Self::PendingConfigure { target }, WaylandResizeEvent::Configured((w, h))) => {
                *self = Self::Ready;
                let resolved = (if w == 0 { target.0 } else { w }, if h == 0 { target.1 } else { h });
                Effects::one(WaylandResizeEffect::ApplyConfigured(resolved))
            }
            (Self::Ready, WaylandResizeEvent::Configured(size)) => {
                *self = Self::Ready;
                Effects::one(WaylandResizeEffect::ApplyConfigured(size))
            }
        }
    }

    #[inline]
    pub(crate) const fn is_pending(self) -> bool {
        matches!(self, Self::PendingConfigure { .. })
    }
}

/// Outcome of handling a content-driven resize on a Wayland layer-shell overlay.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaylandContentResize {
    /// Not backed by a Wayland layer surface; use the synchronous GPU resize path.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    NotLayer,
    /// The layer surface is already configured at the quantized integer size and is not
    /// awaiting a configure; present this frame without holding or reacquiring.
    Unchanged,
    /// A `set_size` + `commit` is in flight; drop this drawable and wait for `configure`.
    Hold,
}

/// Resolved outcome of applying a Wayland `zwlr_layer_surface_v1.configure(w, h)` event.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WaylandConfiguredSize {
    /// Confirmed logical overlay size to store in `at.size` and pass to `rescale`.
    pub size: (f32, f32),
    /// Whether the GPU swapchain or runtime viewport needs `rescale` to match `size`.
    pub needs_rescale: bool,
}

/// Plans a content-driven resize on a Wayland layer-shell surface without mutating the currently
/// configured `current_size` (`at.size`).
///
/// Leaving `current_size` intact until the compositor confirms via `configure` ensures
/// `apply_wayland_configure` always detects the transition and rescales the swapchain, while
/// keeping input bounds accurate for the frame still on screen. When `state` is `Ready` and the
/// integer layer target already matches `current_size`, returns `WaylandContentResize::Unchanged`
/// instead of sending a no-op commit that may never elicit a `configure`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn plan_wayland_content_resize(
    state: &mut WaylandResize,
    current_size: (f32, f32),
    next: (f32, f32),
) -> (WaylandContentResize, Option<(u32, u32)>) {
    let target = (next.0.ceil().max(1.0) as u32, next.1.ceil().max(1.0) as u32);
    if !state.is_pending() && (target.0 as f32, target.1 as f32) == current_size {
        return (WaylandContentResize::Unchanged, None);
    }
    let mut commit_target = None;
    for effect in state.step(WaylandResizeEvent::RequestResize(target)) {
        if let WaylandResizeEffect::CommitAndHold(t) = effect {
            commit_target = Some(t);
        }
    }
    (WaylandContentResize::Hold, commit_target)
}

/// Steps `state` on a compositor `configure(w, h)` and decides whether the live GPU surface must
/// be rescaled.
///
/// Compares the configured size against `current_size` (`at.size`), the runtime's
/// `window_viewport`, and the live swapchain's pixel dimensions (`live_config_px`) so any
/// mismatch always triggers `rescale`.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn apply_wayland_configure(
    state: &mut WaylandResize,
    configured: (u32, u32),
    current_size: (f32, f32),
    runtime_viewport: (f32, f32),
    live_config_px: Option<(u32, u32)>,
    scale: f32,
    max_surface_dim: u32,
) -> Option<WaylandConfiguredSize> {
    apply_wayland_configure_inner(
        state,
        configured,
        current_size,
        runtime_viewport,
        live_config_px,
        |size| super::surface::overlay_rescale_size(size, scale, max_surface_dim),
    )
}

/// Like [`apply_wayland_configure`], computing expected swapchain dimensions from an exact
/// Wayland [`SurfaceScale`] so fractional 120ths match `wp_viewport` buffers without `f32` drift.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
))]
pub(crate) fn apply_wayland_configure_with_scale(
    state: &mut WaylandResize,
    configured: (u32, u32),
    current_size: (f32, f32),
    runtime_viewport: (f32, f32),
    live_config_px: Option<(u32, u32)>,
    scale: crate::platform::layer_shell_machine::scale::SurfaceScale,
    max_surface_dim: u32,
) -> Option<WaylandConfiguredSize> {
    apply_wayland_configure_inner(
        state,
        configured,
        current_size,
        runtime_viewport,
        live_config_px,
        |size| scale.buffer_size(size, max_surface_dim),
    )
}

#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
fn apply_wayland_configure_inner(
    state: &mut WaylandResize,
    configured: (u32, u32),
    current_size: (f32, f32),
    runtime_viewport: (f32, f32),
    live_config_px: Option<(u32, u32)>,
    expected_px_for: impl Fn((f32, f32)) -> (u32, u32),
) -> Option<WaylandConfiguredSize> {
    let mut out = None;
    for effect in state.step(WaylandResizeEvent::Configured(configured)) {
        let WaylandResizeEffect::ApplyConfigured((cw, ch)) = effect else { continue };
        let size = (
            if cw == 0 { current_size.0 } else { cw as f32 },
            if ch == 0 { current_size.1 } else { ch as f32 },
        );
        let expected_px = expected_px_for(size);
        let needs_rescale = size != current_size
            || runtime_viewport != size
            || live_config_px.is_some_and(|px| px != expected_px);
        out = Some(WaylandConfiguredSize { size, needs_rescale });
    }
    out
}

/// Selects the physical pixel bounds `(width, height)` that cap fitted axes on a display.
///
/// Mirrors `overlay::placement::position_in`: edge placements (`None` and
/// `OverlayPlacement::Edge`) use `work_area_size` when available (Windows `rcWork`), while
/// `OverlayPlacement::Rect` and `OverlayPlacement::FullScreen` stay in full `display_size`
/// coordinates.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn target_area_px(
    placement: Option<OverlayPlacement>,
    display_size: (u32, u32),
    work_area_size: Option<(u32, u32)>,
) -> (u32, u32) {
    match placement {
        Some(OverlayPlacement::FullScreen | OverlayPlacement::Rect { .. }) => display_size,
        Some(OverlayPlacement::Edge { .. } | OverlayPlacement::AtPointer { .. }) | None => {
            work_area_size.unwrap_or(display_size)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl super::OverlayCore {
    /// Resolves `(display_bounds_points, backing_scale)` for the overlay's target display.
    ///
    /// On Windows, edge placements (`None` and `OverlayPlacement::Edge`) use `rcWork`
    /// (`Display::work_area`), whereas `OverlayPlacement::Rect` and `OverlayPlacement::FullScreen`
    /// use full display bounds to match `overlay::placement::position_in`. Other platforms use
    /// full display bounds for all placements.
    pub(super) fn target_metrics(
        &self,
        event_loop: &winit::event_loop::ActiveEventLoop,
    ) -> (Option<(f32, f32)>, f32) {
        #[cfg(target_os = "macos")]
        {
            let scale = self
                .live_window()
                .map(|w| crate::window::backing_scale(w))
                .or_else(|| {
                    super::placement::monitor(event_loop, &self.options.display)
                        .map(|m| m.scale_factor() as f32)
                })
                .unwrap_or(1.0);
            let area = self
                .panel
                .as_ref()
                .and_then(|p| p.screen_area(self.at, &self.options))
                .or_else(|| crate::platform::macos::overlay_screen_area(&self.options))
                .or_else(|| {
                    super::placement::monitor(event_loop, &self.options.display).map(|m| {
                        let l = m.size().to_logical::<f32>(m.scale_factor());
                        (l.width, l.height)
                    })
                });
            (area, scale.max(0.5))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let monitor = self
                .live_window()
                .and_then(|w| w.current_monitor())
                .or_else(|| super::placement::monitor(event_loop, &self.options.display));
            let scale = self
                .live_window()
                .map(|w| crate::window::backing_scale(w))
                .or_else(|| self.live_scale())
                .or_else(|| monitor.as_ref().map(|m| m.scale_factor() as f32))
                .unwrap_or(1.0);
            let area = monitor.map(|m| {
                #[cfg(target_os = "windows")]
                {
                    let s = m.scale_factor() as f32;
                    let px = target_area_px(
                        self.options.placement,
                        (m.size().width, m.size().height),
                        crate::platform::win32::work_area(&m).map(|(_, size)| size),
                    );
                    (px.0 as f32 / s, px.1 as f32 / s)
                }
                #[cfg(not(target_os = "windows"))]
                super::placement::monitor_logical_area(event_loop, &m)
            });
            (area, scale.max(0.5))
        }
    }

    pub(super) fn max_phys_dim(&self) -> u32 {
        #[cfg(target_os = "windows")]
        if self.cpu.is_some() || (self.requested_renderer.is_cpu() && !self.cpu_layered_failed) {
            return crate::platform::win32::layered::MAX_LAYERED_DIM;
        }
        self.gpu
            .as_ref()
            .map_or(DEFAULT_MAX_PHYS_DIM, |g| g.device.limits().max_texture_dimension_2d)
    }

    /// Non-committing pre-show / prewarm measurement at the target monitor's scale, work area,
    /// bounds, and planned `RendererKind`. Updates `self.canvas_size` and `self.at.size`.
    pub(super) fn fit_for_show_in(
        &mut self,
        app: &mut dyn super::OverlayApp,
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
    ) {
        self.fit_for_show_with_live(app, event_loop, self.has_live_wayland_layer_surface());
    }

    pub(super) fn fit_for_show_with_live(
        &mut self,
        app: &mut dyn super::OverlayApp,
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
        use_live_stretched_axis: bool,
    ) {
        let effective = self.effective_sizing_config();
        if effective.mode.is_fixed() {
            self.sync_runtime_sizing(app.rt_mut());
            return;
        }
        let (work_area, scale) = match event_loop {
            Some(el) => {
                let (area, scale) = self.target_metrics(el);
                if area.is_some() { self.last_work_area = area; }
                (self.last_work_area, scale)
            }
            None => (self.last_work_area, self.live_scale().unwrap_or_else(|| app.rt().window_scale())),
        };
        #[cfg(target_os = "windows")]
        let cpu_failed = self.cpu_layered_failed;
        #[cfg(not(target_os = "windows"))]
        let cpu_failed = false;
        let planned_kind = super::cpu::select_overlay_backend(
            super::cpu::OverlayTarget::current(),
            self.requested_renderer,
            app.has_compositor(),
            cpu_failed,
        )
        .renderer_kind();
        let max_phys = self.max_phys_dim();
        let limits = layout_limits(effective, work_area, scale, max_phys);
        let stretched = self.compositor_sized_axes();
        let base = match self.options.placement {
            Some(OverlayPlacement::Rect { width, height, .. }) => (width.max(1.0), height.max(1.0)),
            _ => {
                let insets = super::wayland_layer::span_insets_for_placement(
                    self.at,
                    self.options.placement,
                    self.wayland_layer.span_insets,
                );
                super::wayland_layer::stretched_base_size(
                    stretched,
                    self.canvas_size,
                    use_live_stretched_axis.then_some(self.at.size),
                    work_area,
                    insets,
                )
            }
        };
        let mode_changed = {
            let rt = app.rt_mut();
            let changed = rt.host.content_sizing != effective.mode;
            rt.set_renderer_kind(planned_kind);
            rt.host.content_sizing = effective.mode;
            rt.host.content_limits = limits;
            if rt.window_viewport() != base || (rt.window_scale() - scale).abs() > f32::EPSILON {
                rt.set_viewport(base, scale);
            }
            changed
        };
        let fitted = if mode_changed || app.rt().stats.commits == 0 || app.rt().stale() {
            let raw = app.measure_content();
            resolve_content_size(effective, self.options.placement, base, raw, work_area, scale, max_phys)
        } else {
            let current = (if stretched.width { base.0 } else { self.canvas_size.0 }, if stretched.height { base.1 } else { self.canvas_size.1 });
            resolve_content_size(effective, self.options.placement, base, current, work_area, scale, max_phys)
        };
        self.record_client_size(fitted);
        self.at.size = fitted;
        app.rt_mut().set_viewport(fitted, scale);
    }

    /// Checks right after a runtime step whether a live content-sized overlay needs a
    /// same-frame resize before painting and presenting.
    pub(super) fn take_live_fit_resize(&mut self, rt: &mut crate::runtime::RuntimeCore) -> Option<(f32, f32)> {
        let effective = self.effective_sizing_config();
        if effective.mode.is_fixed() {
            rt.host.overlay_fit.take();
            return None;
        }
        let raw = rt.host.overlay_fit.take()?;
        let scale = self.live_scale().unwrap_or_else(|| rt.window_scale());
        let next = resolve_content_size(
            effective,
            self.options.placement,
            self.at.size,
            raw,
            self.last_work_area,
            scale,
            self.max_phys_dim(),
        );
        self.record_client_size(next);
        size_changed(self.at.size, next, scale).then_some(next)
    }

    /// Same-frame content resize on a live GPU overlay (after the old drawable is dropped and
    /// before acquiring the replacement drawable).
    pub(super) fn apply_content_resize_gpu(
        &mut self,
        app: &mut dyn super::OverlayApp,
        #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_variables))]
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
        next: (f32, f32),
    ) -> bool {
        self.at.size = next;
        self.record_client_size(next);
        let Some(live) = self.surface.live_mut() else { return false };
        let scale = live.scale;
        match &mut live.backing {
            super::Backing::Window(window) => {
                #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_variables))]
                let window = window.clone();
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.panel {
                    if self.position_owner.is_managed() {
                        panel.place_sized(self.at, &self.options, self.sizing.mode);
                    } else {
                        panel.resize(self.at.size);
                    }
                    self.sync_origin(app.rt_mut(), &window);
                } else {
                    let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                    if let Some(el) = event_loop && self.position_owner.is_managed() {
                        self.place_window(app.rt_mut(), el, &window);
                    } else {
                        self.sync_origin(app.rt_mut(), &window);
                    }
                }
                #[cfg(target_os = "windows")]
                {
                    let phys = crate::overlay::surface::overlay_rescale_size(next, scale, self.max_phys_dim());
                    if let Some(el) = event_loop && self.position_owner.is_managed() {
                        if let Some(pos) = super::placement::position(el, self.at, &self.options) {
                            crate::platform::win32::set_window_rect(&window, (pos.x, pos.y), phys);
                            self.origin = Some(pos);
                            self.sync_origin(app.rt_mut(), &window);
                        } else {
                            let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                            self.sync_origin(app.rt_mut(), &window);
                        }
                    } else {
                        let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                        self.sync_origin(app.rt_mut(), &window);
                    }
                    if let Some(native) = &self.native { native.update_geometry(); }
                }
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                {
                    let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                    if let Some(el) = event_loop && self.position_owner.is_managed() {
                        self.place_window(app.rt_mut(), el, &window);
                    } else {
                        self.sync_origin(app.rt_mut(), &window);
                        #[cfg(x11)]
                        if let Some(x11) = &self.x11 { x11.update_geometry(); }
                    }
                }
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            super::Backing::Layer(_) => return false,
            #[cfg(x11)]
            super::Backing::Xwayland(_) => {
                self.place_xwayland(app, event_loop);
                return self.surface.live().is_some();
            }
        }
        if let Some(live) = self.surface.live_mut() {
            live.scale = 0.0;
        }
        if let Some(gpu) = self.gpu.clone() {
            self.rescale(app, &gpu, scale);
        }
        self.surface.live().is_some()
    }

    /// Wayland layer-shell: sends `layer.place(...)` + `layer.commit()` at the requested size
    /// without mutating `self.at.size`, and enters `PendingConfigure` so the previous frame stays
    /// on screen until the compositor confirms via `configure`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) fn wayland_request_content_resize(&mut self, next: (f32, f32)) -> WaylandContentResize {
        let Some(super::Backing::Layer(layer)) = self.surface.live().map(|l| &l.backing) else {
            return WaylandContentResize::NotLayer;
        };
        if layer.is_session_lock() {
            return WaylandContentResize::Unchanged;
        }
        self.record_client_size(next);
        let (action, commit_target) = plan_wayland_content_resize(&mut self.wayland_resize, self.at.size, next);
        if let Some(target) = commit_target {
            if let Some(super::Live { backing: super::Backing::Layer(layer), .. }) = self.surface.live_mut() {
                layer.place(super::Placement { size: (target.0 as f32, target.1 as f32), ..self.at });
            }
            self.commit_live_layer();
        }
        action
    }

    /// Same-frame content resize on a live Windows CPU layered overlay right after `frame::step`
    /// and before `paint_and_present`, so `UpdateLayeredWindowIndirect` atomically updates
    /// origin, size, and pixels in one Win32 call.
    #[cfg(target_os = "windows")]
    pub(super) fn apply_content_resize_cpu(
        &mut self,
        app: &mut dyn super::OverlayApp,
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
        next: (f32, f32),
    ) {
        self.at.size = next;
        self.record_client_size(next);
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return };
        if let Some(el) = event_loop
            && self.position_owner.is_managed()
            && let Some(pos) = super::placement::position(el, self.at, &self.options)
        {
            self.origin = Some(pos);
            let scale = self.cpu.as_ref().map_or(1.0, |c| c.scale);
            app.rt_mut().set_window_pixels(Some((pos.x, pos.y)));
            self.origin_moved(app.rt_mut(), (pos.x as f32 / scale, pos.y as f32 / scale));
            self.publish_screen_origin((pos.x, pos.y), scale);
        }
        let scale = self.cpu.as_ref().map_or_else(|| crate::window::backing_scale(&window), |c| c.scale);
        if let Some(cpu) = self.cpu.as_mut() {
            cpu.size = crate::platform::win32::layered::bounded_layered_size(next, scale);
            cpu.engine.invalidate_full();
        }
        app.rt_mut().set_viewport(next, scale);
        if let Some(native) = &self.native { native.update_geometry(); }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "sizing_tests.rs"]
mod tests;
