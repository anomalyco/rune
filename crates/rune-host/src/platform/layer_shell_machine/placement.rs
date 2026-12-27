//! Pure `zwlr_layer_surface_v1` placement geometry (size, anchors, margins, exclusive zone, and
//! output-local origin), kept cross-platform so clamping and edge placement run unit tests on
//! every host without a Wayland compositor.

use crate::el::Align;
use crate::overlay::wayland_layer::WaylandLayerConfig;
use crate::overlay::{Placement, ScreenEdge};
use crate::OverlayPlacement;

/// Edges passed to `zwlr_layer_surface_v1.set_anchor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct LayerAnchor {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl LayerAnchor {
    #[doc(hidden)] pub const NONE: Self = Self { top: false, bottom: false, left: false, right: false };
    #[doc(hidden)] pub const ALL: Self = Self { top: true, bottom: true, left: true, right: true };
    #[doc(hidden)] pub const TOP_LEFT: Self = Self { top: true, bottom: false, left: true, right: false };
}

/// Resolved `zwlr_layer_surface_v1` configure inputs and derived output-local origin.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct LayerGeometry {
    /// Requested logical size `(width, height)` passed to `set_size` (`0` on any axis anchored to
    /// both opposite edges so the compositor sizes it; always `>= 1` on non-stretched axes to
    /// avoid the fatal `invalid_size` protocol error).
    pub size: (u32, u32),
    /// Anchor edges passed to `set_anchor`.
    pub anchor: LayerAnchor,
    /// Margins `(top, right, bottom, left)` passed to `set_margin`.
    pub margins: (i32, i32, i32, i32),
    /// Value passed to `set_exclusive_zone`.
    pub exclusive_zone: i32,
    /// Surface top-left origin in output-local logical points, when derivable, so pointer input on
    /// this layer surface converts cleanly back to output-local logical coordinates.
    pub origin: Option<(f32, f32)>,
}

/// Whether changing `zwlr_layer_shell_v1::Layer` on a live surface can update in place via
/// `zwlr_layer_surface_v1.set_layer` (added in v2) rather than recreating the surface.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub const fn supports_live_layer_change(layer_surface_version: u32) -> bool {
    layer_surface_version >= 2
}

#[doc(hidden)] pub fn round_margin(value: f32) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32
}

fn non_zero_dim(value: f32) -> u32 {
    if value.is_finite() { value.ceil().max(1.0) as u32 } else { 1 }
}

/// Computes `zwlr_layer_surface_v1` geometry with default layer config (`Overlay`,
/// `ExclusiveZone::Auto`, `span_edge: false`).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn compute(
    at: Placement,
    placement: Option<OverlayPlacement>,
    output_area: Option<(f32, f32)>,
    pointer_anchor: Option<(f32, f32)>,
) -> LayerGeometry {
    compute_with(at, placement, WaylandLayerConfig::default(), output_area, pointer_anchor)
}

/// Computes `zwlr_layer_surface_v1` size, anchors, margins, exclusive zone, and output-local
/// origin for `at`, `placement`, and `layer`.
///
/// For `OverlayPlacement::AtPointer { offset }`:
/// - When `pointer_anchor` is `Some((px, py))` with finite coordinates, anchors `Top | Left` and
///   clamps margins inside `output_area` (using `at.size`), or clamps to non-negative margins
///   when `output_area` is unavailable.
/// - When `pointer_anchor` is `None` (or non-finite), uses empty anchors and zero margins so the
///   compositor centers the overlay on the output.
///
/// For edge placements (`OverlayPlacement::Edge` or `None`) with `layer.span_edge == true`:
/// - `Top` / `Bottom` anchor to `Left | Right` with `(left, right)` from `layer.span_insets` (or
///   `(inset, inset)` when unset) and `set_size(0, h)`.
/// - `Left` / `Right` anchor to `Top | Bottom` with `(top, bottom)` from `layer.span_insets` (or
///   `(inset, inset)` when unset) and `set_size(w, 0)`.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[inline]
fn place_unbounded_axis(
    p: f32,
    d: f32,
    dim: f32,
    start_inset: f32,
    end_inset: f32,
    policy: crate::PointerEdgePolicy,
) -> f32 {
    let s = start_inset.max(0.0).min(dim);
    let e = end_inset.max(0.0).min(dim - s);
    let lo = -s;
    let primary = p + d;
    match policy {
        crate::PointerEdgePolicy::Clamp => primary.max(lo),
        crate::PointerEdgePolicy::Flip => {
            if primary + s >= 0.0 {
                primary
            } else {
                let flipped = p - d - dim + e - s;
                if flipped + s >= 0.0 { flipped } else { primary.max(lo) }
            }
        }
        crate::PointerEdgePolicy::AllowOverflow => primary,
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn compute_with(
    at: Placement,
    placement: Option<OverlayPlacement>,
    layer: WaylandLayerConfig,
    output_area: Option<(f32, f32)>,
    pointer_anchor: Option<(f32, f32)>,
) -> LayerGeometry {
    compute_with_policy(
        at,
        placement,
        layer,
        output_area,
        pointer_anchor,
        crate::PointerEdgePolicy::Clamp,
    )
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn compute_with_policy(
    at: Placement,
    placement: Option<OverlayPlacement>,
    layer: WaylandLayerConfig,
    output_area: Option<(f32, f32)>,
    pointer_anchor: Option<(f32, f32)>,
    policy: crate::PointerEdgePolicy,
) -> LayerGeometry {
    compute_with_policy_and_insets(at, placement, layer, output_area, pointer_anchor, policy, [0.0; 4])
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn compute_with_policy_and_insets(
    at: Placement,
    placement: Option<OverlayPlacement>,
    layer: WaylandLayerConfig,
    output_area: Option<(f32, f32)>,
    pointer_anchor: Option<(f32, f32)>,
    policy: crate::PointerEdgePolicy,
    insets: [f32; 4],
) -> LayerGeometry {
    let exclusive_zone = layer.exclusive_zone.resolve(placement);
    match placement {
        Some(OverlayPlacement::FullScreen) => LayerGeometry {
            size: (0, 0),
            anchor: LayerAnchor::ALL,
            margins: (0, 0, 0, 0),
            exclusive_zone,
            origin: Some((0.0, 0.0)),
        },
        Some(OverlayPlacement::Rect { x, y, .. }) => {
            let left = round_margin(x);
            let top = round_margin(y);
            LayerGeometry {
                size: (non_zero_dim(at.size.0), non_zero_dim(at.size.1)),
                anchor: LayerAnchor::TOP_LEFT,
                margins: (top, 0, 0, left),
                exclusive_zone,
                origin: Some((left as f32, top as f32)),
            }
        }
        Some(OverlayPlacement::AtPointer { offset } | OverlayPlacement::FollowPointer { offset }) => {
            let w = if at.size.0.is_finite() { at.size.0.max(1.0) } else { 1.0 };
            let h = if at.size.1.is_finite() { at.size.1.max(1.0) } else { 1.0 };
            let size = (w.ceil() as u32, h.ceil() as u32);
            match pointer_anchor {
                Some((px, py)) if px.is_finite() && py.is_finite() => {
                    let (lx, ly) = match output_area {
                        Some(area) => crate::overlay::options::place_at_pointer_with_insets((w, h), offset, Some((px, py)), area, policy, insets),
                        None => {
                            let dx = if offset.0.is_finite() { offset.0 } else { 0.0 };
                            let dy = if offset.1.is_finite() { offset.1 } else { 0.0 };
                            let [top, right, bottom, left] = crate::overlay::options::sanitize_pointer_insets(insets);
                            (
                                place_unbounded_axis(px, dx, w, left, right, policy),
                                place_unbounded_axis(py, dy, h, top, bottom, policy),
                            )
                        }
                    };
                    let left = round_margin(lx);
                    let top = round_margin(ly);
                    LayerGeometry {
                        size,
                        anchor: LayerAnchor::TOP_LEFT,
                        margins: (top, 0, 0, left),
                        exclusive_zone,
                        origin: Some((left as f32, top as f32)),
                    }
                }
                _ => {
                    let origin = output_area.map(|(aw, ah)| {
                        let aw = if aw.is_finite() && aw > 0.0 { aw } else { 0.0 };
                        let ah = if ah.is_finite() && ah > 0.0 { ah } else { 0.0 };
                        (((aw - w).max(0.0) / 2.0).round(), ((ah - h).max(0.0) / 2.0).round())
                    });
                    LayerGeometry {
                        size,
                        anchor: LayerAnchor::NONE,
                        margins: (0, 0, 0, 0),
                        exclusive_zone,
                        origin,
                    }
                }
            }
        }
        Some(OverlayPlacement::Edge { edge, margin, align, inset }) => {
            let eff = Placement { size: at.size, edge, margin, align, inset };
            edge_geometry(eff, layer.span_edge, layer.span_insets, output_area, exclusive_zone)
        }
        None => edge_geometry(at, layer.span_edge, layer.span_insets, output_area, exclusive_zone),
    }
}

fn edge_geometry(
    at: Placement,
    span_edge: bool,
    span_insets: Option<(f32, f32)>,
    output_area: Option<(f32, f32)>,
    exclusive_zone: i32,
) -> LayerGeometry {
    let (margin, inset) = (round_margin(at.margin), round_margin(at.inset));
    let (w, h) = (non_zero_dim(at.size.0), non_zero_dim(at.size.1));
    if span_edge {
        let (start_f, end_f) = crate::overlay::wayland_layer::resolve_span_insets(at.inset, span_insets);
        let (start, end) = (round_margin(start_f), round_margin(end_f));
        return match at.edge {
            ScreenEdge::Top => LayerGeometry {
                size: (0, h),
                anchor: LayerAnchor { top: true, bottom: false, left: true, right: true },
                margins: (margin, end, 0, start),
                exclusive_zone,
                origin: Some((start as f32, margin as f32)),
            },
            ScreenEdge::Bottom => LayerGeometry {
                size: (0, h),
                anchor: LayerAnchor { top: false, bottom: true, left: true, right: true },
                margins: (0, end, margin, start),
                exclusive_zone,
                origin: output_area.map(|(_, ah)| {
                    (start as f32, (ah - at.size.1.max(1.0) - margin as f32).round())
                }),
            },
            ScreenEdge::Left => LayerGeometry {
                size: (w, 0),
                anchor: LayerAnchor { top: true, bottom: true, left: true, right: false },
                margins: (start, 0, end, margin),
                exclusive_zone,
                origin: Some((margin as f32, start as f32)),
            },
            ScreenEdge::Right => LayerGeometry {
                size: (w, 0),
                anchor: LayerAnchor { top: true, bottom: true, left: false, right: true },
                margins: (start, margin, end, 0),
                exclusive_zone,
                origin: output_area.map(|(aw, _)| {
                    ((aw - at.size.0.max(1.0) - margin as f32).round(), start as f32)
                }),
            },
        };
    }
    let (anchor, margins, fallback_origin) = match at.edge {
        ScreenEdge::Top | ScreenEdge::Bottom => {
            let (top_anchor, bottom_anchor, top, bottom) = match at.edge {
                ScreenEdge::Top => (true, false, margin, 0),
                ScreenEdge::Bottom => (false, true, 0, margin),
                _ => unreachable!(),
            };
            let (left_anchor, right_anchor, left, right) = match at.align {
                Align::Start => (true, false, inset, 0),
                Align::Center => (false, false, 0, 0),
                Align::End => (false, true, 0, inset),
            };
            let fallback = (at.edge == ScreenEdge::Top && at.align == Align::Start)
                .then_some((inset as f32, margin as f32));
            (
                LayerAnchor { top: top_anchor, bottom: bottom_anchor, left: left_anchor, right: right_anchor },
                (top, right, bottom, left),
                fallback,
            )
        }
        ScreenEdge::Left | ScreenEdge::Right => {
            let (left_anchor, right_anchor, left, right) = match at.edge {
                ScreenEdge::Left => (true, false, margin, 0),
                ScreenEdge::Right => (false, true, 0, margin),
                _ => unreachable!(),
            };
            let (top_anchor, bottom_anchor, top, bottom) = match at.align {
                Align::Start => (true, false, inset, 0),
                Align::Center => (false, false, 0, 0),
                Align::End => (false, true, 0, inset),
            };
            let fallback = (at.edge == ScreenEdge::Left && at.align == Align::Start)
                .then_some((margin as f32, inset as f32));
            (
                LayerAnchor { top: top_anchor, bottom: bottom_anchor, left: left_anchor, right: right_anchor },
                (top, right, bottom, left),
                fallback,
            )
        }
    };
    let origin = match output_area {
        Some(area) => {
            let r = crate::overlay::options::local_rect(at, None, area);
            Some((r[0].round(), r[1].round()))
        }
        None => fallback_origin,
    };
    LayerGeometry { size: (w, h), anchor, margins, exclusive_zone, origin }
}

/// Overlay placement state needed to translate
/// [`OutsideHoleFrame::Overlay`](crate::OutsideHoleFrame::Overlay) holes into the outside-press
/// catcher's coordinate frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub struct OverlayFrameLayout {
    /// Anchor edges passed to `zwlr_layer_surface_v1.set_anchor`.
    pub anchor: LayerAnchor,
    /// Margins `(top, right, bottom, left)` passed to `zwlr_layer_surface_v1.set_margin`.
    pub margins: (i32, i32, i32, i32),
    /// Last requested logical size `(width, height)` passed to `set_size` (`0` when stretched).
    pub requested_size: (u32, u32),
    /// Last compositor-configured logical size per axis (`0` means use `requested_size`).
    pub configured_size: (u32, u32),
}

impl Default for OverlayFrameLayout {
    fn default() -> Self {
        Self {
            anchor: LayerAnchor::ALL,
            margins: (0, 0, 0, 0),
            requested_size: (0, 0),
            configured_size: (0, 0),
        }
    }
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
fn axis_origin(
    start_anchored: bool,
    end_anchored: bool,
    margin_start: i32,
    margin_end: i32,
    overlay_len: u32,
    catcher_len: u32,
) -> f64 {
    match (start_anchored, end_anchored) {
        // Anchored to start edge only, or stretched across both opposite edges: the surface starts
        // at `margin_start` per `zwlr_layer_shell_v1`. Using `margin_start` directly on stretched
        // axes also stays exact if the catcher's configure lands before the overlay's new size.
        (true, _) => f64::from(margin_start),
        (false, true) => f64::from(catcher_len) - f64::from(overlay_len) - f64::from(margin_end),
        (false, false) => (f64::from(catcher_len) - f64::from(overlay_len)) / 2.0,
    }
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl OverlayFrameLayout {
    /// Updates anchors, margins, and requested size from a `place` call. Any axis whose requested
    /// size changed drops its previous compositor-configured size until the next `configure` so
    /// hole translation reflects the new placed size immediately.
    #[doc(hidden)] pub fn record_place(&mut self, geom: LayerGeometry) {
        if geom.size.0 != self.requested_size.0 {
            self.configured_size.0 = 0;
        }
        if geom.size.1 != self.requested_size.1 {
            self.configured_size.1 = 0;
        }
        self.anchor = geom.anchor;
        self.margins = geom.margins;
        self.requested_size = geom.size;
    }

    /// Records the compositor's latest `zwlr_layer_surface_v1.configure` size (`0` on an axis
    /// means the client's requested size applies).
    #[doc(hidden)] pub fn record_configure(&mut self, width: u32, height: u32) {
        self.configured_size = (width, height);
    }

    /// Effective logical overlay size `(width, height)` in compositor points.
    #[inline]
    #[doc(hidden)] pub const fn effective_size(self) -> (u32, u32) {
        let w = if self.configured_size.0 > 0 { self.configured_size.0 } else { self.requested_size.0 };
        let h = if self.configured_size.1 > 0 { self.configured_size.1 } else { self.requested_size.1 };
        (w, h)
    }

    /// Computes the overlay's top-left origin inside a catcher surface of `catcher_size` when both
    /// surfaces share the same layout box (`exclusive_zone` `0` or `-1`).
    #[doc(hidden)] pub fn origin_in_catcher(self, catcher_size: (u32, u32)) -> (f64, f64) {
        let (ow, oh) = self.effective_size();
        let (top, right, bottom, left) = self.margins;
        (
            axis_origin(self.anchor.left, self.anchor.right, left, right, ow, catcher_size.0),
            axis_origin(self.anchor.top, self.anchor.bottom, top, bottom, oh, catcher_size.1),
        )
    }
}

/// Inputs for mapping `OutsideArea::holes` into a single catcher surface's local frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub struct CatcherHoleContext {
    pub frame: crate::OutsideHoleFrame,
    pub layout: OverlayFrameLayout,
    pub overlay_exclusive_zone: i32,
    pub overlay_output: Option<u32>,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl CatcherHoleContext {
    /// Returns `Some((ox, oy))` to add to each hole on `target_output`, or `None` when holes must
    /// be ignored (another output, unknown overlay output, or `OutsideHoleFrame::Overlay` under a
    /// positive `ExclusiveZone::Reserve(n)`).
    #[doc(hidden)] pub fn origin_for(self, target_output: u32, catcher_size: (u32, u32)) -> Option<(f64, f64)> {
        match self.overlay_output {
            Some(own) if own == target_output => match self.frame {
                crate::OutsideHoleFrame::Catcher => Some((0.0, 0.0)),
                crate::OutsideHoleFrame::Overlay if self.overlay_exclusive_zone > 0 => None,
                crate::OutsideHoleFrame::Overlay => Some(self.layout.origin_in_catcher(catcher_size)),
            },
            _ => None,
        }
    }
}

/// Returns `true` once when non-empty holes are supplied under `OutsideHoleFrame::Overlay` while a
/// positive `ExclusiveZone::Reserve(n)` (`overlay_exclusive_zone > 0`) is active, latching
/// `*warned = true` so debug builds log at most once per overlay surface.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(debug_assertions, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub fn take_reserve_holes_warning(
    warned: &mut bool,
    frame: crate::OutsideHoleFrame,
    overlay_exclusive_zone: i32,
    holes: &[[f32; 4]],
) -> bool {
    if !*warned
        && frame == crate::OutsideHoleFrame::Overlay
        && overlay_exclusive_zone > 0
        && !holes.is_empty()
    {
        *warned = true;
        true
    } else {
        false
    }
}
