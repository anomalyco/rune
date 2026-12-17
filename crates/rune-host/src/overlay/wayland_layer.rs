//! Wayland `zwlr_layer_shell_v1` bar and dock configuration: layer choice, exclusive zone,
//! full-edge spanning, and per-axis compositor-sizing helpers.

use crate::overlay::OverlaySpec;
#[cfg(not(target_arch = "wasm32"))]
use crate::overlay::Placement;
use crate::{OverlayPlacement, ScreenEdge};

/// Which `zwlr_layer_shell_v1` layer a Wayland layer-shell overlay sits on.
///
/// Pass to [`OverlaySpec::wayland_layer`] (default [`Self::Overlay`]) or update live with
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
/// Pass to [`OverlaySpec::exclusive_zone`] (default [`Self::Auto`]) or update live with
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
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn resolve(self, placement: Option<OverlayPlacement>) -> i32 {
        match self {
            Self::Auto => match placement {
                Some(OverlayPlacement::FullScreen) => -1,
                Some(
                    OverlayPlacement::Edge { .. }
                    | OverlayPlacement::Rect { .. }
                    | OverlayPlacement::AtPointer { .. }
                    | OverlayPlacement::FollowPointer { .. },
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

/// Normalizes a `(start, end)` pair of signed logical-point insets for `span_edge(true)`:
/// returns `None` if either component is non-finite (`NaN`, `±inf`), and canonicalizes `-0.0` to
/// `0.0` while preserving signed finite values (including negative insets such as `-42.0`).
#[inline]
#[doc(hidden)] pub fn sanitize_span_insets(start: f32, end: f32) -> Option<(f32, f32)> {
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    let norm = |v: f32| if v == 0.0 { 0.0 } else { v };
    Some((norm(start), norm(end)))
}

/// Resolves `(start, end)` perpendicular insets in logical points for a spanned edge overlay.
/// Returns the sanitized `span_insets` override when present and finite; otherwise falls back to
/// `(fallback_inset, fallback_inset)` (or `(0.0, 0.0)` if `fallback_inset` is non-finite).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn resolve_span_insets(
    fallback_inset: f32,
    span_insets: Option<(f32, f32)>,
) -> (f32, f32) {
    match span_insets.and_then(|(s, e)| sanitize_span_insets(s, e)) {
        Some(pair) => pair,
        None => {
            let inset = if fallback_inset.is_finite() { fallback_inset } else { 0.0 };
            (inset, inset)
        }
    }
}

/// What changed when applying one event-loop turn's Wayland layer-shell handle requests.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WaylandLayerDelta {
    pub changed: bool,
    pub span_changed: bool,
    pub insets_changed: bool,
}

/// Owned Wayland layer-shell bar/dock configuration stored on `OverlaySpec`,
/// `OverlayCore`, and `LayerSurface`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct WaylandLayerConfig {
    pub layer: WaylandLayer,
    pub exclusive_zone: ExclusiveZone,
    pub span_edge: bool,
    pub span_insets: Option<(f32, f32)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WaylandLayerConfig {
    /// Applies one turn's queued layer-shell updates in place and reports which fields changed.
    /// Non-finite `span_insets` components are ignored without clearing the existing value.
    #[doc(hidden)] pub fn apply_requests(
        &mut self,
        layer: Option<WaylandLayer>,
        exclusive_zone: Option<ExclusiveZone>,
        span_edge: Option<bool>,
        span_insets: Option<Option<(f32, f32)>>,
    ) -> WaylandLayerDelta {
        let mut delta = WaylandLayerDelta::default();
        if let Some(layer) = layer && layer != self.layer {
            self.layer = layer;
            delta.changed = true;
        }
        if let Some(zone) = exclusive_zone && zone != self.exclusive_zone {
            self.exclusive_zone = zone;
            delta.changed = true;
        }
        if let Some(span) = span_edge && span != self.span_edge {
            self.span_edge = span;
            delta.changed = true;
            delta.span_changed = true;
        }
        if let Some(insets) = span_insets {
            let next = match insets {
                Some((start, end)) => sanitize_span_insets(start, end).map(Some),
                None => Some(None),
            };
            if let Some(next_insets) = next && next_insets != self.span_insets {
                self.span_insets = next_insets;
                delta.changed = true;
                delta.insets_changed = true;
            }
        }
        delta
    }
}

/// Which logical axes the compositor sizes (via `set_size(0, h)`, `set_size(w, 0)`, or
/// `set_size(0, 0)`) instead of the client's spec size or content sizing.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct CompositorSizedAxes {
    pub width: bool,
    pub height: bool,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl CompositorSizedAxes {
    #[doc(hidden)] pub const NONE: Self = Self { width: false, height: false };
    #[doc(hidden)] pub const BOTH: Self = Self { width: true, height: true };
    #[doc(hidden)] pub const WIDTH: Self = Self { width: true, height: false };
    #[doc(hidden)] pub const HEIGHT: Self = Self { width: false, height: true };

    #[inline]
    #[doc(hidden)] pub const fn any(self) -> bool {
        self.width || self.height
    }

    /// Which axes are stretched across the output for `placement` and `span_edge`.
    #[inline]
    #[doc(hidden)] pub const fn for_placement(
        edge: ScreenEdge,
        placement: Option<OverlayPlacement>,
        span_edge: bool,
    ) -> Self {
        match placement {
            Some(OverlayPlacement::FullScreen) => Self::BOTH,
            Some(
                OverlayPlacement::Rect { .. }
                | OverlayPlacement::AtPointer { .. }
                | OverlayPlacement::FollowPointer { .. },
            ) => Self::NONE,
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

/// Perpendicular `(start, end)` insets in logical points for a stretched placement: edge
/// placements use `span_insets` when set and finite, otherwise `(inset, inset)`; non-edge
/// placements (such as `FullScreen`) always yield `(0.0, 0.0)`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn span_insets_for_placement(
    at: Placement,
    placement: Option<OverlayPlacement>,
    span_insets: Option<(f32, f32)>,
) -> (f32, f32) {
    match placement {
        Some(OverlayPlacement::Edge { inset, .. }) => resolve_span_insets(inset, span_insets),
        None => resolve_span_insets(at.inset, span_insets),
        _ => (0.0, 0.0),
    }
}

/// Computes the base logical size `(width, height)` before content measurement or layout:
/// compositor-stretched axes take `live_size` once configured (or the output's span minus
/// `(insets.0 + insets.1).max(0.0)` before the first configure, clamped so negative insets never
/// inflate the pre-configure estimate past the output span) rather than the spec's `canvas_size`,
/// so wrapped text measures against the stretched width instead of a guessed spec width.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn stretched_base_size(
    stretched: CompositorSizedAxes,
    canvas_size: (f32, f32),
    live_size: Option<(f32, f32)>,
    area: Option<(f32, f32)>,
    insets: (f32, f32),
) -> (f32, f32) {
    let start = if insets.0.is_finite() { f64::from(insets.0) } else { 0.0 };
    let end = if insets.1.is_finite() { f64::from(insets.1) } else { 0.0 };
    let inset_sum = (start + end).max(0.0);
    let span_axis = |axis_len: f32, fallback: f32| {
        if !axis_len.is_finite() {
            return if fallback.is_finite() { fallback.max(1.0) } else { 1.0 };
        }
        let max_len = axis_len.max(1.0);
        ((f64::from(axis_len) - inset_sum).max(1.0) as f32).min(max_len)
    };
    let w = if stretched.width {
        if let Some((lw, _)) = live_size && lw.is_finite() && lw > 0.0 {
            lw.max(1.0)
        } else if let Some((aw, _)) = area {
            span_axis(aw, canvas_size.0)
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
            span_axis(ah, canvas_size.1)
        } else {
            canvas_size.1.max(1.0)
        }
    } else {
        canvas_size.1.max(1.0)
    };
    (w, h)
}

impl<T: 'static> OverlaySpec<T> {
    /// Selects the Wayland `zwlr_layer_shell_v1` layer for this overlay (default
    /// [`WaylandLayer::Overlay`]).
    ///
    /// Use [`WaylandLayer::Top`] for status bars, panels, and docks so they stay above normal
    /// windows and below fullscreen windows. Update live with
    /// [`OverlayHandle::set_wayland_layer`](crate::OverlayHandle::set_wayland_layer). Ignored on
    /// other platforms.
    ///
    /// ```no_run
    /// use rune::{ExclusiveZone, OverlaySpec, ScreenEdge, WaylandLayer, el};
    ///
    /// let _bar = OverlaySpec::new("status-bar", (0.0, 36.0), |_: &(), _| el())
    ///     .edge(ScreenEdge::Top)
    ///     .wayland_layer(WaylandLayer::Top)
    ///     .exclusive_zone(ExclusiveZone::Reserve(36))
    ///     .span_edge(true);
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

    /// Overrides the perpendicular `(start, end)` margins (signed logical points) used when
    /// [`span_edge(true)`](Self::span_edge) stretches an edge-placed overlay across its anchored
    /// [`ScreenEdge`].
    ///
    /// When unset (the default), both ends equal the edge placement's scalar `inset`. When set and
    /// `span_edge` is `true`, `Top` and `Bottom` edges map `start` to `left` and `end` to `right`,
    /// while `Left` and `Right` edges map `start` to `top` and `end` to `bottom`. Signed negative
    /// values (such as `(-42.0, 0.0)`) are preserved and rounded to `i32` for
    /// `zwlr_layer_surface_v1.set_margin`. Calls where either value is non-finite (`NaN` or `±inf`)
    /// are ignored. Update or clear live with
    /// [`OverlayHandle::set_span_insets`](crate::OverlayHandle::set_span_insets). Ignored on
    /// non-Wayland platforms and when `span_edge` is `false`.
    pub fn span_insets(mut self, start: f32, end: f32) -> Self {
        if let Some(pair) = sanitize_span_insets(start, end) {
            self.wayland_layer.span_insets = Some(pair);
        }
        self
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl super::OverlayCore {
    /// Which axes are currently sized by the compositor (`FullScreen` or `span_edge`).
    #[doc(hidden)] pub fn compositor_sized_axes(&self) -> CompositorSizedAxes {
        CompositorSizedAxes::for_placement(self.at.edge, self.options.placement, self.wayland_layer.span_edge)
    }

    /// Active content-sizing mode with compositor-stretched axes stripped out.
    #[doc(hidden)] pub fn effective_sizing_mode(&self) -> crate::ContentSizing {
        let stretched = self.compositor_sized_axes();
        self.sizing.mode.without_stretched_axes(stretched.width, stretched.height)
    }

    /// Active `SizingConfig` with compositor-stretched axes stripped from `mode`.
    #[doc(hidden)] pub fn effective_sizing_config(&self) -> super::sizing::SizingConfig {
        super::sizing::SizingConfig { mode: self.effective_sizing_mode(), ..self.sizing }
    }

    /// Whether any axis is fitted to content after stripping compositor-sized axes.
    #[doc(hidden)] pub fn sizing_active(&self) -> bool {
        self.effective_sizing_mode().fits_any()
    }

    /// Keeps `rt.host.content_sizing` and `rt.host.content_limits` in step with
    /// `effective_sizing_mode()`, turning fitting off in the runtime when an anchor/span change
    /// leaves no client-sized axis to fit. Returns `true` if `content_sizing` changed.
    #[doc(hidden)] pub fn sync_runtime_sizing(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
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
    #[doc(hidden)] pub fn record_client_size(&mut self, size: (f32, f32)) {
        let stretched = self.compositor_sized_axes();
        if !stretched.width { self.canvas_size.0 = size.0; }
        if !stretched.height { self.canvas_size.1 = size.1; }
    }
}
