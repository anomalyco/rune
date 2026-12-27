//! Pure system-material draw PODs and fallback/clamping helpers shared between `rune-el` and
//! `rune`.

#![forbid(unsafe_code)]

use rune_core::Color;
use rune_motion::NodeId;

use crate::system_material::{MAX_NATIVE_MATERIALS_CAP, MaterialParams, SystemMaterial};

/// Minimum effective element opacity required to remain in a Wayland compositor blur region.
/// Wayland blur protocols (`ext_background_effect_v1`, `org_kde_kwin_blur`) have no opacity
/// parameter, so dropping an element below 0.10 prevents a full-strength blur ghost during
/// exit fades.
pub const WAYLAND_BLUR_MIN_OPACITY: f32 = 0.10;

/// Per-frame physical-pixel geometry and ancestor clip for one `El::system_material` element
/// participating in Wayland compositor blur (`platform::wayland::backdrop`).
#[derive(Clone, Debug, PartialEq)]
pub struct WaylandMaterialBlur {
    pub rect: [f32; 4],
    pub radius: f32,
    pub clip: [f32; 4],
    pub opacity: f32,
    /// Circular holes (`El::cutout_circle` / `El::cutout_circles`) in window physical pixels as
    /// `[cx, cy, outer_radius]`, subtracted conservatively from the Wayland blur region.
    pub cutouts: Vec<[f32; 3]>,
}

/// Clamp a configured per-window native material cap to the internal ceiling.
pub fn clamp_max_native_materials(max: usize) -> usize {
    max.min(MAX_NATIVE_MATERIALS_CAP)
}

/// One-time stderr notice when visible `El::system_material` elements exceed the per-window cap.
pub fn fallback_notice(fallen: usize, total: usize, limit: usize) -> String {
    let first = limit + 1;
    if fallen == 1 {
        format!(
            "rune: native system material {first} of {total} exceeded limit {limit} and fell back to its fill (raise with App::max_native_materials)"
        )
    } else {
        format!(
            "rune: {fallen} of {total} native system materials ({first}..={total}) exceeded limit {limit} and fell back to their fill (raise with App::max_native_materials)"
        )
    }
}

/// One visible `El::system_material` element as built this frame, in paint order and in the
/// window's physical pixels (divide by the window scale for points).
///
/// On macOS Rune hosts a native material view for each of these. Elsewhere Rune draws the
/// element's fallback fill and nothing more, but the rects are still collected, so an app can
/// drive its own backdrop (a companion window or composition visual) under them with
/// `OverlaySpec::on_materials` or `Runtime::system_materials`. Only elements within the window's
/// native material limit (`App::max_native_materials`) are listed. Read-only: Rune builds these,
/// apps don't.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct MaterialDraw {
    /// The element's identity, stable across frames while it stays mounted.
    pub id: NodeId,
    /// The element's [`SystemMaterial`].
    pub material: SystemMaterial,
    /// x, y, width, height from the window's top left, in physical pixels. The element's whole
    /// rect: clipping by a scroll view or a clipping ancestor is not applied, so a backdrop
    /// that must stop at a clip edge has to clip itself.
    pub rect: [f32; 4],
    /// Corner radius in physical pixels (the largest corner), already clamped to half the
    /// shorter side.
    pub radius: f32,
    /// Continuous corners (`El::continuous_corners`).
    pub continuous: bool,
    /// The element's effective opacity, ancestors included.
    pub opacity: f32,
    /// Per-element appearance overrides set by `El::system_material_with`.
    #[doc(hidden)]
    pub params: MaterialParams,
}

impl MaterialDraw {
    /// Internal constructor used by `rune` so `MaterialDraw` can stay `#[non_exhaustive]` across
    /// the `rune-el` / `rune` crate boundary.
    #[doc(hidden)]
    #[inline]
    pub const fn new(
        id: NodeId,
        material: SystemMaterial,
        rect: [f32; 4],
        radius: f32,
        continuous: bool,
        opacity: f32,
        params: MaterialParams,
    ) -> Self {
        Self {
            id,
            material,
            rect,
            radius,
            continuous,
            opacity,
            params,
        }
    }

    /// The element's frame (x, y, width, height from the window's top left) and corner radius
    /// in window points, given the window scale (`MaterialFrame::scale`).
    pub fn points(&self, scale: f32) -> ([f64; 4], f64) {
        let s = f64::from(scale.max(1e-3));
        (
            self.rect.map(|v| f64::from(v) / s),
            f64::from(self.radius) / s,
        )
    }

    /// Per-element appearance overrides set by `El::system_material_with`, or
    /// [`MaterialParams::new`] when built with `El::system_material`.
    pub const fn params(&self) -> MaterialParams {
        self.params
    }
}

/// One corner radius for a rect: native materials take a single radius, so this uses the
/// largest corner, clamped to half the shorter side as Rune's own rounded rects are.
pub fn clamp_radius(radii: [f32; 4], width: f32, height: f32) -> f32 {
    radii
        .into_iter()
        .fold(0.0f32, f32::max)
        .min(width.min(height) * 0.5)
        .max(0.0)
}

/// What a material element paints in Rune's own surface when no native view backs it: its
/// fill, or a neutral tint close to the material's average look when it has none.
pub fn fallback_fill(fill: Color, dark: bool) -> Color {
    if fill.a > 0.0 {
        return fill;
    }
    if dark {
        Color {
            r: 0.16,
            g: 0.16,
            b: 0.17,
            a: 0.94,
        }
    } else {
        Color {
            r: 0.96,
            g: 0.96,
            b: 0.97,
            a: 0.94,
        }
    }
}
