//! `Visual`: hot inline paint fields on `El` and `Node`, with rarely set extras behind `Cold`.
use std::ops::Deref;
use std::rc::Rc;

use rune_motion::{Anim, Transition};

use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{LinearMask, Outline, RadialGradient, Shadow};
use crate::shape::Shape;
use crate::text::IconSource;

/// Default element-local perspective distance in logical points when `El::perspective` is
/// unset, non-positive, or non-finite.
pub(crate) const DEFAULT_PERSPECTIVE_PT: f32 = 1000.0;

/// Cold 2D affine subtree transform storage (`El::scale_xy`, `El::skew_xy`,
/// `El::transform_matrix`). Composes in CSS order about `El::origin`:
/// `translate * rotate * skew_xy * scale_xy * matrix`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SubtreeTransform {
    /// Per-axis scale `[sx, sy]` about `origin`; negative values mirror/flip (default `[1.0, 1.0]`).
    pub(crate) scale_xy: [f32; 2],
    /// Skew tangents `[tan(ax), tan(ay)]` matching CSS `skew(ax, ay)` (default `[0.0, 0.0]`).
    pub(crate) skew_xy: [f32; 2],
    /// General 2×3 column-major CSS `matrix(a, b, c, d, tx, ty)` in logical points about `origin`.
    pub(crate) matrix: Option<[f32; 6]>,
}

impl SubtreeTransform {
    pub(crate) const IDENTITY: Self = Self {
        scale_xy: [1.0, 1.0],
        skew_xy: [0.0, 0.0],
        matrix: None,
    };

    #[inline]
    pub(crate) fn is_identity(&self) -> bool {
        self.scale_xy == [1.0, 1.0] && self.skew_xy == [0.0, 0.0] && self.matrix.is_none()
    }

    /// Returns `Some(k)` when this transform reduces to a strictly positive uniform scale `k`,
    /// which stays on the crisp vector/text `El::scale` path without allocating an isolated layer.
    #[inline]
    pub(crate) fn uniform_positive_scale(&self) -> Option<f32> {
        let [sx, sy] = self.scale_xy;
        (self.matrix.is_none() && self.skew_xy == [0.0, 0.0] && sx > 0.0 && sx == sy).then_some(sx)
    }

    #[inline]
    pub(crate) fn needs_layer(&self) -> bool {
        !self.is_identity() && self.uniform_positive_scale().is_none()
    }

    /// True when the local 2×2 linear part is definitely singular or zero-scale.
    #[inline]
    pub(crate) fn is_singular(&self) -> bool {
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

/// Which axes a rectangular [`VisualCold::clip`] constrains (`El::clip_soft`, `El::clip_fade`,
/// `El::clip_x`, `El::clip_fade_x`, `El::clip_fade_x_edges`, `El::clip_fade_x_linear`,
/// `El::clip_y`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ClipAxes {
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
    pub(crate) const fn x(self) -> bool {
        !matches!(self, Self::Y)
    }

    #[inline(always)]
    pub(crate) const fn y(self) -> bool {
        !matches!(self, Self::X)
    }

    /// Intersects `outer` with `rect` strictly along the axes selected by `self`.
    #[inline(always)]
    pub(crate) fn intersect(self, outer: [f32; 4], rect: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Both => crate::runtime::intersect(outer, rect),
            Self::X => [outer[0].max(rect[0]), outer[1], outer[2].min(rect[2]), outer[3]],
            Self::Y => [outer[0], outer[1].max(rect[1]), outer[2], outer[3].min(rect[3])],
        }
    }

    /// Zeros fade widths on unclipped axes so `inherit_fade` never alters an open axis.
    #[inline(always)]
    pub(crate) fn mask_fade(self, fade: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Both => fade,
            Self::X => [fade[0], 0.0, fade[2], 0.0],
            Self::Y => [0.0, fade[1], 0.0, fade[3]],
        }
    }
}

/// Paint-time pixel-snapping containment mode (`El::paint_contained` / `El::paint_contained_self`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PaintContain {
    /// Snap children against an explicit window-point origin (`El::paint_contained`).
    Origin([f32; 2]),
    /// Snap this element and its subtree rigidly against its own window-point origin
    /// (`El::paint_contained_self`).
    SelfOrigin,
}

pub(crate) use crate::el::visuals::shape_builder::{PassiveShapeMode, ShapeBuilder};

/// Rarely set visual extras shared behind `Cold<VisualCold>` so common boxes and text pay 8 bytes.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct VisualCold {
    pub surface: Option<(crate::NativeSurface, crate::SurfaceFit)>,
    /// Where a surface or `pixels_fit` image sits in the rect (`El::surface_anchor`, `El::surface_unscaled`).
    pub(crate) surface_place: crate::native_surface::place::SurfacePlace,
    /// Bottom colour of a vertical border gradient whose top is `border` (`El::border_gradient`).
    pub border_bottom: Option<Color>,
    /// Per-side border widths `[top, right, bottom, left]` in points (`El::border_sides`).
    pub(crate) border_sides: Option<[f32; 4]>,
    /// The border takes room in layout, snapped to device pixels (`El::border_layout`).
    pub(crate) border_layout: bool,
    /// Dash and gap lengths of a dashed border, in points (`El::border_dash`).
    pub border_dash: Option<[f32; 2]>,
    /// Points into the dash pattern where it starts (`El::border_dash_phase`).
    pub border_dash_phase: f32,
    pub shadows: Vec<Shadow>,
    /// Outer shadows leave this element's interior clear even with no fill (`El::shadow_outside`).
    pub(crate) shadow_outside: bool,
    pub blur_motion: Option<Box<Anim>>,
    /// Soft clip of children to this rect: fade widths left, top, right, bottom. A negative
    /// width ramps linearly (`El::clip_fade_linear`).
    pub clip: Option<[f32; 4]>,
    /// Axes constrained by `clip` (`Both` for `clip_soft`/`clip_fade`, `X` for `clip_x`/`clip_fade_x*`, `Y` for `clip_y`).
    pub(crate) clip_axes: ClipAxes,
    /// Rounded clip of this element and its subtree, applied after subtree filters.
    pub clip_radius: Option<f32>,
    /// Per-corner clip radii override (`[tl, tr, br, bl]`, in points).
    pub(crate) clip_corners: Option<[f32; 4]>,
    /// `El::clip_in_scroll`: clamps this element's rounded clip mask along the scrolling axes of
    /// its nearest scroll viewport ancestor.
    pub(crate) clip_in_scroll: bool,
    /// `El::clip_fade_while_moving`: applies `clip`'s soft fade ramps only while a descendant in
    /// this element's subtree animates `prop::OFFSET` or `prop::PRESENCE`.
    pub(crate) clip_fade_while_moving: bool,
    /// Round holes through this element and its subtree (`El::cutout_circle`,
    /// `El::cutout_circles`): centre x and y from the element's top-left, and the radii clear
    /// within and whole from, in points.
    pub(crate) cutouts: Vec<[f32; 4]>,
    pub icon: Option<(IconSource, Color)>,
    /// The icon's colour came from `El::color`; without it the icon takes the window's
    /// foreground (`Cx::foreground`) when the view sets one.
    pub(crate) icon_inked: bool,
    /// A colour icon draws as its silhouette in the icon's colour (`El::icon_one_color`).
    pub(crate) icon_one_color: bool,
    /// Per-element SVG `stroke-width` multiplier (`El::icon_stroke_scale`); default `1.0`.
    pub(crate) icon_stroke_scale: f32,
    /// Per-element animated SVG icon sampling rate (`El::icon_anim_fps`); default `30.0` Hz.
    pub(crate) icon_anim_rate: crate::AnimRate,
    /// Per-element animated SVG icon playback control (`El::icon_playback`); default `AUTO`.
    pub(crate) icon_playback: crate::AnimPlayback,
    /// Vertical linear gradient (top, bottom) painted over the fill, under hover/press overlays.
    pub gradient: Option<Box<[Color; 2]>>,
    /// Radial or angled linear gradient painted over the fill, under hover/press overlays.
    pub(crate) radial: Option<Box<RadialGradient>>,
    pub outline: Option<Outline>,
    /// Vector strokes and fills in the element's own points, over the fill.
    pub shape: Option<Rc<Shape>>,
    /// Paint-time shape builder (`El::shape_with`, `canvas_with`), evaluated with laid-out size
    /// and device scale.
    pub(crate) shape_builder: Option<Rc<ShapeBuilder>>,
    /// A terminal's cell grid (`grid`), painted over the fill.
    pub(crate) grid: Option<Rc<crate::el::grid::Grid>>,
    /// Single-element wall-clock dot-cycle grid (`El::dot_cycle`).
    pub(crate) dot_cycle: Option<Box<crate::el::DotCycle>>,
    /// An RGBA image scaled into the element's rect, over the fill and shape.
    pub pixels: Option<crate::pixels::Pixels>,
    /// How `pixels` keeps its aspect ratio; `None` stretches it to the rect.
    pub pixels_fit: Option<crate::SurfaceFit>,
    /// Placed rect `[x, y, w, h]` in element-local points and wrap mode (`El::pixels_wrap`,
    /// `El::pixels_tile`); `None` uses `El::pixels` or `El::pixels_fit`.
    pub(crate) pixels_wrap: Option<([f32; 4], crate::PixelsWrap)>,
    /// Colour whose RGB and alpha tint `pixels`'s alpha mask (`El::pixels_tint`); `None` draws
    /// the image's own colours.
    pub(crate) pixels_tint: Option<Color>,
    /// Display-only web `<img>` URL and fit (`El::web_image`, `El::web_image_fit`).
    pub(crate) web_image: Option<Rc<crate::web_image::WebImage>>,
    /// Sampling filter for `pixels`, `native_surface`, and `web_image` (`El::image_filter`); `Linear` by default.
    pub(crate) image_filter: crate::ImageFilter,
    /// Opt-in image context menu (`El::image_menu`).
    pub(crate) image_menu: Option<Rc<crate::ImageMenu>>,
    /// An effect slot (`El::effect`).
    pub(crate) effect: Option<crate::el::effect::EffectSlot>,
    /// A custom per-element WGSL fragment shader (`El::shader`).
    pub(crate) shader: Option<Rc<crate::el::ElementShader>>,
    /// Backdrop blur standard deviation in points (`El::backdrop_blur`); 0 is off.
    pub(crate) backdrop_blur: f32,
    /// Optional 5×4 sRGB vibrancy colour matrix applied to the blurred backdrop sample.
    pub(crate) backdrop_color_matrix: Option<Box<crate::color_matrix::ColorMatrix>>,
    /// The hover track's enter and exit curves (default: snappy spring both ways).
    pub hover_motion: Option<Rc<(Anim, Anim)>>,
    /// True when `hover_motion` came from a theme/token default (`El::token_hover_motion`), so
    /// an enclosing `El::hover_motion_within` overrides it.
    pub(crate) hover_motion_default: bool,
    /// Hover curves for this element and the hover tracks below it without their own.
    pub(crate) hover_within: Option<Rc<(Anim, Anim)>>,
    /// The press tracks' down and up curves (default: instant down, snappy/pop up).
    pub(crate) press_motion: Option<Rc<(Anim, Anim)>>,
    /// Opacity factor (rest, hovered) following the nearest ancestor group's hover.
    pub group_opacity: Option<[f32; 2]>,
    /// Text or icon colour while the nearest ancestor group is hovered.
    pub group_color: Option<Color>,
    /// `El::group_fill`: replacement fill colour while the nearest ancestor hover group is lit.
    pub(crate) group_fill: Option<Color>,
    /// `El::group_border`: replacement border colour while the nearest ancestor hover group is lit.
    pub(crate) group_border: Option<Color>,
    /// `El::hover_alone`: while the pointer is on this element, the hover tracks of the
    /// elements it sits inside stay off.
    pub hover_alone: bool,
    /// `El::hover_group_shared`: the key of the elements whose hover this group shares.
    pub(crate) hover_share: Option<Rc<str>>,
    /// `El::hover_group_pointer`: only the pointer lights this group, not keyboard focus in it.
    pub(crate) hover_pointer_only: bool,
    /// `El::group_focus_within`: the key of the ancestor whose keyboard focus shows this
    /// element's group styles as its group's hover does.
    pub(crate) group_focus: Option<Rc<str>>,
    /// `El::group_motion`: this element's own enter and exit curves for its group styles.
    pub(crate) group_motion: Option<Rc<(Anim, Anim)>>,
    /// `El::icon_rotation`: the icon's turn in radians, clockwise.
    pub(crate) icon_turn: f32,
    /// Optional app-supplied key mixed into the cached subtree's signature (`El::cache_key`).
    pub(crate) cache_key: Option<u64>,
    pub(crate) offset_motion: Option<Box<Anim>>,
    /// The curve `El::scale` changes on.
    pub(crate) scale_motion: Option<Box<Anim>>,
    /// `El::origin`: the unit point scale and rotation pivot about; `None` is the centre.
    pub(crate) origin: Option<[f32; 2]>,
    /// The curve `El::rotate` changes on.
    pub(crate) rotate_motion: Option<Box<Anim>>,
    /// The curve `El::rotate_y` changes on.
    pub(crate) rotate_y_motion: Option<Box<Anim>>,
    /// `El::child_exit`: how children removed in a commit leave, in place of their own.
    pub(crate) child_exit: Option<Box<Transition>>,
    /// `El::child_exit_motion`: explicit exit curve override for children removed in a commit.
    pub(crate) child_exit_motion: Option<Box<Anim>>,
    /// `El::child_exit_opacity_motion`: explicit exit effects curve override (`opacity` and `blur`)
    /// for children removed in a commit.
    pub(crate) child_exit_opacity_motion: Option<Box<Anim>>,
    /// `El::enter_delay`: seconds a new element holds its insertion effect before entering.
    pub(crate) enter_delay: f32,
    /// `El::exit_delay`: seconds a removed element holds at rest before its exit starts.
    pub(crate) exit_delay: f32,
    /// `El::motion_intent`: authored motion traits inherited by this subtree.
    pub(crate) motion_intent: crate::el::motion::MotionIntent,
    /// `El::motion(Spring::NONE)` written on this element itself, not inherited or from a
    /// token: what that spring governs here lands at once by design.
    pub(crate) instant_motion: bool,
    /// A scroll area's wrapper (`El::wrap_scroll_area`): rectangular clips and fades set on it
    /// go to its first child, the viewport, so what it draws beside that stays whole.
    pub(crate) clip_to_content: bool,
    /// `El::matched_crop`: a matched flight keeps the content at its own size, cropped.
    pub(crate) flight_crop: bool,
    /// `El::matched_in_place`: a matched flight stays in its destination's paint order and layers.
    pub(crate) flight_in_place: bool,
    /// `El::hold_landing_width`: an animated width change lands its contents and slides them.
    pub(crate) hold_landing: bool,
    pub(crate) row_face: Option<&'static str>,
    /// `El::press_color`: its text and icons' colour while a press on it is held.
    pub(crate) press_color: Option<Color>,
    /// `El::hover_fill`: replacement fill colour while hovered.
    pub(crate) hover_fill: Option<Color>,
    /// `El::press_fill`: replacement fill colour while pressed.
    pub(crate) press_fill: Option<Color>,
    /// `El::hover_border`: replacement border colour while hovered.
    pub(crate) hover_border: Option<Color>,
    /// `El::press_border`: replacement border colour while pressed.
    pub(crate) press_border: Option<Color>,
    /// `El::brightness`: sRGB brightness multiplier for this element and its subtree (default `1.0`).
    pub(crate) brightness: f32,
    /// `El::hover_brightness`: target brightness multiplier while hovered.
    pub(crate) hover_brightness: Option<f32>,
    /// `El::press_brightness`: target brightness multiplier while pressed.
    pub(crate) press_brightness: Option<f32>,
    /// `El::hover_scale`: target scale multiplier while hovered or keyboard-focused.
    pub(crate) hover_scale: Option<f32>,
    /// `El::group_scale`: target scale multiplier while the nearest ancestor hover group is lit.
    pub(crate) group_scale: Option<f32>,
    /// `El::hover_radius`: replacement uniform corner radius (in points) while hovered.
    pub(crate) hover_radius: Option<f32>,
    /// `El::group_radius`: replacement uniform corner radius (in points) while the nearest ancestor
    /// hover group is lit.
    pub(crate) group_radius: Option<f32>,
    /// `El::brightness_motion`: curve override for `El::brightness` changes.
    pub(crate) brightness_motion: Option<Box<Anim>>,
    /// Cold 5×4 sRGB colour-matrix filter for this element and its subtree (`El::color_matrix`,
    /// `grayscale`, `saturate`, `contrast`, `sepia`, `invert`, `hue_rotate`).
    pub(crate) color_matrix: Option<Box<crate::color_matrix::ColorMatrix>>,
    /// `El::blend_mode`: hardware-expressible composite blend mode (`Normal` adds zero layer cost).
    pub(crate) blend_mode: crate::blend_mode::BlendMode,
    /// `El::paint_contained` / `El::paint_contained_self`: pixel-snapping containment mode.
    pub(crate) paint_contain: Option<PaintContain>,
    /// `El::motion_snaps`: while it moves, it and its subtree snap every frame.
    pub(crate) motion_snaps: bool,
    /// `El::hairline`: scales its thin axis by half around its midpoint at paint time, matching
    /// CSS `height: 1px; transform: scaleY(0.5)` across DPI scales.
    pub(crate) hairline: bool,
    /// `El::pixel_snap_offset(false)`: skip paint-only `offset_delta_px` snapping on this
    /// element's `El::offset` while preserving `exact_off` for descendants.
    pub(crate) no_offset_snap: bool,
    /// `El::growth_card`: clamps a bordered card's painted bottom to its enclosing streaming row's
    /// presented bottom (`[inset_bottom_pt, min_h_pt]`) so its rounded bottom border stays intact
    /// while interior rows/lines grow smoothly inside it.
    pub(crate) growth_card: Option<[f32; 2]>,
    /// `El::offset`: a visual shift in points.
    pub(crate) offset: [f32; 2],
    /// Static alpha of this element's own paint; never inherited or isolated.
    pub paint_alpha: f32,
    /// `El::layer_opacity`: static alpha its whole subtree composites at, as one layer.
    pub(crate) layer_opacity: f32,
    pub blur: f32,
    /// `El::rotate`, in radians clockwise.
    pub(crate) rotate: f32,
    /// `El::rotate_y`, in radians right-handed about the vertical axis through `origin`.
    pub(crate) rotate_y: f32,
    /// `El::perspective` distance in logical points (`0.0` means default `1000.0` pt).
    pub(crate) perspective: f32,
    /// Tangent of `El::slant`'s horizontal box lean (`tan(radians)`), positive leaning the top
    /// edge right; `0.0` is upright.
    pub(crate) slant: f32,
    /// Cold 2D affine subtree transform (`El::scale_xy`, `El::skew_xy`, `El::transform_matrix`).
    pub(crate) affine: Option<Box<SubtreeTransform>>,
    /// Cold linear-gradient alpha mask over the subtree (`El::mask_linear`, `mask_fade_x`, `mask_fade_y`).
    pub(crate) mask: Option<Box<LinearMask>>,
    /// Cold shutter motion-blur configuration (`El::motion_blur`, `live_motion_blur`).
    pub(crate) motion_blur: Option<Box<crate::el::motion::MotionBlur>>,
    /// App-defined tag a compositor reads per instance (`Runtime::marks`); 0 inherits the parent's.
    pub mark: u32,
    /// `El::mirror_in_rtl`: its icon flips left to right in a right-to-left element.
    pub(crate) mirror_rtl: bool,
    /// `El::paint_order`: where it paints among its siblings; 0 is tree order.
    pub(crate) paint_order: i16,
    /// Per-element tri-state overrides for screen-unit scaling (`El::scale_mode`,
    /// `El::live_scale_screen`, `El::non_scaling_strokes`, `El::screen_text`).
    pub(crate) screen_units: crate::el::ScreenUnitOverride,
}

impl Empty for VisualCold {
    const EMPTY: &'static Self = &VisualCold {
        surface: None,
        surface_place: crate::native_surface::place::SurfacePlace::CENTRED,
        border_bottom: None,
        border_sides: None,
        border_layout: false,
        border_dash: None,
        border_dash_phase: 0.0,
        shadows: Vec::new(),
        shadow_outside: false,
        blur_motion: None,
        clip: None,
        clip_axes: ClipAxes::Both,
        clip_radius: None,
        clip_corners: None,
        clip_in_scroll: false,
        clip_fade_while_moving: false,
        cutouts: Vec::new(),
        icon: None,
        icon_inked: false,
        icon_one_color: false,
        icon_stroke_scale: 1.0,
        icon_anim_rate: crate::AnimRate::ICON_DEFAULT,
        icon_playback: crate::AnimPlayback::AUTO,
        gradient: None,
        radial: None,
        outline: None,
        shape: None,
        shape_builder: None,
        grid: None,
        dot_cycle: None,
        pixels: None,
        pixels_fit: None,
        pixels_wrap: None,
        pixels_tint: None,
        web_image: None,
        image_filter: crate::ImageFilter::Linear,
        image_menu: None,
        effect: None,
        shader: None,
        backdrop_blur: 0.0,
        backdrop_color_matrix: None,
        hover_motion: None,
        hover_motion_default: false,
        hover_within: None,
        press_motion: None,
        group_opacity: None,
        group_color: None,
        group_fill: None,
        group_border: None,
        hover_alone: false,
        hover_share: None,
        hover_pointer_only: false,
        group_focus: None,
        group_motion: None,
        icon_turn: 0.0,
        cache_key: None,
        offset_motion: None,
        scale_motion: None,
        origin: None,
        rotate_motion: None,
        rotate_y_motion: None,
        child_exit: None,
        child_exit_motion: None,
        child_exit_opacity_motion: None,
        enter_delay: 0.0,
        exit_delay: 0.0,
        motion_intent: crate::el::motion::MotionIntent::NONE,
        instant_motion: false,
        clip_to_content: false,
        flight_crop: false,
        flight_in_place: false,
        hold_landing: false,
        row_face: None,
        press_color: None,
        hover_fill: None,
        press_fill: None,
        hover_border: None,
        press_border: None,
        brightness: 1.0,
        hover_brightness: None,
        press_brightness: None,
        hover_scale: None,
        group_scale: None,
        hover_radius: None,
        group_radius: None,
        brightness_motion: None,
        color_matrix: None,
        blend_mode: crate::blend_mode::BlendMode::Normal,
        paint_contain: None,
        motion_snaps: false,
        hairline: false,
        no_offset_snap: false,
        growth_card: None,
        offset: [0.0; 2],
        paint_alpha: 1.0,
        layer_opacity: 1.0,
        blur: 0.0,
        rotate: 0.0,
        rotate_y: 0.0,
        perspective: 0.0,
        slant: 0.0,
        affine: None,
        mask: None,
        motion_blur: None,
        mark: 0,
        mirror_rtl: false,
        paint_order: 0,
        screen_units: crate::el::ScreenUnitOverride::INHERIT,
    };
}

/// Border, hover and press colours and per-corner radii: interactive boxes set them, most
/// boxes don't, so they wait behind `Cold<VisualBox>`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VisualBox {
    pub(crate) border: Color,
    pub(crate) hover: Color,
    pub(crate) press: Color,
    /// Per-corner radii `[tl, tr, br, bl]`, read when `Visual::radius` is NaN.
    pub(crate) corners: [f32; 4],
    pub(crate) border_width: f32,
}

impl Empty for VisualBox {
    const EMPTY: &'static Self = &VisualBox {
        border: Color::TRANSPARENT,
        hover: Color::TRANSPARENT,
        press: Color::TRANSPARENT,
        corners: [0.0; 4],
        border_width: 0.0,
    };
}

/// The paint fields every box may set; the rest wait behind `box_paint` and `cold`.
#[derive(Clone, Debug)]
pub struct Visual {
    pub fill: Color,
    /// The corner radius; NaN when the corners differ, which `box_paint.corners` then holds.
    pub(crate) radius: f32,
    pub opacity: f32,
    pub(crate) box_paint: Cold<VisualBox>,
    pub(crate) cold: Cold<VisualCold>,
}

impl Visual {
    #[inline]
    pub(crate) fn cold_mut(&mut self) -> &mut VisualCold {
        &mut self.cold
    }

    #[inline]
    pub(crate) fn box_paint_mut(&mut self) -> &mut VisualBox {
        &mut self.box_paint
    }

    /// The corner radii `[tl, tr, br, bl]`.
    #[inline]
    pub(crate) fn radii(&self) -> [f32; 4] {
        if self.radius.is_nan() { self.box_paint.corners } else { [self.radius; 4] }
    }

    /// Sets the corner radii, inline when they're all the same.
    #[inline]
    pub(crate) fn set_radii(&mut self, r: [f32; 4]) {
        if r == [r[0]; 4] {
            self.radius = r[0];
        } else {
            self.radius = f32::NAN;
            self.box_paint_mut().corners = r;
        }
    }

    #[inline]
    pub(crate) fn border(&self) -> Color {
        self.box_paint.border
    }

    #[inline]
    pub(crate) fn border_width(&self) -> f32 {
        self.box_paint.border_width
    }

    #[inline]
    pub(crate) fn hover(&self) -> Color {
        self.box_paint.hover
    }

    #[inline]
    pub(crate) fn press(&self) -> Color {
        self.box_paint.press
    }

    /// Sets the hover colour, allocating `box_paint` only for one that isn't the default.
    #[inline]
    pub(crate) fn set_hover(&mut self, c: Color) {
        if c != Color::TRANSPARENT || !self.box_paint.is_empty() {
            self.box_paint_mut().hover = c;
        }
    }

    /// Sets the press colour, allocating `box_paint` only for one that isn't the default.
    #[inline]
    pub(crate) fn set_press(&mut self, c: Color) {
        if c != Color::TRANSPARENT || !self.box_paint.is_empty() {
            self.box_paint_mut().press = c;
        }
    }

    /// Sets the border's colour alone, allocating `box_paint` only for a change.
    #[inline]
    pub(crate) fn set_border_color(&mut self, c: Color) {
        if c != self.box_paint.border {
            self.box_paint_mut().border = c;
        }
    }

    /// Sets the border, allocating `box_paint` only for one that isn't the default.
    #[inline]
    pub(crate) fn set_border(&mut self, width: f32, c: Color) {
        if width != 0.0 || c != Color::TRANSPARENT || !self.box_paint.is_empty() {
            let b = self.box_paint_mut();
            b.border_width = width;
            b.border = c;
        }
    }

    /// Composite [`BlendMode`](crate::BlendMode) configured via [`El::blend_mode`](crate::El::blend_mode).
    #[inline]
    pub(crate) fn blend_mode(&self) -> crate::blend_mode::BlendMode {
        self.cold.get().map_or(crate::blend_mode::BlendMode::Normal, |c| c.blend_mode)
    }

    /// Resolves the composed 5×4 sRGB colour matrix for this element (`own` applied first, then
    /// `inherited`), returning `None` when the result is identity.
    #[inline]
    pub(crate) fn resolve_color_matrix(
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
    pub(crate) fn resolve_screen_units(&self, inherited: crate::el::ScreenScale) -> crate::el::ScreenScale {
        match self.cold.get() {
            Some(c) => c.screen_units.resolve(inherited),
            None => inherited,
        }
    }

    #[inline]
    pub(crate) fn has_shape(&self) -> bool {
        self.cold.get().is_some_and(|c| c.shape.is_some() || c.shape_builder.is_some())
    }

    pub(crate) fn resolve_shape(&self, size: [f32; 2], scale: f32, mode: PassiveShapeMode) -> Option<Rc<Shape>> {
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
        Visual { fill: Color::TRANSPARENT, radius: 0.0, opacity: 1.0, box_paint: Cold::NONE, cold: Cold::NONE }
    }
}

/// `Visual`'s flags, one bit each, kept beside it on `El` and `Node`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VisualFlags(u8);

impl VisualFlags {
    /// Rectangular native input region for overlays using `OverlayInput::Regions`.
    pub(crate) const HIT: u8 = 1;
    /// Corners follow Apple's continuous curve instead of circular arcs (`El::continuous_corners`).
    pub(crate) const CONTINUOUS_CORNERS: u8 = 1 << 1;
    /// Composites with `Blend::PlusLighter` (`El::plus_lighter`).
    pub(crate) const PLUS_LIGHTER: u8 = 1 << 2;
    /// Tracks hover for its descendants' `group_*` styles even without a hover colour. Any
    /// element with a hover colour is a group too.
    pub(crate) const HOVER_GROUP: u8 = 1 << 3;
    /// Rasterize this subtree once into an offscreen texture when settled (`El::cache`).
    pub(crate) const CACHE: u8 = 1 << 4;
    /// `El::raise`: paints and takes input above the rest of the window.
    pub(crate) const RAISE: u8 = 1 << 5;
    /// `El::pixel_snap(false)`: this subtree paints at its exact fractional rects.
    pub(crate) const NO_PIXEL_SNAP: u8 = 1 << 6;
    /// `El::ride_trailing`: x holds against the parent's trailing edge while its width moves.
    pub(crate) const RIDE_TRAILING: u8 = 1 << 7;

    #[inline(always)]
    pub(crate) fn set(&mut self, bit: u8, on: bool) {
        if on { self.0 |= bit } else { self.0 &= !bit }
    }

    #[inline(always)]
    pub(crate) fn hit(self) -> bool { self.0 & Self::HIT != 0 }
    #[inline(always)]
    pub(crate) fn continuous_corners(self) -> bool { self.0 & Self::CONTINUOUS_CORNERS != 0 }
    #[inline(always)]
    pub(crate) fn blend(self) -> crate::render::Blend {
        if self.0 & Self::PLUS_LIGHTER != 0 { crate::render::Blend::PlusLighter } else { crate::render::Blend::SourceOver }
    }
    #[inline(always)]
    pub(crate) fn hover_group(self) -> bool { self.0 & Self::HOVER_GROUP != 0 }
    #[inline(always)]
    pub(crate) fn cache(self) -> bool { self.0 & Self::CACHE != 0 }
    #[inline(always)]
    pub(crate) fn raise(self) -> bool { self.0 & Self::RAISE != 0 }
    #[inline(always)]
    pub(crate) fn no_pixel_snap(self) -> bool { self.0 & Self::NO_PIXEL_SNAP != 0 }
    #[inline(always)]
    pub(crate) fn ride_trailing(self) -> bool { self.0 & Self::RIDE_TRAILING != 0 }
}

impl Visual {
    /// Whether hover on this element paints a fill, border, corner radius or brightness state of
    /// its own (`El::hover`, `El::hover_fill`, `El::hover_border`, `El::hover_radius`, or
    /// `El::hover_brightness`).
    #[inline]
    pub(crate) fn tracks_hover_paint(&self) -> bool {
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
    pub(crate) fn tracks_hover_scale(&self) -> bool {
        self.cold.get().is_some_and(|c| c.hover_scale.is_some() || c.group_scale.is_some())
    }

    /// Positive uniform scale factor from `El::scale_xy(k, k)` (when no skew/matrix is set),
    /// or `1.0` otherwise.
    #[inline]
    pub(crate) fn uniform_scale_xy(&self) -> f32 {
        self.cold.get()
            .and_then(|c| c.affine.as_deref())
            .and_then(SubtreeTransform::uniform_positive_scale)
            .unwrap_or(1.0)
    }

    /// True when any non-identity `El::scale_xy`, `El::skew_xy`, or `El::transform_matrix` is set.
    #[inline]
    pub(crate) fn has_affine(&self) -> bool {
        self.cold.get().is_some_and(|c| c.affine.is_some())
    }

    /// Cold affine transform when it requires an isolated affine layer (non-uniform/signed/zero
    /// `scale_xy`, non-zero `skew_xy`, or non-identity `transform_matrix`).
    #[inline]
    pub(crate) fn layer_affine(&self) -> Option<&SubtreeTransform> {
        self.cold.get().and_then(|c| c.affine.as_deref()).filter(|a| a.needs_layer())
    }

    /// True when this element requires an isolated affine layer (excluding crisp uniform `scale_xy`).
    #[inline]
    pub(crate) fn has_layer_affine(&self) -> bool {
        self.layer_affine().is_some()
    }

    /// Effective perspective distance in logical points for `El::rotate_y` / `El::live_rotate_y`
    /// (defaulting to `1000.0` pt when unset, non-positive, or non-finite).
    #[inline]
    pub(crate) fn perspective_pt(&self) -> f32 {
        self.cold.get()
            .map(|c| c.perspective)
            .filter(|&d| d.is_finite() && d > 0.0)
            .unwrap_or(DEFAULT_PERSPECTIVE_PT)
    }

    /// Whether a press on it shows (`El::press`, `El::press_color`, `El::press_fill`,
    /// `El::press_border`, or `El::press_brightness`).
    #[inline]
    pub(crate) fn tracks_press(&self) -> bool {
        self.press().a > 0.0
            || self.cold.get().is_some_and(|c| c.press_color.is_some() || c.press_fill.is_some() || c.press_border.is_some() || c.press_brightness.is_some())
    }
}
