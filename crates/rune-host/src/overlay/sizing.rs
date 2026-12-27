//! Declarative content-driven sizing for overlays (`ContentSizing`, `OverlaySpec::sizing`,
//! `min_size`, `max_size`, and `OverlaySpec::fit_content_height`), pure clamping/rounding
//! helpers, an explicit Wayland layer-shell `PendingConfigure` state machine, and `OverlayCore`
//! pre-show measurement and same-frame resize integration.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::machine::Effects;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::options::{sanitize_coord, sanitize_dim};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::OverlayPlacement;

#[doc(hidden)] pub mod content;
pub use content::ContentSizing;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod fit;

#[doc(hidden)] pub use rune_el::runtime_pods::overlay::SizeLimits;

/// Configured content-sizing mode and optional logical-point bounds for an overlay.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct SizingConfig {
    pub mode: ContentSizing,
    pub min_size: Option<(f32, f32)>,
    pub max_size: Option<(f32, f32)>,
}

/// Default GPU physical texture dimension fallback before a GPU adapter is created.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const DEFAULT_MAX_PHYS_DIM: u32 = 8192;

/// Rounds a logical-point dimension up to a whole number of physical pixels at `scale` so text
/// and borders never clip on fractional DPI scales (`1.0`, `1.25`, `1.5`, `2.0`, `3.0`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn ceil_logical_to_pixels(points: f32, scale: f32) -> f32 {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let p = if points.is_finite() && points > 0.0 { points } else { 0.0 };
    (p * s).ceil() / s
}

/// Computes effective logical-point `(min, max)` bounds from `config`, target `work_area`,
/// backing `scale`, and physical surface limit `max_phys_dim`. When `min > max`, `min` clamps to
/// `max`. Always guarantees `1.0 <= min <= max`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn effective_bounds(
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn layout_limits(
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_content_size(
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
        return (sanitize_dim(full.0), sanitize_dim(full.1));
    }
    let base = match placement {
        Some(OverlayPlacement::Rect { width, height, .. }) => (sanitize_dim(width), sanitize_dim(height)),
        _ => (sanitize_dim(fixed_size.0), sanitize_dim(fixed_size.1)),
    };
    if config.mode.is_fixed() {
        return base;
    }
    let (min, max) = effective_bounds(config, work_area, scale, max_phys_dim);
    let fit_axis = |v: f32, lo: f32, hi: f32| ceil_logical_to_pixels(v, scale).clamp(lo, hi);
    let w = if config.mode.fits_width() { fit_axis(measured.0, min.0, max.0) } else { base.0 };
    let h = if config.mode.fits_height() { fit_axis(measured.1, min.1, max.1) } else { base.1 };
    (sanitize_dim(w), sanitize_dim(h))
}

/// Whether `next` differs materially from `current` at backing `scale` (avoids floating-point
/// churn at repeating fractional scales such as `1.5`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn size_changed(current: (f32, f32), next: (f32, f32), scale: f32) -> bool {
    if current.0.is_finite() != next.0.is_finite() || current.1.is_finite() != next.1.is_finite() {
        return true;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let axis_changed = |a: f32, b: f32| {
        if !a.is_finite() {
            return a.is_nan() != b.is_nan() || (!a.is_nan() && a.is_sign_positive() != b.is_sign_positive());
        }
        (a * s).round() as i64 != (b * s).round() as i64 || (a - b).abs() > 1e-3
    };
    axis_changed(current.0, next.0) || axis_changed(current.1, next.1)
}

/// Like `overlay::options::local_rect_with_pointer_policy`, preserving `(x, y)` on
/// `OverlayPlacement::Rect` while substituting `at.size` on axes fitted by `sizing`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn local_rect_for_pointer_with_policy(
    at: crate::overlay::Placement,
    placement: Option<OverlayPlacement>,
    area: (f32, f32),
    sizing: ContentSizing,
    pointer: Option<(f32, f32)>,
    policy: crate::PointerEdgePolicy,
) -> [f32; 4] {
    local_rect_for_pointer_with_policy_and_insets(at, placement, area, sizing, pointer, policy, [0.0; 4])
}

/// Like [`local_rect_for_pointer_with_policy`], applying CSS-order `[top, right, bottom, left]`
/// `insets` to pointer-anchored clamping and flipping.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn local_rect_for_pointer_with_policy_and_insets(
    at: crate::overlay::Placement,
    placement: Option<OverlayPlacement>,
    area: (f32, f32),
    sizing: ContentSizing,
    pointer: Option<(f32, f32)>,
    policy: crate::PointerEdgePolicy,
    insets: [f32; 4],
) -> [f32; 4] {
    if let Some(OverlayPlacement::Rect { x, y, width, height }) = placement {
        let w = sanitize_dim(if sizing.fits_width() { at.size.0 } else { width });
        let h = sanitize_dim(if sizing.fits_height() { at.size.1 } else { height });
        return [sanitize_coord(x), sanitize_coord(y), w, h];
    }
    crate::overlay::options::local_rect_with_pointer_policy_and_insets(at, placement, area, pointer, policy, insets)
}

/// Like `overlay::options::local_rect_with_pointer`, preserving `(x, y)` on
/// `OverlayPlacement::Rect` while substituting `at.size` on axes fitted by `sizing`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn local_rect_for_pointer(
    at: crate::overlay::Placement,
    placement: Option<OverlayPlacement>,
    area: (f32, f32),
    sizing: ContentSizing,
    pointer: Option<(f32, f32)>,
) -> [f32; 4] {
    local_rect_for_pointer_with_policy(at, placement, area, sizing, pointer, crate::PointerEdgePolicy::Clamp)
}

/// Like `overlay::options::local_rect`, preserving `(x, y)` on `OverlayPlacement::Rect` while
/// substituting `at.size` on axes fitted by `sizing`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn local_rect_for(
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandResize {
    #[default]
    Ready,
    PendingConfigure { target: (u32, u32) },
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandResizeEvent {
    RequestResize((u32, u32)),
    Configured((u32, u32)),
    Reset,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandResizeEffect {
    CommitAndHold((u32, u32)),
    ApplyConfigured((u32, u32)),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
impl WaylandResize {
    #[doc(hidden)] pub fn step(&mut self, event: WaylandResizeEvent) -> Effects<WaylandResizeEffect> {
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
    #[doc(hidden)] pub const fn is_pending(self) -> bool {
        matches!(self, Self::PendingConfigure { .. })
    }
}

/// Outcome of handling a content-driven resize on a Wayland layer-shell overlay.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandContentResize {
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct WaylandConfiguredSize {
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn plan_wayland_content_resize(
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
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn apply_wayland_configure(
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

/// Masks compositor `configure` axes superseded by an unflushed client-requested staged size
/// (nonzero `geom.size` while not awaiting a `request_size_configure` `Fit*` roundtrip) to `0`
/// so [`apply_wayland_configure_with_scale`] preserves `current_size` on those axes while still
/// adopting compositor-controlled `0` stretched axes and pending `Fit*` responses.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
))]
#[doc(hidden)] pub const fn filter_stale_configure_size(
    configured: (u32, u32),
    staged_size: Option<(u32, u32)>,
    pending_fit_resize: bool,
) -> (u32, u32) {
    if pending_fit_resize {
        return configured;
    }
    match staged_size {
        Some((sw, sh)) => (
            if sw != 0 { 0 } else { configured.0 },
            if sh != 0 { 0 } else { configured.1 },
        ),
        None => configured,
    }
}

/// Like [`apply_wayland_configure`], computing expected swapchain dimensions from an exact
/// Wayland [`SurfaceScale`] so fractional 120ths match `wp_viewport` buffers without `f32` drift.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
))]
#[doc(hidden)] pub fn apply_wayland_configure_with_scale(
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

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))))]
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub fn target_area_px_with_policy(
    placement: Option<OverlayPlacement>,
    policy: crate::PointerEdgePolicy,
    display_size: (u32, u32),
    work_area_size: Option<(u32, u32)>,
) -> (u32, u32) {
    match placement {
        Some(OverlayPlacement::FullScreen | OverlayPlacement::Rect { .. }) => display_size,
        Some(OverlayPlacement::AtPointer { .. } | OverlayPlacement::FollowPointer { .. })
            if policy == crate::PointerEdgePolicy::AllowOverflow =>
        {
            display_size
        }
        Some(
            OverlayPlacement::Edge { .. }
            | OverlayPlacement::AtPointer { .. }
            | OverlayPlacement::FollowPointer { .. },
        ) | None => work_area_size.unwrap_or(display_size),
    }
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn target_area_px(
    placement: Option<OverlayPlacement>,
    display_size: (u32, u32),
    work_area_size: Option<(u32, u32)>,
) -> (u32, u32) {
    target_area_px_with_policy(placement, crate::PointerEdgePolicy::Clamp, display_size, work_area_size)
}
