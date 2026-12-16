use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use rune_motion::{Anim, Transition};

use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::motion::FlightFit;
use crate::el::{LinearMask, Outline, RadialGradient, Shadow};
use crate::shape::Shape;
use crate::text::IconSource;

use super::{ClipAxes, PaintContain, ShapeBuilder, SubtreeTransform, Transform3d};

/// Common visual extras kept inline (`<= 128 B` on 64-bit) behind `Cold<VisualCold>` so icons,
/// clips, group-opacity elements, and hover/press fill overrides avoid allocating the ~600 B
/// [`VisualRare`] tail. Rare fields auto-deref through `rare` with zero allocation on reads.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct VisualCold {
    pub(crate) rare: Cold<VisualRare>,
    pub icon: Option<(IconSource, Color)>,
    /// Soft clip of children to this rect: fade widths left, top, right, bottom. A negative
    /// width ramps linearly (`El::clip_fade_linear`).
    pub clip: Option<[f32; 4]>,
    /// `El::hover_fill`: replacement fill colour while hovered.
    pub(crate) hover_fill: Option<Color>,
    /// `El::press_fill`: replacement fill colour while pressed.
    pub(crate) press_fill: Option<Color>,
    /// Opacity factor (rest, hovered) following the nearest ancestor group's hover.
    pub group_opacity: Option<[f32; 2]>,
    /// Rounded clip of this element and its subtree, applied after subtree filters.
    pub clip_radius: Option<f32>,
    /// Axes constrained by `clip` (`Both` for `clip_soft`/`clip_fade`, `X` for `clip_x`/`clip_fade_x*`, `Y` for `clip_y`).
    pub(crate) clip_axes: ClipAxes,
    /// `El::clip_in_scroll`: clamps this element's rounded clip mask along the scrolling axes of
    /// its nearest scroll viewport ancestor.
    pub(crate) clip_in_scroll: bool,
    /// `El::clip_fade_while_moving`: applies `clip`'s soft fade ramps only while a descendant in
    /// this element's subtree animates `prop::OFFSET` or `prop::PRESENCE`.
    pub(crate) clip_fade_while_moving: bool,
    /// A scroll area's wrapper (`El::wrap_scroll_area`): rectangular clips and fades set on it
    /// go to its first child, the viewport, so what it draws beside that stays whole.
    pub(crate) clip_to_content: bool,
    /// The icon's colour came from `El::color`; without it the icon takes the window's
    /// foreground (`Cx::foreground`) when the view sets one.
    pub(crate) icon_inked: bool,
    /// A colour icon draws as its silhouette in the icon's colour (`El::icon_one_color`).
    pub(crate) icon_one_color: bool,
    /// `El::hover_alone`: while the pointer is on this element, the hover tracks of the
    /// elements it sits inside stay off.
    pub hover_alone: bool,
    /// `El::mirror_in_rtl`: its icon flips left to right in a right-to-left element.
    pub(crate) mirror_rtl: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VisualCold>() <= 128);

impl Deref for VisualCold {
    type Target = VisualRare;
    #[inline(always)]
    fn deref(&self) -> &VisualRare {
        &self.rare
    }
}

impl DerefMut for VisualCold {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut VisualRare {
        &mut self.rare
    }
}

/// Rarely set visual effects, shadows, gradients, border extras, outlines, shapes, images, shaders,
/// backdrop filters, blend modes, and motion overrides stored behind `VisualCold::rare`.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct VisualRare {
    #[cfg(feature = "media")]
    pub surface: Option<(rune_core::hosted_surface::HostedSurface, crate::SurfaceFit)>,
    /// Where a surface or `pixels_fit` image sits in the rect (`El::surface_anchor`, `El::surface_unscaled`).
    pub(crate) surface_place: crate::SurfacePlace,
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
    /// Bit `k` set means `shadows[k]` is cast from this element's rendered alpha (`El::drop_shadow`).
    pub(crate) alpha_cast: u16,
    /// Outer shadows leave this element's interior clear even with no fill (`El::shadow_outside`).
    pub(crate) shadow_outside: bool,
    pub blur_motion: Option<Box<Anim>>,
    /// Per-corner clip radii override (`[tl, tr, br, bl]`, in points).
    pub(crate) clip_corners: Option<[f32; 4]>,
    /// Round holes through this element and its subtree (`El::cutout_circle`,
    /// `El::cutout_circles`): centre x and y from the element's top-left, and the radii clear
    /// within and whole from, in points.
    pub(crate) cutouts: Vec<[f32; 4]>,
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
    /// Text or icon colour while the nearest ancestor group is hovered.
    pub group_color: Option<Color>,
    /// `El::group_fill`: replacement fill colour while the nearest ancestor hover group is lit.
    pub(crate) group_fill: Option<Color>,
    /// `El::group_border`: replacement border colour while the nearest ancestor hover group is lit.
    pub(crate) group_border: Option<Color>,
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
    /// The curve `El::rotate_x` changes on.
    pub(crate) rotate_x_motion: Option<Box<Anim>>,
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
    /// Child scale and alignment inside a matched flight.
    pub(crate) flight_fit: FlightFit,
    /// `El::matched_in_place`: a matched flight stays in its destination's paint order and layers.
    pub(crate) flight_in_place: bool,
    /// Initial destination fill for launches from this keyed source.
    pub(crate) launch_fill: Option<Color>,
    /// `El::hold_landing_width`: an animated width change lands its contents and slides them.
    pub(crate) hold_landing: bool,
    pub(crate) row_face: Option<&'static str>,
    pub(crate) adaptive_stream: Option<f32>,
    /// `El::press_color`: its text and icons' colour while a press on it is held.
    pub(crate) press_color: Option<Color>,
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
    /// Explicit Smart Invert exemption (`El::ignores_invert_colors`); `None` exempts untinted
    /// raster images, video/native surfaces, and hosted native views automatically.
    pub(crate) ignores_invert_colors: Option<bool>,
    /// `El::blend_mode`: hardware-expressible composite blend mode (`Normal` adds zero layer cost).
    pub(crate) blend_mode: crate::blend_mode::BlendMode,
    /// `El::paint_contained` / `El::paint_contained_self`: pixel-snapping containment mode.
    pub(crate) paint_contain: Option<PaintContain>,
    /// `El::motion_snaps`: while it moves, it and its subtree snap every frame.
    pub(crate) motion_snaps: bool,
    /// Spring both axes inside a growth row and wrap text at the presented width.
    pub(crate) reflow_motion: bool,
    /// Paint the same clusters between the old and new wraps on this frame spring.
    pub(crate) glide_wrap: bool,
    pub(crate) reflow_turn: Option<Box<[[crate::Spring; 2]; 2]>>,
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
    /// `El::rotate_x`, in radians about the horizontal axis through `origin`.
    pub(crate) rotate_x: f32,
    /// `El::perspective` distance in logical points (`0.0` means default `1000.0` pt).
    pub(crate) perspective: f32,
    /// Tangent of `El::slant`'s horizontal box lean (`tan(radians)`), positive leaning the top
    /// edge right; `0.0` is upright.
    pub(crate) slant: f32,
    /// Cold 2D affine subtree transform (`El::scale_xy`, `El::skew_xy`, `El::transform_matrix`).
    pub(crate) affine: Option<Box<SubtreeTransform>>,
    /// Cold 3D subtree transform (`El::rotate_3d`, `El::transform_4x4`).
    pub(crate) transform_3d: Option<Box<Transform3d>>,
    /// Cold linear-gradient alpha mask over the subtree (`El::mask_linear`, `mask_fade_x`, `mask_fade_y`).
    pub(crate) mask: Option<Box<LinearMask>>,
    /// Cold shutter motion-blur configuration (`El::motion_blur`, `live_motion_blur`).
    pub(crate) motion_blur: Option<Box<crate::el::motion::MotionBlur>>,
    /// App-defined tag a compositor reads per instance (`Runtime::marks`); 0 inherits the parent's.
    pub mark: u32,
    /// `El::paint_order`: where it paints among its siblings; 0 is tree order.
    pub(crate) paint_order: i16,
    /// Per-element tri-state overrides for screen-unit scaling (`El::scale_mode`,
    /// `El::live_scale_screen`, `El::non_scaling_strokes`, `El::screen_text`).
    pub(crate) screen_units: crate::el::ScreenUnitOverride,
    /// `El::screen_box`: cancel inherited ancestor user scale while preserving this element's own
    /// scale so this box and its subtree draw, cull, and hit-test in screen units (not inherited).
    pub(crate) screen_box: bool,
}

impl VisualCold {
    /// Whether this element carries a `NativeSurface` / video stream handle (`El::native_surface`,
    /// `El::video`). Always `false` when the `media` feature is disabled.
    #[inline(always)]
    pub(crate) fn has_surface(&self) -> bool {
        #[cfg(feature = "media")]
        { self.rare.get().is_some_and(|r| r.surface.is_some()) }
        #[cfg(not(feature = "media"))]
        { false }
    }
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() { std::mem::size_of::<T>() } else { 0 }
}

impl VisualRare {
    /// Whether `shadows[slot]` is cast from this element's rendered alpha (`El::drop_shadow`).
    #[inline(always)]
    pub(crate) fn shadow_is_alpha_cast(&self, slot: usize) -> bool {
        slot < 16 && (self.alpha_cast & (1u16 << slot)) != 0
    }

    /// Retained heap bytes owned by this `VisualRare` box (excluding the enclosing `Rc` header).
    pub(crate) fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let radial_bytes = self.radial.as_ref().map_or(0, |r| {
            std::mem::size_of::<RadialGradient>()
                .saturating_add(r.stops.len().saturating_mul(std::mem::size_of::<(f32, Color)>()))
        });
        let mask_bytes = self.mask.as_ref().map_or(0, |m| {
            std::mem::size_of::<LinearMask>()
                .saturating_add(m.stops.len().saturating_mul(std::mem::size_of::<(f32, f32)>()))
        });
        let shape_bytes = self.shape.as_ref().map_or(0, |s| {
            rc_hdr
                .saturating_add(std::mem::size_of::<Shape>())
                .saturating_add(s.retained_bytes())
        });
        let builder_bytes = self
            .shape_builder
            .as_ref()
            .map_or(0, |sb| rc_hdr.saturating_add(sb.retained_bytes()));
        let grid_bytes = self
            .grid
            .as_ref()
            .map_or(0, |g| rc_hdr.saturating_add(g.retained_bytes()));
        std::mem::size_of::<Self>()
            .saturating_add(vec_cap_bytes(&self.shadows))
            .saturating_add(vec_cap_bytes(&self.cutouts))
            .saturating_add(opt_box_bytes(&self.blur_motion))
            .saturating_add(opt_box_bytes(&self.gradient))
            .saturating_add(radial_bytes)
            .saturating_add(shape_bytes)
            .saturating_add(builder_bytes)
            .saturating_add(grid_bytes)
            .saturating_add(opt_box_bytes(&self.dot_cycle))
            .saturating_add(opt_box_bytes(&self.offset_motion))
            .saturating_add(opt_box_bytes(&self.reflow_turn))
            .saturating_add(opt_box_bytes(&self.scale_motion))
            .saturating_add(opt_box_bytes(&self.rotate_motion))
            .saturating_add(opt_box_bytes(&self.rotate_y_motion))
            .saturating_add(opt_box_bytes(&self.rotate_x_motion))
            .saturating_add(opt_box_bytes(&self.child_exit))
            .saturating_add(opt_box_bytes(&self.child_exit_motion))
            .saturating_add(opt_box_bytes(&self.child_exit_opacity_motion))
            .saturating_add(opt_box_bytes(&self.brightness_motion))
            .saturating_add(opt_box_bytes(&self.backdrop_color_matrix))
            .saturating_add(opt_box_bytes(&self.color_matrix))
            .saturating_add(opt_box_bytes(&self.affine))
            .saturating_add(opt_box_bytes(&self.transform_3d))
            .saturating_add(mask_bytes)
            .saturating_add(opt_box_bytes(&self.motion_blur))
    }
}

impl Empty for VisualCold {
    const EMPTY: &'static Self = &VisualCold {
        rare: Cold::NONE,
        icon: None,
        clip: None,
        hover_fill: None,
        press_fill: None,
        group_opacity: None,
        clip_radius: None,
        clip_axes: ClipAxes::Both,
        clip_in_scroll: false,
        clip_fade_while_moving: false,
        clip_to_content: false,
        icon_inked: false,
        icon_one_color: false,
        hover_alone: false,
        mirror_rtl: false,
    };
}

impl Empty for VisualRare {
    const EMPTY: &'static Self = &VisualRare {
        #[cfg(feature = "media")]
        surface: None,
        surface_place: crate::SurfacePlace::CENTRED,
        border_bottom: None,
        border_sides: None,
        border_layout: false,
        border_dash: None,
        border_dash_phase: 0.0,
        shadows: Vec::new(),
        alpha_cast: 0,
        shadow_outside: false,
        blur_motion: None,
        clip_corners: None,
        cutouts: Vec::new(),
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
        group_color: None,
        group_fill: None,
        group_border: None,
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
        rotate_x_motion: None,
        child_exit: None,
        child_exit_motion: None,
        child_exit_opacity_motion: None,
        enter_delay: 0.0,
        exit_delay: 0.0,
        motion_intent: crate::el::motion::MotionIntent::NONE,
        instant_motion: false,
        flight_fit: FlightFit::Cover,
        flight_in_place: false,
        launch_fill: None,
        hold_landing: false,
        row_face: None,
        adaptive_stream: None,
        press_color: None,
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
        ignores_invert_colors: None,
        blend_mode: crate::blend_mode::BlendMode::Normal,
        paint_contain: None,
        motion_snaps: false,
        reflow_motion: false,
        glide_wrap: false,
        reflow_turn: None,
        hairline: false,
        no_offset_snap: false,
        growth_card: None,
        offset: [0.0; 2],
        paint_alpha: 1.0,
        layer_opacity: 1.0,
        blur: 0.0,
        rotate: 0.0,
        rotate_y: 0.0,
        rotate_x: 0.0,
        perspective: 0.0,
        slant: 0.0,
        affine: None,
        transform_3d: None,
        mask: None,
        motion_blur: None,
        mark: 0,
        paint_order: 0,
        screen_units: crate::el::ScreenUnitOverride::INHERIT,
        screen_box: false,
    };
}
