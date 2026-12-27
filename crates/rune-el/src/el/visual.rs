//! `Visual`: hot inline paint fields on `El` and `Node`, with rarely set extras behind `Cold`.
use std::ops::Deref;
use std::rc::Rc;

use crate::color::Color;
#[doc(hidden)] pub use crate::el::visuals::shape_builder::{PassiveShapeMode, ShapeBuilder, shape_has_unquantized_op, shape_has_unshiftable_ops};
pub use crate::el::visuals::slot::{VisualBox, VisualColdSlot};
use crate::shape::Shape;

mod cold;
pub use cold::{VisualCold, VisualRare};
#[doc(hidden)] pub use cold::VisualRareExtra;

/// Default element-local perspective distance in logical points when `El::perspective` is
/// unset, non-positive, or non-finite.
#[doc(hidden)] pub const DEFAULT_PERSPECTIVE_PT: f32 = 1000.0;

/// Cold 2D affine subtree transform storage (`El::scale_xy`, `El::skew_xy`,
/// `El::transform_matrix`). Composes in CSS order about `El::origin`:
/// `translate * rotate * skew_xy * scale_xy * matrix`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct SubtreeTransform {
    /// Per-axis scale `[sx, sy]` about `origin`; negative values mirror/flip (default `[1.0, 1.0]`).
    #[doc(hidden)] pub scale_xy: [f32; 2],
    /// Skew tangents `[tan(ax), tan(ay)]` matching CSS `skew(ax, ay)` (default `[0.0, 0.0]`).
    #[doc(hidden)] pub skew_xy: [f32; 2],
    /// General 2×3 column-major CSS `matrix(a, b, c, d, tx, ty)` in logical points about `origin`.
    #[doc(hidden)] pub matrix: Option<[f32; 6]>,
}

impl SubtreeTransform {
    #[doc(hidden)] pub const IDENTITY: Self = Self {
        scale_xy: [1.0, 1.0],
        skew_xy: [0.0, 0.0],
        matrix: None,
    };

    #[inline]
    #[doc(hidden)] pub fn is_identity(&self) -> bool {
        self.scale_xy == [1.0, 1.0] && self.skew_xy == [0.0, 0.0] && self.matrix.is_none()
    }

    /// Returns `Some(k)` when this transform reduces to a strictly positive uniform scale `k`,
    /// which stays on the crisp vector/text `El::scale` path without allocating an isolated layer.
    #[inline]
    #[doc(hidden)] pub fn uniform_positive_scale(&self) -> Option<f32> {
        let [sx, sy] = self.scale_xy;
        (self.matrix.is_none() && self.skew_xy == [0.0, 0.0] && sx > 0.0 && sx == sy).then_some(sx)
    }

    #[inline]
    #[doc(hidden)] pub fn needs_layer(&self) -> bool {
        !self.is_identity() && self.uniform_positive_scale().is_none()
    }

    /// True when the local 2×2 linear part is definitely singular or zero-scale.
    #[inline]
    #[doc(hidden)] pub fn is_singular(&self) -> bool {
        let [sx, sy] = self.scale_xy;
        if sx == 0.0 || sy == 0.0 {
            return true;
        }
        let [kx, ky] = self.skew_xy;
        if (1.0 - f64::from(kx) * f64::from(ky)).abs() <= 1e-12 {
            return true;
        }
        if let Some([a, b, c, d, _, _]) = self.matrix {
            return crate::render::invert_affine_2x3([a, c, b, d, 0.0, 0.0]).is_none();
        }
        false
    }
}

/// Cold 3D subtree transform storage (`El::rotate_3d`, `El::transform_4x4`).
/// Composes inside `perspective * rotate_z * rotate_y * rotate_x * rotate_3d * matrix4x4 * affine`
/// about `El::origin`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Transform3d {
    /// Unit axis `[ux, uy, uz]` and angle `radians` for `El::rotate_3d`.
    #[doc(hidden)] pub rotate_3d: Option<[f32; 4]>,
    /// Column-major 4×4 matrix (`El::transform_4x4`, CSS `matrix3d` order, translation in points).
    #[doc(hidden)] pub matrix_4x4: Option<[f32; 16]>,
}

impl Transform3d {
    #[doc(hidden)] pub const IDENTITY: Self = Self {
        rotate_3d: None,
        matrix_4x4: None,
    };

    #[inline]
    #[doc(hidden)] pub fn is_identity(&self) -> bool {
        self.rotate_3d.is_none() && self.matrix_4x4.is_none()
    }
}

/// Which axes a rectangular [`VisualCold::clip`] constrains (`El::clip_soft`, `El::clip_fade`,
/// `El::clip_x`, `El::clip_fade_x`, `El::clip_fade_x_edges`, `El::clip_fade_x_linear`,
/// `El::clip_y`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ClipAxes {
    /// Clip both horizontal and vertical axes to the element's presented box.
    #[default]
    Both,
    /// Clip only horizontally (`[x0, x1]`); inherit vertical bounds from the enclosing clip.
    X,
    /// Clip only vertically (`[y0, y1]`); inherit horizontal bounds from the enclosing clip.
    Y,
}

impl ClipAxes {
    #[inline(always)]
    #[doc(hidden)] pub const fn x(self) -> bool {
        !matches!(self, Self::Y)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn y(self) -> bool {
        !matches!(self, Self::X)
    }

    /// Intersects `outer` with `rect` strictly along the axes selected by `self`.
    #[inline(always)]
    #[doc(hidden)] pub fn intersect(self, outer: [f32; 4], rect: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Both => crate::runtime::intersect(outer, rect),
            Self::X => [outer[0].max(rect[0]), outer[1], outer[2].min(rect[2]), outer[3]],
            Self::Y => [outer[0], outer[1].max(rect[1]), outer[2], outer[3].min(rect[3])],
        }
    }

    /// Zeros fade widths on unclipped axes so `inherit_fade` never alters an open axis.
    #[inline(always)]
    #[doc(hidden)] pub fn mask_fade(self, fade: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Both => fade,
            Self::X => [fade[0], 0.0, fade[2], 0.0],
            Self::Y => [0.0, fade[1], 0.0, fade[3]],
        }
    }
}

/// Paint-time pixel-snapping containment mode (`El::paint_contained` / `El::paint_contained_self`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PaintContain {
    /// Snap children against an explicit window-point origin (`El::paint_contained`).
    Origin([f32; 2]),
    /// Snap this element and its subtree rigidly against its own window-point origin
    /// (`El::paint_contained_self`).
    SelfOrigin,
}

/// The paint fields every box may set (32 bytes inline on 64-bit); the rest wait behind `cold`.
#[derive(Clone, Debug)]
pub struct Visual {
    pub fill: Color,
    /// The corner radius; NaN when the corners differ, which `box_paint().corners` then holds.
    #[doc(hidden)] pub radius: f32,
    pub opacity: f32,
    #[doc(hidden)] pub cold: VisualColdSlot,
}

impl Visual {
    #[doc(hidden)] pub fn cold_mut(&mut self) -> &mut VisualCold {
        &mut self.cold
    }

    #[inline(always)]
    #[doc(hidden)] pub fn box_paint(&self) -> &VisualBox {
        self.cold.box_paint()
    }

    #[inline]
    #[doc(hidden)] pub fn box_paint_mut(&mut self) -> &mut VisualBox {
        self.cold.box_paint_mut()
    }

    /// The corner radii `[tl, tr, br, bl]`.
    #[inline]
    #[doc(hidden)] pub fn radii(&self) -> [f32; 4] {
        if self.radius.is_nan() { self.box_paint().corners } else { [self.radius; 4] }
    }

    /// Sets the corner radii, inline when they're all the same.
    #[inline]
    #[doc(hidden)] pub fn set_radii(&mut self, r: [f32; 4]) {
        if r == [r[0]; 4] {
            self.radius = r[0];
        } else {
            self.radius = f32::NAN;
            self.box_paint_mut().corners = r;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn border(&self) -> Color {
        self.box_paint().border
    }

    #[inline]
    #[doc(hidden)] pub fn border_width(&self) -> f32 {
        self.box_paint().border_width
    }

    #[inline]
    #[doc(hidden)] pub fn hover(&self) -> Color {
        self.box_paint().hover
    }

    #[inline]
    #[doc(hidden)] pub fn press(&self) -> Color {
        self.box_paint().press
    }

    /// Sets the hover colour, allocating `VisualExtra` only for a change from the current value.
    #[inline]
    #[doc(hidden)] pub fn set_hover(&mut self, c: Color) {
        if c != self.box_paint().hover {
            self.box_paint_mut().hover = c;
        }
    }

    /// Sets the press colour, allocating `VisualExtra` only for a change from the current value.
    #[inline]
    #[doc(hidden)] pub fn set_press(&mut self, c: Color) {
        if c != self.box_paint().press {
            self.box_paint_mut().press = c;
        }
    }

    /// Sets the border's colour alone, allocating `VisualExtra` only for a change.
    #[inline]
    #[doc(hidden)] pub fn set_border_color(&mut self, c: Color) {
        if c != self.box_paint().border {
            self.box_paint_mut().border = c;
        }
    }

    /// Sets the border, allocating `VisualExtra` only for a change from the current value.
    #[inline]
    #[doc(hidden)] pub fn set_border(&mut self, width: f32, c: Color) {
        let bp = self.box_paint();
        if width != bp.border_width || c != bp.border {
            let b = self.box_paint_mut();
            b.border_width = width;
            b.border = c;
        }
    }

    /// Composite [`BlendMode`](crate::BlendMode) configured via [`El::blend_mode`](crate::El::blend_mode).
    #[inline]
    #[doc(hidden)] pub fn blend_mode(&self) -> crate::blend_mode::BlendMode {
        self.cold.get().map_or(crate::blend_mode::BlendMode::Normal, |c| c.blend_mode)
    }

    /// Composite [`LayerFilter`](crate::LayerFilter) configured via [`El::layer_filter`](crate::El::layer_filter).
    #[inline]
    #[doc(hidden)] pub fn layer_filter(&self) -> crate::LayerFilter {
        self.cold.rare_get().map_or(crate::LayerFilter::Linear, |r| r.layer_filter)
    }

    /// Whether this element opts into mip-chain generation ([`El::layer_mips`](crate::El::layer_mips), default `false`).
    #[inline]
    #[doc(hidden)] pub fn layer_mips(&self) -> bool {
        self.cold.rare_get().is_some_and(|r| r.layer_mips)
    }

    /// Whether this element explicitly isolates its subtree offscreen ([`El::layer_isolated`](crate::El::layer_isolated), default `false`).
    #[inline]
    #[doc(hidden)] pub fn layer_isolated(&self) -> bool {
        self.cold.rare_get().is_some_and(|r| r.layer_isolated)
    }

    /// Resolves the composed 5×4 sRGB colour matrix for this element (`own` applied first, then
    /// `inherited`), returning `None` when the result is identity.
    #[inline]
    #[doc(hidden)] pub fn resolve_color_matrix(
        &self,
        inherited: Option<crate::color_matrix::ColorMatrix>,
    ) -> Option<crate::color_matrix::ColorMatrix> {
        let own = self.cold.get().and_then(|c| c.color_matrix.as_deref().copied());
        match (own, inherited) {
            (None, None) => None,
            (Some(m), None) | (None, Some(m)) => Some(m),
            (Some(child), Some(parent)) => {
                let combined = child.then(parent);
                (!combined.is_identity()).then_some(combined)
            }
        }
    }

    /// Resolves inherited [`ScreenScale`](crate::el::ScreenScale) flags against this element's
    /// optional per-element overrides without allocating `VisualCold`.
    #[inline]
    #[doc(hidden)] pub fn resolve_screen_units(&self, inherited: crate::el::ScreenScale) -> crate::el::ScreenScale {
        match self.cold.get() {
            Some(c) => c.screen_units.resolve(inherited),
            None => inherited,
        }
    }

    /// Whether this element cancels inherited ancestor user scale while preserving its own scale
    /// ([`El::screen_box`](crate::El::screen_box)).
    #[inline]
    #[doc(hidden)] pub fn screen_box(&self) -> bool {
        self.cold.rare_get().is_some_and(|r| r.screen_box)
    }

    /// Whether this element's own painted surface emits an occluder (`El::occludes`, default `true`).
    #[inline]
    #[doc(hidden)] pub fn occludes(&self) -> bool {
        !self.cold.rare_get().is_some_and(|r| r.no_occlude)
    }

    #[inline]
    #[doc(hidden)] pub fn has_shape(&self) -> bool {
        self.cold.get().is_some_and(|c| c.shape.is_some() || c.shape_builder.is_some())
    }

    #[doc(hidden)] pub fn resolve_shape(&self, size: [f32; 2], scale: f32, mode: PassiveShapeMode) -> Option<Rc<Shape>> {
        let cold = self.cold.get()?;
        if let Some(sh) = &cold.shape {
            return Some(Rc::clone(sh));
        }
        cold.shape_builder.as_ref()?.resolve(size, scale, mode)
    }
}

impl Deref for Visual {
    type Target = VisualCold;
    #[inline(always)]
    fn deref(&self) -> &VisualCold {
        &self.cold
    }
}

impl Default for Visual {
    #[inline]
    fn default() -> Self {
        Visual { fill: Color::TRANSPARENT, radius: 0.0, opacity: 1.0, cold: VisualColdSlot::NONE }
    }
}

/// `Visual`'s flags, one bit each, kept beside it on `El` and `Node`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct VisualFlags(u8);

impl VisualFlags {
    /// Rectangular native input region for overlays using `OverlayInput::Regions`.
    #[doc(hidden)] pub const HIT: u8 = 1;
    /// Corners follow Apple's continuous curve instead of circular arcs (`El::continuous_corners`).
    #[doc(hidden)] pub const CONTINUOUS_CORNERS: u8 = 1 << 1;
    /// Composites with `Blend::PlusLighter` (`El::plus_lighter`).
    #[doc(hidden)] pub const PLUS_LIGHTER: u8 = 1 << 2;
    /// Tracks hover for its descendants' `group_*` styles even without a hover colour. Any
    /// element with a hover colour is a group too.
    #[doc(hidden)] pub const HOVER_GROUP: u8 = 1 << 3;
    /// Rasterize this subtree once into an offscreen texture when settled (`El::cache`).
    #[doc(hidden)] pub const CACHE: u8 = 1 << 4;
    /// `El::raise`: paints and takes input above the rest of the window.
    #[doc(hidden)] pub const RAISE: u8 = 1 << 5;
    /// `El::pixel_snap(false)`: this subtree paints at its exact fractional rects.
    #[doc(hidden)] pub const NO_PIXEL_SNAP: u8 = 1 << 6;
    /// `El::ride_trailing`: x holds against the parent's trailing edge while its width moves.
    #[doc(hidden)] pub const RIDE_TRAILING: u8 = 1 << 7;

    #[inline(always)]
    #[doc(hidden)] pub fn set(&mut self, bit: u8, on: bool) {
        if on { self.0 |= bit } else { self.0 &= !bit }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn hit(self) -> bool { self.0 & Self::HIT != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn continuous_corners(self) -> bool { self.0 & Self::CONTINUOUS_CORNERS != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn blend(self) -> crate::render::Blend {
        if self.0 & Self::PLUS_LIGHTER != 0 { crate::render::Blend::PlusLighter } else { crate::render::Blend::SourceOver }
    }
    #[inline(always)]
    #[doc(hidden)] pub fn hover_group(self) -> bool { self.0 & Self::HOVER_GROUP != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn cache(self) -> bool { self.0 & Self::CACHE != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn raise(self) -> bool { self.0 & Self::RAISE != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn no_pixel_snap(self) -> bool { self.0 & Self::NO_PIXEL_SNAP != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn ride_trailing(self) -> bool { self.0 & Self::RIDE_TRAILING != 0 }
}

impl Visual {
    /// Whether hover on this element paints a fill, border, corner radius or brightness state of
    /// its own (`El::hover`, `El::hover_fill`, `El::hover_border`, `El::hover_radius`, or
    /// `El::hover_brightness`).
    #[inline]
    #[doc(hidden)] pub fn tracks_hover_paint(&self) -> bool {
        self.hover().a > 0.0
            || self.cold.get().is_some_and(|c| {
                c.hover_fill.is_some()
                    || c.hover_border.is_some()
                    || c.hover_radius.is_some()
                    || c.hover_brightness.is_some()
            })
    }

    /// Whether hover or an ancestor hover group scales this element (`El::hover_scale` or
    /// `El::group_scale`).
    #[inline]
    #[doc(hidden)] pub fn tracks_hover_scale(&self) -> bool {
        self.cold.get().is_some_and(|c| c.hover_scale.is_some() || c.group_scale.is_some())
    }

    /// Positive uniform scale factor from `El::scale_xy(k, k)` (when no skew/matrix is set),
    /// or `1.0` otherwise.
    #[inline]
    #[doc(hidden)] pub fn uniform_scale_xy(&self) -> f32 {
        self.cold.get()
            .and_then(|c| c.affine.as_deref())
            .and_then(SubtreeTransform::uniform_positive_scale)
            .unwrap_or(1.0)
    }

    /// True when any non-identity `El::scale_xy`, `El::skew_xy`, or `El::transform_matrix` is set.
    #[inline]
    #[doc(hidden)] pub fn has_affine(&self) -> bool {
        self.cold.get().is_some_and(|c| c.affine.is_some())
    }

    /// Cold affine transform when it requires an isolated affine layer (non-uniform/signed/zero
    /// `scale_xy`, non-zero `skew_xy`, or non-identity `transform_matrix`).
    #[inline]
    #[doc(hidden)] pub fn layer_affine(&self) -> Option<&SubtreeTransform> {
        self.cold.get().and_then(|c| c.affine.as_deref()).filter(|a| a.needs_layer())
    }

    /// True when this element requires an isolated affine layer (excluding crisp uniform `scale_xy`).
    #[inline]
    #[doc(hidden)] pub fn has_layer_affine(&self) -> bool {
        self.layer_affine().is_some()
    }

    /// Cold 3D transform storage (`El::rotate_3d`, `El::transform_4x4`), if any is set.
    #[inline]
    #[doc(hidden)] pub fn transform_3d(&self) -> Option<&Transform3d> {
        self.cold.get().and_then(|c| c.transform_3d.as_deref())
    }

    /// True when `El::rotate_3d` or `El::transform_4x4` is set.
    #[inline]
    #[doc(hidden)] pub fn has_transform_3d(&self) -> bool {
        self.transform_3d().is_some()
    }

    /// True when any static 3D rotation or 4×4 transform is authored on this element.
    #[inline]
    #[doc(hidden)] pub fn has_3d_static(&self) -> bool {
        self.cold.get().is_some_and(|c| c.rotate_y != 0.0 || c.rotate_x != 0.0 || c.transform_3d.is_some())
    }

    /// Effective perspective distance in logical points for 3D transforms (`El::rotate_y`,
    /// `El::rotate_x`, `El::rotate_3d`, `El::transform_4x4`, `El::live_rotate_y`,
    /// `El::live_rotate_x`), defaulting to `1000.0` pt when unset, non-positive, or non-finite.
    #[inline]
    #[doc(hidden)] pub fn perspective_pt(&self) -> f32 {
        self.cold.get()
            .map(|c| c.perspective)
            .filter(|&d| d.is_finite() && d > 0.0)
            .unwrap_or(DEFAULT_PERSPECTIVE_PT)
    }

    /// Explicit perspective vanishing point (`El::perspective_origin`) in normalized element-size
    /// units, or `None` when unset (meaning perspective follows [`El::origin`]).
    #[inline]
    #[doc(hidden)] pub fn perspective_origin(&self) -> Option<[f32; 2]> {
        self.cold.rare_extra_get().and_then(|e| e.perspective_origin)
    }

    /// Whether a press on it shows (`El::press`, `El::press_color`, `El::press_fill`,
    /// `El::press_border`, or `El::press_brightness`).
    #[inline]
    #[doc(hidden)] pub fn tracks_press(&self) -> bool {
        self.press().a > 0.0
            || self.cold.get().is_some_and(|c| c.press_color.is_some() || c.press_fill.is_some() || c.press_border.is_some() || c.press_brightness.is_some())
    }
}
