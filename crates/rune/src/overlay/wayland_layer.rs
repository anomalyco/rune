//! Wayland `zwlr_layer_shell_v1` bar and dock configuration: layer choice, exclusive zone,
//! full-edge spanning, and per-axis compositor-sizing helpers.

use crate::overlay::options::ConfiguredOverlay;
#[cfg(not(target_arch = "wasm32"))]
use crate::overlay::Placement;
use crate::{OverlayPlacement, ScreenEdge};

/// Which `zwlr_layer_shell_v1` layer a Wayland layer-shell overlay sits on.
///
/// Pass to [`ConfiguredOverlay::wayland_layer`] (default [`Self::Overlay`]) or update live with
/// [`OverlayHandle::set_wayland_layer`](crate::OverlayHandle::set_wayland_layer). Ignored on
/// non-Wayland platforms and on Wayland compositors without `zwlr_layer_shell_v1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WaylandLayer {
    /// Below the desktop wallpaper (`zwlr_layer_shell_v1::Layer::Background`).
    Background,
    /// Above the wallpaper, below normal tiled and floating windows (`Layer::Bottom`).
    Bottom,
    /// Above normal windows, below fullscreen windows (`Layer::Top`): the usual layer for
    /// status bars, panels, and docks.
    Top,
    /// Above fullscreen windows (`Layer::Overlay`): Rune's default for HUDs and capsules.
    #[default]
    Overlay,
}

/// How a Wayland `zwlr_layer_shell_v1` overlay interacts with compositor exclusive zones
/// (`zwlr_layer_surface_v1.set_exclusive_zone`).
///
/// Pass to [`ConfiguredOverlay::exclusive_zone`] (default [`Self::Auto`]) or update live with
/// [`OverlayHandle::set_exclusive_zone`](crate::OverlayHandle::set_exclusive_zone). Ignored on
/// non-Wayland platforms and on Wayland compositors without `zwlr_layer_shell_v1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ExclusiveZone {
    /// Rune's default: `-1` (ignore other zones) for [`OverlayPlacement::FullScreen`], and `0`
    /// (reserve no space, stay clear of other zones) for every other placement.
    #[default]
    Auto,
    /// Reserve no space (`0`) and stay clear of other surfaces' exclusive zones (for example an
    /// auto-hiding bar, or overriding [`OverlayPlacement::FullScreen`]'s `-1`).
    None,
    /// Reserve `points` logical pixels along the anchored edge so tiled windows and other
    /// surfaces do not overlap this bar or dock. Clamped to `0..=i32::MAX`.
    Reserve(u32),
    /// Ignore other surfaces' exclusive zones (`-1`), placing the overlay at the true output
    /// edge even over panels that reserve space (for example a Dynamic Island, toast, or modal).
    Ignore,
}

impl ExclusiveZone {
    /// Converts a raw `zwlr_layer_surface_v1.set_exclusive_zone` integer into an
    /// [`ExclusiveZone`]: negative values map to [`Self::Ignore`], `0` maps to [`Self::None`],
    /// and positive values map to [`Self::Reserve`].
    #[inline]
    pub const fn from_raw(zone: i32) -> Self {
        if zone < 0 {
            Self::Ignore
        } else if zone == 0 {
            Self::None
        } else {
            Self::Reserve(zone as u32)
        }
    }

    /// Resolves this policy to the signed integer passed to
    /// `zwlr_layer_surface_v1.set_exclusive_zone`.
    #[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
    #[inline]
    pub(crate) const fn resolve(self, placement: Option<OverlayPlacement>) -> i32 {
        match self {
            Self::Auto => match placement {
                Some(OverlayPlacement::FullScreen) => -1,
                Some(
                    OverlayPlacement::Edge { .. }
                    | OverlayPlacement::Rect { .. }
                    | OverlayPlacement::AtPointer { .. },
                )
                | None => 0,
            },
            Self::None => 0,
            Self::Reserve(points) => {
                if points > i32::MAX as u32 {
                    i32::MAX
                } else {
                    points as i32
                }
            }
            Self::Ignore => -1,
        }
    }
}

impl From<i32> for ExclusiveZone {
    #[inline]
    fn from(zone: i32) -> Self {
        Self::from_raw(zone)
    }
}

/// Owned Wayland layer-shell bar/dock configuration stored on `ConfiguredOverlay`,
/// `OverlayCore`, and `LayerSurface`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WaylandLayerConfig {
    pub layer: WaylandLayer,
    pub exclusive_zone: ExclusiveZone,
    pub span_edge: bool,
}

/// Which logical axes the compositor sizes (via `set_size(0, h)`, `set_size(w, 0)`, or
/// `set_size(0, 0)`) instead of the client's spec size or content sizing.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompositorSizedAxes {
    pub width: bool,
    pub height: bool,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl CompositorSizedAxes {
    pub(crate) const NONE: Self = Self { width: false, height: false };
    pub(crate) const BOTH: Self = Self { width: true, height: true };
    pub(crate) const WIDTH: Self = Self { width: true, height: false };
    pub(crate) const HEIGHT: Self = Self { width: false, height: true };

    #[inline]
    pub(crate) const fn any(self) -> bool {
        self.width || self.height
    }

    /// Which axes are stretched across the output for `placement` and `span_edge`.
    #[inline]
    pub(crate) const fn for_placement(
        edge: ScreenEdge,
        placement: Option<OverlayPlacement>,
        span_edge: bool,
    ) -> Self {
        match placement {
            Some(OverlayPlacement::FullScreen) => Self::BOTH,
            Some(OverlayPlacement::Rect { .. } | OverlayPlacement::AtPointer { .. }) => Self::NONE,
            Some(OverlayPlacement::Edge { edge, .. }) if span_edge => match edge {
                ScreenEdge::Top | ScreenEdge::Bottom => Self::WIDTH,
                ScreenEdge::Left | ScreenEdge::Right => Self::HEIGHT,
            },
            None if span_edge => match edge {
                ScreenEdge::Top | ScreenEdge::Bottom => Self::WIDTH,
                ScreenEdge::Left | ScreenEdge::Right => Self::HEIGHT,
            },
            Some(OverlayPlacement::Edge { .. }) | None => Self::NONE,
        }
    }
}

/// Side inset in logical points for an edge placement (used as both perpendicular margins when
/// `span_edge` stretches an overlay along its edge).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn inset_for_placement(at: Placement, placement: Option<OverlayPlacement>) -> f32 {
    match placement {
        Some(OverlayPlacement::Edge { inset, .. }) => inset,
        None => at.inset,
        _ => 0.0,
    }
}

/// Computes the base logical size `(width, height)` before content measurement or layout:
/// compositor-stretched axes take `live_size` once configured (or the output's span
/// `area - 2 * inset` before the first configure) rather than the spec's `canvas_size`, so
/// wrapped text measures against the stretched width instead of a guessed spec width.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stretched_base_size(
    stretched: CompositorSizedAxes,
    canvas_size: (f32, f32),
    live_size: Option<(f32, f32)>,
    area: Option<(f32, f32)>,
    inset: f32,
) -> (f32, f32) {
    let inset = if inset.is_finite() { inset } else { 0.0 };
    let w = if stretched.width {
        if let Some((lw, _)) = live_size && lw.is_finite() && lw > 0.0 {
            lw.max(1.0)
        } else if let Some((aw, _)) = area {
            (aw - 2.0 * inset).max(1.0)
        } else {
            canvas_size.0.max(1.0)
        }
    } else {
        canvas_size.0.max(1.0)
    };
    let h = if stretched.height {
        if let Some((_, lh)) = live_size && lh.is_finite() && lh > 0.0 {
            lh.max(1.0)
        } else if let Some((_, ah)) = area {
            (ah - 2.0 * inset).max(1.0)
        } else {
            canvas_size.1.max(1.0)
        }
    } else {
        canvas_size.1.max(1.0)
    };
    (w, h)
}

impl<T: 'static> ConfiguredOverlay<T> {
    /// Selects the Wayland `zwlr_layer_shell_v1` layer for this overlay (default
    /// [`WaylandLayer::Overlay`]).
    ///
    /// Use [`WaylandLayer::Top`] for status bars, panels, and docks so they stay above normal
    /// windows and below fullscreen windows. Update live with
    /// [`OverlayHandle::set_wayland_layer`](crate::OverlayHandle::set_wayland_layer). Ignored on
    /// other platforms.
    ///
    /// ```no_run
    /// use rune::{ExclusiveZone, OverlayOptions, OverlaySpec, ScreenEdge, WaylandLayer, el};
    ///
    /// let _bar = OverlaySpec {
    ///     edge: ScreenEdge::Top,
    ///     ..OverlaySpec::new("status-bar", (0.0, 36.0), |_: &(), _| el())
    /// }
    /// .options(OverlayOptions::default())
    /// .wayland_layer(WaylandLayer::Top)
    /// .exclusive_zone(ExclusiveZone::Reserve(36))
    /// .span_edge(true);
    /// ```
    pub fn wayland_layer(mut self, layer: WaylandLayer) -> Self {
        self.wayland_layer.layer = layer;
        self
    }

    /// Sets how this Wayland layer-shell overlay interacts with compositor exclusive zones
    /// (default [`ExclusiveZone::Auto`]).
    ///
    /// Pass [`ExclusiveZone::Reserve`] for bars and docks that reserve space from tiled windows,
    /// [`ExclusiveZone::Ignore`] (`-1`) for edge or rect overlays that must sit over panels, or
    /// [`ExclusiveZone::None`] (`0`) for auto-hiding bars. Update live with
    /// [`OverlayHandle::set_exclusive_zone`](crate::OverlayHandle::set_exclusive_zone). Ignored on
    /// other platforms.
    pub fn exclusive_zone(mut self, zone: ExclusiveZone) -> Self {
        self.wayland_layer.exclusive_zone = zone;
        self
    }

    /// Stretches an edge-placed overlay across the full length of its anchored [`ScreenEdge`]
    /// (default `false`).
    ///
    /// On Wayland `zwlr_layer_shell_v1`, a `Top` or `Bottom` edge overlay anchors to
    /// `Left | Right` with `inset` as both side margins and requests width `0` in `set_size(0, h)`
    /// so the compositor assigns the output's width; a `Left` or `Right` edge overlay anchors to
    /// `Top | Bottom` with `inset` as top and bottom margins and requests height `0` in
    /// `set_size(w, 0)`. When combined with [`ContentSizing`](crate::ContentSizing), only the
    /// non-stretched axis fits content; the stretched axis stays compositor-sized. Update live
    /// with [`OverlayHandle::set_span_edge`](crate::OverlayHandle::set_span_edge).
    pub fn span_edge(mut self, span: bool) -> Self {
        self.wayland_layer.span_edge = span;
        self
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl super::OverlayCore {
    /// Which axes are currently sized by the compositor (`FullScreen` or `span_edge`).
    pub(super) fn compositor_sized_axes(&self) -> CompositorSizedAxes {
        CompositorSizedAxes::for_placement(self.at.edge, self.options.placement, self.wayland_layer.span_edge)
    }

    /// Active content-sizing mode with compositor-stretched axes stripped out.
    pub(super) fn effective_sizing_mode(&self) -> crate::ContentSizing {
        self.sizing.mode.without_compositor_axes(self.compositor_sized_axes())
    }

    /// Active `SizingConfig` with compositor-stretched axes stripped from `mode`.
    pub(super) fn effective_sizing_config(&self) -> super::sizing::SizingConfig {
        super::sizing::SizingConfig { mode: self.effective_sizing_mode(), ..self.sizing }
    }

    /// Whether any axis is fitted to content after stripping compositor-sized axes.
    pub(super) fn sizing_active(&self) -> bool {
        self.effective_sizing_mode().fits_any()
    }

    /// Keeps `rt.host.content_sizing` and `rt.host.content_limits` in step with
    /// `effective_sizing_mode()`, turning fitting off in the runtime when an anchor/span change
    /// leaves no client-sized axis to fit. Returns `true` if `content_sizing` changed.
    pub(super) fn sync_runtime_sizing(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let effective = self.effective_sizing_config();
        let changed = rt.host.content_sizing != effective.mode;
        rt.host.content_sizing = effective.mode;
        if effective.mode.is_fixed() {
            rt.host.content_limits = (None, None);
            rt.host.overlay_fit = None;
        } else {
            let scale = self.live_scale().unwrap_or_else(|| rt.window_scale());
            rt.host.content_limits =
                super::sizing::layout_limits(effective, self.last_work_area, scale, self.max_phys_dim());
        }
        if changed { rt.invalidate(); }
        changed
    }

    /// Updates `canvas_size` on non-stretched axes only, preserving the client's requested size
    /// on compositor-stretched axes if spanning is later turned off.
    pub(super) fn record_client_size(&mut self, size: (f32, f32)) {
        let stretched = self.compositor_sized_axes();
        if !stretched.width { self.canvas_size.0 = size.0; }
        if !stretched.height { self.canvas_size.1 = size.1; }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "wayland_layer_tests.rs"]
mod tests;
