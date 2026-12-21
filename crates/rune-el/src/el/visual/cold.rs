use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use rune_motion::{Anim, Transition};

use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::motion::FlightFit;
use crate::el::visuals::slot::{
    COLD_POOL_GAUGE, ColdRcPool, alloc_visual_rare_rc, clear_cold_rc_pool, park_cold_rc,
    pop_cold_rc, recycle_visual_rare_rc, trim_cold_rc_pool,
};
use crate::el::{LinearMask, Outline, RadialGradient, Shadow};
use crate::shape::Shape;
use crate::text::IconSource;

use super::{ClipAxes, PaintContain, ShapeBuilder, SubtreeTransform, Transform3d};

/// Common visual extras kept inline (`<= 128 B` on 64-bit) behind `Cold<VisualCold>` so icons,
/// clips, group-opacity elements, and hover/press fill overrides avoid allocating [`VisualRare`]
/// (`<= 144 B`). Rare fields auto-deref through `rare` with zero allocation on reads.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct VisualCold {
    #[doc(hidden)] pub rare: Cold<VisualRare>,
    pub icon: Option<(IconSource, Color)>,
    /// Soft clip of children to this rect: fade widths left, top, right, bottom. A negative
    /// width ramps linearly (`El::clip_fade_linear`).
    pub clip: Option<[f32; 4]>,
    /// `El::hover_fill`: replacement fill colour while hovered.
    #[doc(hidden)] pub hover_fill: Option<Color>,
    /// `El::press_fill`: replacement fill colour while pressed.
    #[doc(hidden)] pub press_fill: Option<Color>,
    /// Opacity factor (rest, hovered) following the nearest ancestor group's hover.
    pub group_opacity: Option<[f32; 2]>,
    /// Rounded clip of this element and its subtree, applied after subtree filters.
    pub clip_radius: Option<f32>,
    /// Axes constrained by `clip` (`Both` for `clip_soft`/`clip_fade`, `X` for `clip_x`/`clip_fade_x*`, `Y` for `clip_y`).
    #[doc(hidden)] pub clip_axes: ClipAxes,
    /// `El::clip_in_scroll`: clamps this element's rounded clip mask along the scrolling axes of
    /// its nearest scroll viewport ancestor.
    #[doc(hidden)] pub clip_in_scroll: bool,
    /// `El::clip_fade_while_moving`: applies `clip`'s soft fade ramps only while a descendant in
    /// this element's subtree animates `prop::OFFSET` or `prop::PRESENCE`.
    #[doc(hidden)] pub clip_fade_while_moving: bool,
    /// A scroll area's wrapper (`El::wrap_scroll_area`): rectangular clips and fades set on it
    /// go to its first child, the viewport, so what it draws beside that stays whole.
    #[doc(hidden)] pub clip_to_content: bool,
    /// The icon's colour came from `El::color`; without it the icon takes the window's
    /// foreground (`Cx::foreground`) when the view sets one.
    #[doc(hidden)] pub icon_inked: bool,
    /// A colour icon draws as its silhouette in the icon's colour (`El::icon_one_color`).
    #[doc(hidden)] pub icon_one_color: bool,
    /// `El::hover_alone`: while the pointer is on this element, the hover tracks of the
    /// elements it sits inside stay off.
    pub hover_alone: bool,
    /// `El::mirror_in_rtl`: its icon flips left to right in a right-to-left element.
    #[doc(hidden)] pub mirror_rtl: bool,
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

/// Common cold visual fields (`<= 144 B` on 64-bit; `160 B` with `Rc` header) kept behind
/// `VisualCold::rare` so elements with hover/press motion, box shadows, per-side or layout
/// borders, group colours, offsets, origins, layer opacity, icon rotations, or gradients avoid
/// allocating the ~968 B [`VisualRareExtra`] tail. Extra fields auto-deref through
/// `extra: Cold<VisualRareExtra>` with zero allocation on reads.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct VisualRare {
    #[doc(hidden)] pub extra: Cold<VisualRareExtra>,
    pub shadows: Vec<Shadow>,
    /// The hover track's enter and exit curves (default: snappy spring both ways).
    pub hover_motion: Option<Rc<(Anim, Anim)>>,
    /// The press tracks' down and up curves (default: instant down, snappy/pop up).
    #[doc(hidden)] pub press_motion: Option<Rc<(Anim, Anim)>>,
    /// Vertical linear gradient (top, bottom) painted over the fill, under hover/press overlays.
    pub gradient: Option<Box<[Color; 2]>>,
    /// Radial or angled linear gradient painted over the fill, under hover/press overlays.
    #[doc(hidden)] pub radial: Option<Box<RadialGradient>>,
    /// Per-side border widths `[top, right, bottom, left]` in points (`El::border_sides`).
    #[doc(hidden)] pub border_sides: Option<[f32; 4]>,
    /// Text or icon colour while the nearest ancestor group is hovered.
    pub group_color: Option<Color>,
    /// `El::origin`: the unit point scale and rotation pivot about; `None` is the centre.
    #[doc(hidden)] pub origin: Option<[f32; 2]>,
    /// `El::offset`: a visual shift in points.
    #[doc(hidden)] pub offset: [f32; 2],
    /// `El::layer_opacity`: static alpha its whole subtree composites at, as one layer.
    #[doc(hidden)] pub layer_opacity: f32,
    /// `El::icon_rotation`: the icon's turn in radians, clockwise.
    #[doc(hidden)] pub icon_turn: f32,
    /// Bit `k` set means `shadows[k]` is cast from this element's rendered alpha (`El::drop_shadow`).
    #[doc(hidden)] pub alpha_cast: u16,
    /// `El::motion_intent`: authored motion traits inherited by this subtree.
    #[doc(hidden)] pub motion_intent: crate::el::motion::MotionIntent,
    /// `El::paint_order`: where it paints among its siblings; 0 is tree order.
    #[doc(hidden)] pub paint_order: i16,
    /// True when `hover_motion` came from a theme/token default (`El::token_hover_motion`), so
    /// an enclosing `El::hover_motion_within` overrides it.
    #[doc(hidden)] pub hover_motion_default: bool,
    /// The border takes room in layout, snapped to device pixels (`El::border_layout`).
    #[doc(hidden)] pub border_layout: bool,
    /// Outer shadows leave this element's interior clear even with no fill (`El::shadow_outside`).
    #[doc(hidden)] pub shadow_outside: bool,
    /// `El::hover_group_pointer`: only the pointer lights this group, not keyboard focus in it.
    #[doc(hidden)] pub hover_pointer_only: bool,
    /// `El::pixel_snap_offset(false)`: skip paint-only `offset_delta_px` snapping on this
    /// element's `El::offset` while preserving `exact_off` for descendants.
    #[doc(hidden)] pub no_offset_snap: bool,
    /// `El::motion(Spring::NONE)` written on this element itself, not inherited or from a
    /// token: what that spring governs here lands at once by design.
    #[doc(hidden)] pub instant_motion: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VisualRare>() <= 144);

impl Deref for VisualRare {
    type Target = VisualRareExtra;
    #[inline(always)]
    fn deref(&self) -> &VisualRareExtra {
        &self.extra
    }
}

impl DerefMut for VisualRare {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut VisualRareExtra {
        &mut self.extra
    }
}

/// Rarely set visual effects, surfaces, raster images, effect slots, outlines, shapes, grids,
/// shaders, backdrop filters, blend modes, 3D/affine transforms, masks, and secondary motion
/// overrides stored behind `VisualRare::extra`.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct VisualRareExtra {
    #[cfg(feature = "media")]
    pub surface: Option<(rune_core::hosted_surface::HostedSurface, crate::SurfaceFit)>,
    /// Where a surface or `pixels_fit` image sits in the rect (`El::surface_anchor`, `El::surface_unscaled`).
    #[doc(hidden)] pub surface_place: crate::SurfacePlace,
    /// Bottom colour of a vertical border gradient whose top is `border` (`El::border_gradient`).
    pub border_bottom: Option<Color>,
    /// Angled multi-stop linear gradient border (`El::border_linear_gradient`).
    #[doc(hidden)] pub border_linear: Option<Box<RadialGradient>>,
    /// Dash and gap lengths of a dashed border, in points (`El::border_dash`).
    pub border_dash: Option<[f32; 2]>,
    /// Points into the dash pattern where it starts (`El::border_dash_phase`).
    pub border_dash_phase: f32,
    pub blur_motion: Option<Box<Anim>>,
    /// Per-corner clip radii override (`[tl, tr, br, bl]`, in points).
    #[doc(hidden)] pub clip_corners: Option<[f32; 4]>,
    /// Round holes through this element and its subtree (`El::cutout_circle`,
    /// `El::cutout_circles`): centre x and y from the element's top-left, and the radii clear
    /// within and whole from, in points.
    #[doc(hidden)] pub cutouts: Vec<[f32; 4]>,
    /// Per-element SVG `stroke-width` multiplier (`El::icon_stroke_scale`); default `1.0`.
    #[doc(hidden)] pub icon_stroke_scale: f32,
    /// Per-element animated SVG icon sampling rate (`El::icon_anim_fps`); default `30.0` Hz.
    #[doc(hidden)] pub icon_anim_rate: crate::AnimRate,
    /// Per-element animated SVG icon playback control (`El::icon_playback`); default `AUTO`.
    #[doc(hidden)] pub icon_playback: crate::AnimPlayback,
    pub offset_motion: Option<Box<Anim>>,
    pub outline: Option<Outline>,
    /// Vector strokes and fills in the element's own points, over the fill.
    pub shape: Option<Rc<Shape>>,
    /// Paint-time shape builder (`El::shape_with`, `canvas_with`), evaluated with laid-out size
    /// and device scale.
    #[doc(hidden)] pub shape_builder: Option<Rc<ShapeBuilder>>,
    /// A terminal's cell grid (`grid`), painted over the fill.
    #[doc(hidden)] pub grid: Option<Rc<crate::el::grid::Grid>>,
    /// Optional fill colour for opt-in rendering of `grid`'s caret (`El::grid_caret_color`).
    #[doc(hidden)] pub grid_caret_color: Option<Color>,
    /// Optional default ink colour set via `El::color` for `grid` rows without `GridRow::color`.
    #[doc(hidden)] pub grid_color: Option<Color>,
    /// Single-element wall-clock dot-cycle grid (`El::dot_cycle`).
    #[doc(hidden)] pub dot_cycle: Option<Box<crate::el::DotCycle>>,
    /// An RGBA image scaled into the element's rect, over the fill and shape.
    pub pixels: Option<crate::pixels::Pixels>,
    /// How `pixels` keeps its aspect ratio; `None` stretches it to the rect.
    pub pixels_fit: Option<crate::SurfaceFit>,
    /// Placed rect `[x, y, w, h]` in element-local points and wrap mode (`El::pixels_wrap`,
    /// `El::pixels_tile`); `None` uses `El::pixels` or `El::pixels_fit`.
    #[doc(hidden)] pub pixels_wrap: Option<([f32; 4], crate::PixelsWrap)>,
    /// Colour whose RGB and alpha tint `pixels`'s alpha mask (`El::pixels_tint`); `None` draws
    /// the image's own colours.
    #[doc(hidden)] pub pixels_tint: Option<Color>,
    /// Display-only web `<img>` URL and fit (`El::web_image`, `El::web_image_fit`).
    #[doc(hidden)] pub web_image: Option<Rc<crate::web_image::WebImage>>,
    /// Sampling filter for `pixels`, `native_surface`, and `web_image` (`El::image_filter`); `Linear` by default.
    #[doc(hidden)] pub image_filter: crate::ImageFilter,
    /// Opt-in image context menu (`El::image_menu`).
    #[doc(hidden)] pub image_menu: Option<Rc<crate::ImageMenu>>,
    /// An effect slot (`El::effect`).
    #[doc(hidden)] pub effect: Option<crate::el::effect::EffectSlot>,
    /// A custom per-element WGSL fragment shader (`El::shader`).
    #[doc(hidden)] pub shader: Option<Rc<crate::el::ElementShader>>,
    /// Backdrop blur standard deviation in points (`El::backdrop_blur`); 0 is off.
    #[doc(hidden)] pub backdrop_blur: f32,
    /// Optional 5×4 sRGB vibrancy colour matrix applied to the blurred backdrop sample.
    #[doc(hidden)] pub backdrop_color_matrix: Option<Box<crate::color_matrix::ColorMatrix>>,
    /// Hover curves for this element and the hover tracks below it without their own.
    #[doc(hidden)] pub hover_within: Option<Rc<(Anim, Anim)>>,
    /// `El::group_fill`: replacement fill colour while the nearest ancestor hover group is lit.
    #[doc(hidden)] pub group_fill: Option<Color>,
    /// `El::group_border`: replacement border colour while the nearest ancestor hover group is lit.
    #[doc(hidden)] pub group_border: Option<Color>,
    /// `El::hover_group_shared`: the key of the elements whose hover this group shares.
    #[doc(hidden)] pub hover_share: Option<Rc<str>>,
    /// `El::group_focus_within`: the key of the ancestor whose keyboard focus shows this
    /// element's group styles as its group's hover does.
    #[doc(hidden)] pub group_focus: Option<Rc<str>>,
    /// `El::group_motion`: this element's own enter and exit curves for its group styles.
    #[doc(hidden)] pub group_motion: Option<Rc<(Anim, Anim)>>,
    /// Optional app-supplied key mixed into the cached subtree's signature (`El::cache_key`).
    #[doc(hidden)] pub cache_key: Option<u64>,
    /// The curve `El::scale` changes on.
    #[doc(hidden)] pub scale_motion: Option<Box<Anim>>,
    /// The curve `El::rotate` changes on.
    #[doc(hidden)] pub rotate_motion: Option<Box<Anim>>,
    /// The curve `El::rotate_y` changes on.
    #[doc(hidden)] pub rotate_y_motion: Option<Box<Anim>>,
    /// The curve `El::rotate_x` changes on.
    #[doc(hidden)] pub rotate_x_motion: Option<Box<Anim>>,
    /// `El::child_exit`: how children removed in a commit leave, in place of their own.
    #[doc(hidden)] pub child_exit: Option<Box<Transition>>,
    /// `El::child_exit_motion`: explicit exit curve override for children removed in a commit.
    #[doc(hidden)] pub child_exit_motion: Option<Box<Anim>>,
    /// `El::child_exit_opacity_motion`: explicit exit effects curve override (`opacity` and `blur`)
    /// for children removed in a commit.
    #[doc(hidden)] pub child_exit_opacity_motion: Option<Box<Anim>>,
    /// `El::enter_delay`: seconds a new element holds its insertion effect before entering.
    #[doc(hidden)] pub enter_delay: f32,
    /// `El::exit_delay`: seconds a removed element holds at rest before its exit starts.
    #[doc(hidden)] pub exit_delay: f32,
    /// Child scale and alignment inside a matched flight.
    #[doc(hidden)] pub flight_fit: FlightFit,
    /// `El::matched_in_place`: a matched flight stays in its destination's paint order and layers.
    #[doc(hidden)] pub flight_in_place: bool,
    /// Initial destination fill for launches from this keyed source.
    #[doc(hidden)] pub launch_fill: Option<Color>,
    /// `El::hold_landing_width`: an animated width change lands its contents and slides them.
    #[doc(hidden)] pub hold_landing: bool,
    pub row_face: Option<&'static str>,
    #[doc(hidden)] pub adaptive_stream: Option<f32>,
    /// `El::press_color`: its text and icons' colour while a press on it is held.
    #[doc(hidden)] pub press_color: Option<Color>,
    /// `El::hover_border`: replacement border colour while hovered.
    #[doc(hidden)] pub hover_border: Option<Color>,
    /// `El::press_border`: replacement border colour while pressed.
    #[doc(hidden)] pub press_border: Option<Color>,
    /// `El::brightness`: sRGB brightness multiplier for this element and its subtree (default `1.0`).
    #[doc(hidden)] pub brightness: f32,
    /// `El::hover_brightness`: target brightness multiplier while hovered.
    #[doc(hidden)] pub hover_brightness: Option<f32>,
    /// `El::press_brightness`: target brightness multiplier while pressed.
    #[doc(hidden)] pub press_brightness: Option<f32>,
    /// `El::hover_scale`: target scale multiplier while hovered or keyboard-focused.
    #[doc(hidden)] pub hover_scale: Option<f32>,
    /// `El::group_scale`: target scale multiplier while the nearest ancestor hover group is lit.
    #[doc(hidden)] pub group_scale: Option<f32>,
    /// `El::hover_radius`: replacement uniform corner radius (in points) while hovered.
    #[doc(hidden)] pub hover_radius: Option<f32>,
    /// `El::group_radius`: replacement uniform corner radius (in points) while the nearest ancestor
    /// hover group is lit.
    #[doc(hidden)] pub group_radius: Option<f32>,
    /// `El::brightness_motion`: curve override for `El::brightness` changes.
    #[doc(hidden)] pub brightness_motion: Option<Box<Anim>>,
    /// Cold 5×4 sRGB colour-matrix filter for this element and its subtree (`El::color_matrix`,
    /// `grayscale`, `saturate`, `contrast`, `sepia`, `invert`, `hue_rotate`).
    #[doc(hidden)] pub color_matrix: Option<Box<crate::color_matrix::ColorMatrix>>,
    /// Explicit Smart Invert exemption (`El::ignores_invert_colors`); `None` exempts untinted
    /// raster images, video/native surfaces, and hosted native views automatically.
    #[doc(hidden)] pub ignores_invert_colors: Option<bool>,
    /// `El::blend_mode`: hardware-expressible composite blend mode (`Normal` adds zero layer cost).
    #[doc(hidden)] pub blend_mode: crate::blend_mode::BlendMode,
    /// `El::layer_filter`: sampling filter for transformed or isolated layer composites (`Linear` by default).
    #[doc(hidden)] pub layer_filter: crate::LayerFilter,
    /// `El::layer_mips`: opt-in mip-chain generation for transformed or isolated layers (`false` by default).
    #[doc(hidden)] pub layer_mips: bool,
    /// `El::paint_contained` / `El::paint_contained_self`: pixel-snapping containment mode.
    #[doc(hidden)] pub paint_contain: Option<PaintContain>,
    /// `El::motion_snaps`: while it moves, it and its subtree snap every frame.
    #[doc(hidden)] pub motion_snaps: bool,
    /// Spring both axes inside a growth row and wrap text at the presented width.
    #[doc(hidden)] pub reflow_motion: bool,
    /// Paint the same clusters between the old and new wraps on this frame spring.
    #[doc(hidden)] pub glide_wrap: bool,
    pub reflow_turn: Option<Box<[[crate::Spring; 2]; 2]>>,
    /// `El::hairline`: scales its thin axis by half around its midpoint at paint time, matching
    /// CSS `height: 1px; transform: scaleY(0.5)` across DPI scales.
    #[doc(hidden)] pub hairline: bool,
    /// `El::growth_card`: clamps a bordered card's painted bottom to its enclosing streaming row's
    /// presented bottom (`[inset_bottom_pt, min_h_pt]`) so its rounded bottom border stays intact
    /// while interior rows/lines grow smoothly inside it.
    #[doc(hidden)] pub growth_card: Option<[f32; 2]>,
    /// Static alpha of this element's own paint; never inherited or isolated.
    pub paint_alpha: f32,
    pub blur: f32,
    /// `El::rotate`, in radians clockwise.
    #[doc(hidden)] pub rotate: f32,
    /// `El::rotate_y`, in radians right-handed about the vertical axis through `origin`.
    #[doc(hidden)] pub rotate_y: f32,
    /// `El::rotate_x`, in radians about the horizontal axis through `origin`.
    #[doc(hidden)] pub rotate_x: f32,
    /// `El::perspective` distance in logical points (`0.0` means default `1000.0` pt).
    #[doc(hidden)] pub perspective: f32,
    /// Tangent of `El::slant`'s horizontal box lean (`tan(radians)`), positive leaning the top
    /// edge right; `0.0` is upright.
    #[doc(hidden)] pub slant: f32,
    /// Cold 2D affine subtree transform (`El::scale_xy`, `El::skew_xy`, `El::transform_matrix`).
    #[doc(hidden)] pub affine: Option<Box<SubtreeTransform>>,
    /// Cold 3D subtree transform (`El::rotate_3d`, `El::transform_4x4`).
    #[doc(hidden)] pub transform_3d: Option<Box<Transform3d>>,
    /// Cold linear-gradient alpha mask over the subtree (`El::mask_linear`, `mask_fade_x`, `mask_fade_y`).
    #[doc(hidden)] pub mask: Option<Box<LinearMask>>,
    /// Cold shutter motion-blur configuration (`El::motion_blur`, `live_motion_blur`).
    #[doc(hidden)] pub motion_blur: Option<Box<crate::el::motion::MotionBlur>>,
    /// App-defined tag a compositor reads per instance (`Runtime::marks`); 0 inherits the parent's.
    pub mark: u32,
    /// Per-element tri-state overrides for screen-unit scaling (`El::scale_mode`,
    /// `El::live_scale_screen`, `El::non_scaling_strokes`, `El::screen_text`).
    #[doc(hidden)] pub screen_units: crate::el::ScreenUnitOverride,
    /// `El::screen_box`: cancel inherited ancestor user scale while preserving this element's own
    /// scale so this box and its subtree draw, cull, and hit-test in screen units (not inherited).
    #[doc(hidden)] pub screen_box: bool,
    /// `El::occludes(false)`: omit this element's own painted surface from `Runtime::drawn_above`,
    /// `NativeViewDraw::occluders`, and in-app drag previews (not inherited).
    #[doc(hidden)] pub no_occlude: bool,
}

impl VisualCold {
    /// Whether this element carries a `NativeSurface` / video stream handle (`El::native_surface`,
    /// `El::video`). Always `false` when the `media` feature is disabled.
    #[inline(always)]
    #[doc(hidden)] pub fn has_surface(&self) -> bool {
        #[cfg(feature = "media")]
        { self.rare.get().and_then(|r| r.extra.get()).is_some_and(|e| e.surface.is_some()) }
        #[cfg(not(feature = "media"))]
        { false }
    }

    /// True when only finite, non-negative `clip_radius` and/or `clip_corners` are populated (plus
    /// optional layout-only `border_layout`, which paint ignores) and every other field across
    /// `VisualCold`, `VisualRare`, and `VisualRareExtra` holds its default.
    #[inline]
    #[doc(hidden)] pub fn is_clip_only(&self) -> bool {
        let Self {
            rare, icon, clip, hover_fill, press_fill, group_opacity, clip_radius, clip_axes,
            clip_in_scroll, clip_fade_while_moving, clip_to_content, icon_inked, icon_one_color,
            hover_alone, mirror_rtl,
        } = self;
        let inline_ok = (*clip_radius).is_none_or(|r| r.is_finite() && r >= 0.0)
            && icon.is_none() && clip.is_none() && hover_fill.is_none() && press_fill.is_none()
            && group_opacity.is_none() && *clip_axes == ClipAxes::Both && !*clip_in_scroll
            && !*clip_fade_while_moving && !*clip_to_content && !*icon_inked && !*icon_one_color
            && !*hover_alone && !*mirror_rtl;
        if !inline_ok { return false; }
        match rare.get() {
            None => clip_radius.is_some(),
            Some(r) => {
                let (rare_ok, has_corners) = r.is_clip_only();
                rare_ok && (clip_radius.is_some() || has_corners)
            }
        }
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
    #[doc(hidden)] pub fn shadow_is_alpha_cast(&self, slot: usize) -> bool {
        slot < 16 && (self.alpha_cast & (1u16 << slot)) != 0
    }

    #[cold]
    #[inline(never)]
    fn is_clip_only(&self) -> (bool, bool) {
        let Self {
            extra, shadows, hover_motion, press_motion, gradient, radial, border_sides,
            group_color, origin, offset, layer_opacity, icon_turn, alpha_cast, motion_intent,
            paint_order, hover_motion_default, border_layout: _, shadow_outside, hover_pointer_only,
            no_offset_snap, instant_motion,
        } = self;
        let ok = shadows.is_empty() && hover_motion.is_none() && press_motion.is_none()
            && gradient.is_none() && radial.is_none() && border_sides.is_none()
            && group_color.is_none() && origin.is_none() && *offset == [0.0; 2]
            && *layer_opacity == 1.0 && *icon_turn == 0.0 && *alpha_cast == 0
            && *motion_intent == crate::el::motion::MotionIntent::NONE && *paint_order == 0
            && !*hover_motion_default && !*shadow_outside
            && !*hover_pointer_only && !*no_offset_snap && !*instant_motion;
        if !ok { return (false, false); }
        extra.get().map_or((true, false), VisualRareExtra::is_clip_only)
    }

    /// Retained heap bytes owned directly by this `VisualRare` box (excluding its enclosing `Rc`
    /// header and any `VisualRareExtra` tail), used when callers deduplicate shared
    /// `Rc<VisualRareExtra>` separately.
    #[doc(hidden)] pub fn own_retained_bytes(&self) -> usize {
        let radial_bytes = self.radial.as_ref().map_or(0, |r| {
            std::mem::size_of::<RadialGradient>()
                .saturating_add(r.stops.len().saturating_mul(std::mem::size_of::<(f32, Color)>()))
        });
        std::mem::size_of::<Self>()
            .saturating_add(vec_cap_bytes(&self.shadows))
            .saturating_add(radial_bytes)
            .saturating_add(opt_box_bytes(&self.gradient))
    }

    /// Retained heap bytes owned by this `VisualRare` box and any populated `VisualRareExtra` tail
    /// (excluding `VisualRare`'s enclosing `Rc` header, including `VisualRareExtra`'s `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let extra_bytes = self
            .extra
            .get()
            .map_or(0, |e| rc_hdr.saturating_add(e.retained_bytes()));
        self.own_retained_bytes().saturating_add(extra_bytes)
    }
}

impl VisualRareExtra {
    #[cold]
    #[inline(never)]
    fn is_clip_only(&self) -> (bool, bool) {
        let Self {
            #[cfg(feature = "media")] surface,
            surface_place, border_bottom, border_linear, border_dash, border_dash_phase,
            blur_motion, clip_corners, cutouts, icon_stroke_scale, icon_anim_rate, icon_playback,
            offset_motion, outline, shape, shape_builder, grid, grid_caret_color, grid_color, dot_cycle,
            pixels, pixels_fit, pixels_wrap, pixels_tint, web_image, image_filter, image_menu,
            effect, shader, backdrop_blur, backdrop_color_matrix, hover_within, group_fill,
            group_border, hover_share, group_focus, group_motion, cache_key, scale_motion,
            rotate_motion, rotate_y_motion, rotate_x_motion, child_exit, child_exit_motion,
            child_exit_opacity_motion, enter_delay, exit_delay, flight_fit, flight_in_place,
            launch_fill, hold_landing, row_face, adaptive_stream, press_color, hover_border,
            press_border, brightness, hover_brightness, press_brightness, hover_scale, group_scale,
            hover_radius, group_radius, brightness_motion, color_matrix, ignores_invert_colors,
            blend_mode, layer_filter, layer_mips, paint_contain, motion_snaps, reflow_motion,
            glide_wrap, reflow_turn, hairline, growth_card, paint_alpha, blur, rotate, rotate_y,
            rotate_x, perspective, slant, affine, transform_3d, mask, motion_blur, mark,
            screen_units, screen_box, no_occlude,
        } = self;
        #[cfg(feature = "media")]
        let surface_ok = surface.is_none();
        #[cfg(not(feature = "media"))]
        let surface_ok = true;
        let ok = surface_ok
            && (*clip_corners).is_none_or(|cs| cs.iter().all(|c| c.is_finite() && *c >= 0.0))
            && *surface_place == crate::SurfacePlace::CENTRED && border_bottom.is_none()
            && border_linear.is_none() && border_dash.is_none() && *border_dash_phase == 0.0
            && blur_motion.is_none() && cutouts.is_empty() && *icon_stroke_scale == 1.0
            && *icon_anim_rate == crate::AnimRate::ICON_DEFAULT
            && *icon_playback == crate::AnimPlayback::AUTO && offset_motion.is_none()
            && outline.is_none() && shape.is_none() && shape_builder.is_none() && grid.is_none()
            && grid_caret_color.is_none() && grid_color.is_none() && dot_cycle.is_none()
            && pixels.is_none() && pixels_fit.is_none() && pixels_wrap.is_none()
            && pixels_tint.is_none() && web_image.is_none()
            && *image_filter == crate::ImageFilter::Linear && image_menu.is_none()
            && effect.is_none() && shader.is_none() && *backdrop_blur == 0.0
            && backdrop_color_matrix.is_none() && hover_within.is_none() && group_fill.is_none()
            && group_border.is_none() && hover_share.is_none() && group_focus.is_none()
            && group_motion.is_none() && cache_key.is_none() && scale_motion.is_none()
            && rotate_motion.is_none() && rotate_y_motion.is_none() && rotate_x_motion.is_none()
            && child_exit.is_none() && child_exit_motion.is_none()
            && child_exit_opacity_motion.is_none() && *enter_delay == 0.0 && *exit_delay == 0.0
            && *flight_fit == FlightFit::Cover && !*flight_in_place && launch_fill.is_none()
            && !*hold_landing && row_face.is_none() && adaptive_stream.is_none()
            && press_color.is_none() && hover_border.is_none() && press_border.is_none()
            && *brightness == 1.0 && hover_brightness.is_none() && press_brightness.is_none()
            && hover_scale.is_none() && group_scale.is_none() && hover_radius.is_none()
            && group_radius.is_none() && brightness_motion.is_none() && color_matrix.is_none()
            && ignores_invert_colors.is_none()
            && *blend_mode == crate::blend_mode::BlendMode::Normal
            && *layer_filter == crate::LayerFilter::Linear && !*layer_mips
            && paint_contain.is_none() && !*motion_snaps && !*reflow_motion && !*glide_wrap
            && reflow_turn.is_none() && !*hairline && growth_card.is_none() && *paint_alpha == 1.0
            && *blur == 0.0 && *rotate == 0.0 && *rotate_y == 0.0 && *rotate_x == 0.0
            && *perspective == 0.0 && *slant == 0.0 && affine.is_none() && transform_3d.is_none()
            && mask.is_none() && motion_blur.is_none() && *mark == 0
            && *screen_units == crate::el::ScreenUnitOverride::INHERIT && !*screen_box
            && !*no_occlude;
        (ok, clip_corners.is_some())
    }
    /// Retained heap bytes owned by this `VisualRareExtra` box (excluding the enclosing `Rc`
    /// header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let border_linear_bytes = self.border_linear.as_ref().map_or(0, |r| {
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
            .saturating_add(vec_cap_bytes(&self.cutouts))
            .saturating_add(opt_box_bytes(&self.blur_motion))
            .saturating_add(opt_box_bytes(&self.offset_motion))
            .saturating_add(border_linear_bytes)
            .saturating_add(shape_bytes)
            .saturating_add(builder_bytes)
            .saturating_add(grid_bytes)
            .saturating_add(opt_box_bytes(&self.dot_cycle))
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

/// Maximum recycled `Rc<VisualCold>` allocations retained in TLS (`<= 128 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot = `<= 152 B`, `<= 152 KiB` on 64-bit; drained to `0 B` on idle
/// `rest()`).
const MAX_VISUAL_COLD_POOL_LEN: usize = 1_024;

rune_core::tls::thread_local! {
    static VISUAL_COLD_POOL: RefCell<ColdRcPool<VisualCold>> =
        const { RefCell::new(ColdRcPool::new(&COLD_POOL_GAUGE)) };
}

fn clear_visual_cold_pool() {
    clear_cold_rc_pool(&VISUAL_COLD_POOL);
}

fn trim_visual_cold_pool() {
    trim_cold_rc_pool(&VISUAL_COLD_POOL);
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

    const RECYCLES: bool = true;

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> {
        pop_cold_rc(&VISUAL_COLD_POOL).unwrap_or_else(|| Rc::new(Self::EMPTY.clone()))
    }

    fn recycle_cold_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else {
            return;
        };
        *slot = Self::EMPTY.clone();
        park_cold_rc(
            &VISUAL_COLD_POOL,
            rc,
            MAX_VISUAL_COLD_POOL_LEN,
            clear_visual_cold_pool,
            trim_visual_cold_pool,
        );
    }

    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 {
            Self::recycle_cold_rc(rc);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

impl Empty for VisualRare {
    const EMPTY: &'static Self = &VisualRare {
        extra: Cold::NONE,
        shadows: Vec::new(),
        hover_motion: None,
        press_motion: None,
        gradient: None,
        radial: None,
        border_sides: None,
        group_color: None,
        origin: None,
        offset: [0.0; 2],
        layer_opacity: 1.0,
        icon_turn: 0.0,
        alpha_cast: 0,
        motion_intent: crate::el::motion::MotionIntent::NONE,
        paint_order: 0,
        hover_motion_default: false,
        border_layout: false,
        shadow_outside: false,
        hover_pointer_only: false,
        no_offset_snap: false,
        instant_motion: false,
    };

    const RECYCLES: bool = true;
    #[inline] fn alloc_cold_rc() -> Rc<Self> { alloc_visual_rare_rc() }
    #[inline] fn recycle_cold_rc(rc: Rc<Self>) { recycle_visual_rare_rc(rc); }
    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 { Self::recycle_cold_rc(rc); }
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

impl Empty for VisualRareExtra {
    const EMPTY: &'static Self = &VisualRareExtra {
        #[cfg(feature = "media")]
        surface: None,
        surface_place: crate::SurfacePlace::CENTRED,
        border_bottom: None,
        border_linear: None,
        border_dash: None,
        border_dash_phase: 0.0,
        blur_motion: None,
        clip_corners: None,
        cutouts: Vec::new(),
        icon_stroke_scale: 1.0,
        icon_anim_rate: crate::AnimRate::ICON_DEFAULT,
        icon_playback: crate::AnimPlayback::AUTO,
        offset_motion: None,
        outline: None,
        shape: None,
        shape_builder: None,
        grid: None,
        grid_caret_color: None,
        grid_color: None,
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
        hover_within: None,
        group_fill: None,
        group_border: None,
        hover_share: None,
        group_focus: None,
        group_motion: None,
        cache_key: None,
        scale_motion: None,
        rotate_motion: None,
        rotate_y_motion: None,
        rotate_x_motion: None,
        child_exit: None,
        child_exit_motion: None,
        child_exit_opacity_motion: None,
        enter_delay: 0.0,
        exit_delay: 0.0,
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
        layer_filter: crate::LayerFilter::Linear,
        layer_mips: false,
        paint_contain: None,
        motion_snaps: false,
        reflow_motion: false,
        glide_wrap: false,
        reflow_turn: None,
        hairline: false,
        growth_card: None,
        paint_alpha: 1.0,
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
        screen_units: crate::el::ScreenUnitOverride::INHERIT,
        screen_box: false,
        no_occlude: false,
    };

    #[cold]
    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) {
        drop(rc);
    }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use crate::el::visuals::slot::{COLD_POOL_TRIM_KEEP, cold_rc_pool_stats};

    #[test]
    fn visual_cold_recycles_pointer_and_resets_every_field() {
        clear_visual_cold_pool();

        let addr = {
            let mut c: Cold<VisualCold> = Cold::NONE;
            c.rare.cache_key = Some(42);
            c.clip = Some([1.0, 2.0, 3.0, 4.0]);
            c.hover_fill = Some(Color::WHITE);
            c.press_fill = Some(Color::WHITE);
            c.group_opacity = Some([0.5, 1.0]);
            c.clip_radius = Some(8.0);
            c.clip_axes = ClipAxes::X;
            c.clip_in_scroll = true;
            c.clip_fade_while_moving = true;
            c.clip_to_content = true;
            c.icon_inked = true;
            c.icon_one_color = true;
            c.hover_alone = true;
            c.mirror_rtl = true;
            std::ptr::from_ref(c.get().unwrap()).addr()
        };

        assert_eq!(cold_rc_pool_stats(&VISUAL_COLD_POOL).0, 1);

        let mut reused: Cold<VisualCold> = Cold::NONE;
        let r = &mut *reused;
        assert_eq!(std::ptr::from_ref(r).addr(), addr);
        assert!(r.rare.is_empty());
        assert!(r.icon.is_none());
        assert_eq!(r.clip, None);
        assert_eq!(r.hover_fill, None);
        assert_eq!(r.press_fill, None);
        assert_eq!(r.group_opacity, None);
        assert_eq!(r.clip_radius, None);
        assert_eq!(r.clip_axes, ClipAxes::Both);
        assert!(!r.clip_in_scroll);
        assert!(!r.clip_fade_while_moving);
        assert!(!r.clip_to_content);
        assert!(!r.icon_inked);
        assert!(!r.icon_one_color);
        assert!(!r.hover_alone);
        assert!(!r.mirror_rtl);

        drop(reused);
        clear_visual_cold_pool();
    }

    #[test]
    fn visual_cold_skips_shared_enforces_cap_and_drains_on_hooks() {
        clear_visual_cold_pool();

        let mut shared: Cold<VisualCold> = Cold::NONE;
        shared.clip_radius = Some(4.0);
        let clone = shared.clone();
        drop(shared);
        assert_eq!(cold_rc_pool_stats(&VISUAL_COLD_POOL).0, 0);
        assert_eq!(clone.clip_radius, Some(4.0));
        drop(clone);
        assert_eq!(cold_rc_pool_stats(&VISUAL_COLD_POOL).0, 1);
        clear_visual_cold_pool();

        let mut burst: Vec<Cold<VisualCold>> = Vec::with_capacity(MAX_VISUAL_COLD_POOL_LEN + 8);
        for _ in 0..(MAX_VISUAL_COLD_POOL_LEN + 8) {
            let mut c: Cold<VisualCold> = Cold::NONE;
            c.hover_alone = true;
            burst.push(c);
        }
        drop(burst);
        let (len, retained, lease) = cold_rc_pool_stats(&VISUAL_COLD_POOL);
        assert_eq!(len, MAX_VISUAL_COLD_POOL_LEN);
        #[cfg(target_pointer_width = "64")]
        assert!(retained <= 256 * 1024);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_trim_hooks();
        let (len, retained, lease) = cold_rc_pool_stats(&VISUAL_COLD_POOL);
        assert_eq!(len, COLD_POOL_TRIM_KEEP);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(cold_rc_pool_stats(&VISUAL_COLD_POOL), (0, 0, 0));
    }

    #[test]
    fn visual_rare_recycles_pointer_resets_fields_and_drains_on_hooks() {
        use crate::el::visuals::slot::{
            MAX_VISUAL_RARE_POOL_LEN, clear_visual_rare_pool, visual_rare_pool_stats,
        };
        clear_visual_rare_pool();

        let addr = {
            let mut r: Cold<VisualRare> = Cold::NONE;
            r.extra.cache_key = Some(9);
            r.shadows.push(Shadow::default());
            r.hover_motion = Some(Rc::new((Anim::INSTANT, Anim::INSTANT)));
            r.press_motion = Some(Rc::new((Anim::INSTANT, Anim::INSTANT)));
            r.gradient = Some(Box::new([Color::BLACK, Color::WHITE]));
            r.border_sides = Some([1.0, 2.0, 3.0, 4.0]);
            r.group_color = Some(Color::WHITE);
            r.origin = Some([0.25, 0.75]);
            r.offset = [3.0, 4.0];
            r.layer_opacity = 0.5;
            r.icon_turn = 1.0;
            r.alpha_cast = 3;
            r.motion_intent = crate::el::motion::MotionIntent::OVERSHOOT;
            r.paint_order = -2;
            r.hover_motion_default = true;
            r.border_layout = true;
            r.shadow_outside = true;
            r.hover_pointer_only = true;
            r.no_offset_snap = true;
            r.instant_motion = true;
            std::ptr::from_ref(r.get().unwrap()).addr()
        };
        assert_eq!(visual_rare_pool_stats().0, 1);

        let mut reused: Cold<VisualRare> = Cold::NONE;
        let r = &mut *reused;
        assert_eq!(std::ptr::from_ref(r).addr(), addr);
        assert!(r.extra.is_empty());
        assert!(r.shadows.is_empty());
        assert!(r.hover_motion.is_none());
        assert!(r.press_motion.is_none());
        assert!(r.gradient.is_none());
        assert!(r.radial.is_none());
        assert_eq!(r.border_sides, None);
        assert_eq!(r.group_color, None);
        assert_eq!(r.origin, None);
        assert_eq!(r.offset, [0.0; 2]);
        assert_eq!(r.layer_opacity, 1.0);
        assert_eq!(r.icon_turn, 0.0);
        assert_eq!(r.alpha_cast, 0);
        assert_eq!(r.motion_intent, crate::el::motion::MotionIntent::NONE);
        assert_eq!(r.paint_order, 0);
        assert!(!r.hover_motion_default);
        assert!(!r.border_layout);
        assert!(!r.shadow_outside);
        assert!(!r.hover_pointer_only);
        assert!(!r.no_offset_snap);
        assert!(!r.instant_motion);
        drop(reused);
        clear_visual_rare_pool();

        let mut shared: Cold<VisualRare> = Cold::NONE;
        shared.paint_order = 5;
        let clone = shared.clone();
        drop(shared);
        assert_eq!(visual_rare_pool_stats().0, 0);
        assert_eq!(clone.paint_order, 5);
        drop(clone);
        assert_eq!(visual_rare_pool_stats().0, 1);
        clear_visual_rare_pool();

        let mut burst: Vec<Cold<VisualRare>> = Vec::with_capacity(MAX_VISUAL_RARE_POOL_LEN + 8);
        for _ in 0..(MAX_VISUAL_RARE_POOL_LEN + 8) {
            let mut r: Cold<VisualRare> = Cold::NONE;
            r.paint_order = 1;
            burst.push(r);
        }
        drop(burst);
        let (len, retained, lease) = visual_rare_pool_stats();
        assert_eq!(len, MAX_VISUAL_RARE_POOL_LEN);
        #[cfg(target_pointer_width = "64")]
        assert!(retained <= 256 * 1024);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_trim_hooks();
        let (len, retained, lease) = visual_rare_pool_stats();
        assert_eq!(len, COLD_POOL_TRIM_KEEP);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(visual_rare_pool_stats(), (0, 0, 0));
    }

    #[test]
    fn visual_rare_split_keeps_hot_fields_compact_and_extra_unallocated() {
        const EMPTY_STOPS: &[(f32, Color)] = &[];
        #[cfg(target_pointer_width = "64")]
        {
            assert!(std::mem::size_of::<VisualCold>() <= 128);
            assert!(std::mem::size_of::<VisualRare>() <= 144);
            assert_eq!(std::mem::size_of::<Cold<VisualRare>>(), 8);
            assert_eq!(std::mem::size_of::<Cold<VisualRareExtra>>(), 8);
            assert_eq!(std::mem::size_of::<crate::el::Visual>(), 32);
            assert_eq!(std::mem::size_of::<crate::El>(), 160);
        }
        assert!(std::mem::size_of::<VisualRare>() * 4 < std::mem::size_of::<VisualRareExtra>());
        assert!(Cold::<VisualRare>::NONE.is_empty());
        assert!(Cold::<VisualRareExtra>::NONE.is_empty());
        assert!(VisualRare::EMPTY.extra.is_empty());
        assert!(VisualRare::EMPTY.shadows.is_empty());
        assert!(VisualRare::EMPTY.hover_motion.is_none());
        assert_eq!(VisualRare::EMPTY.offset, [0.0; 2]);
        assert_eq!(VisualRare::EMPTY.layer_opacity, 1.0);
        assert_eq!(VisualRare::EMPTY.icon_turn, 0.0);
        assert_eq!(VisualRare::EMPTY.paint_order, 0);
        assert_eq!(VisualRare::EMPTY.alpha_cast, 0);
        assert_eq!(VisualRareExtra::EMPTY.brightness, 1.0);
        assert_eq!(VisualRareExtra::EMPTY.paint_alpha, 1.0);
        assert_eq!(VisualRareExtra::EMPTY.icon_stroke_scale, 1.0);
        assert!(VisualRareExtra::EMPTY.outline.is_none());
        assert!(VisualRareExtra::EMPTY.pixels.is_none());
        assert!(VisualRareExtra::EMPTY.effect.is_none());

        // Reading `VisualRareExtra` fields via `Deref` allocates nothing.
        let plain = crate::el::el();
        assert!(plain.vis.cold.outline.is_none());
        assert!(plain.vis.cold.gradient.is_none());
        assert!(plain.vis.cold.offset_motion.is_none());
        assert_eq!(plain.vis.cold.backdrop_blur, 0.0);
        assert_eq!(plain.vis.cold.paint_alpha, 1.0);
        assert!(plain.vis.cold.is_empty());
        assert!(plain.vis.cold.rare_get().is_none());

        // Writing hot `VisualRare` fields plus no-op clearers keeps `VisualRareExtra` unallocated.
        let hot = crate::el::el()
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .shadow(2.0, 4.0, Color::WHITE)
            .shadow_outside()
            .border_sides([1.0, 0.0, 1.0, 0.0], Color::WHITE)
            .border_layout()
            .group_color(Color::WHITE)
            .hover_group_pointer()
            .offset(1.0, 2.0)
            .gradient(Color::BLACK, Color::WHITE)
            .origin(0.0, 0.0)
            .layer_opacity(0.5)
            .icon_rotation(0.25)
            .paint_order(3)
            .motion_intent(crate::el::motion::MotionIntent::OVERSHOOT)
            .linear_gradient(0.0, [(0.0, Color::BLACK), (1.0, Color::WHITE)])
            .pixel_snap_offset(false)
            .pixel_snap_offset(true)
            .border(1.0, Color::WHITE)
            .border_linear_gradient(0.0, 0.0, EMPTY_STOPS)
            .clip_rounded(4.0)
            .clear_mask()
            .clear_motion_blur()
            .motion_blur(crate::el::motion::MotionBlur::NONE)
            .backdrop_blur(0.0)
            .occludes(true)
            .screen_box(false)
            .layer_filter(crate::LayerFilter::Linear)
            .layer_mips(false)
            .blend_mode(crate::BlendMode::Normal)
            .blur(0.0)
            .rotate(0.0)
            .hover_scale(1.0);
        let rare = hot.vis.cold.rare_get().expect("hot fields allocate VisualRare");
        assert!(rare.extra.is_empty(), "hot writes and clearers must keep VisualRareExtra empty");
        assert!(hot.vis.cold.rare_extra_get().is_none());
        let rare_only_bytes = rare.retained_bytes();
        assert_eq!(rare_only_bytes, rare.own_retained_bytes());

        // `gradient` alone stays in `VisualRare`; `offset_motion` allocates `VisualRareExtra`.
        let grad_only = crate::el::el().gradient(Color::BLACK, Color::WHITE);
        assert!(grad_only.vis.cold.rare_get().is_some());
        assert!(grad_only.vis.cold.rare_extra_get().is_none());
        let offset_anim = crate::el::el().offset_motion(Anim::INSTANT);
        assert!(offset_anim.vis.cold.rare_extra_get().is_some());

        // Writing a tail field allocates `VisualRareExtra` and increases `retained_bytes`.
        let with_extra = hot.outline(1.0, 2.0, Color::WHITE);
        assert!(with_extra.vis.cold.rare_extra_get().is_some());
        let with_extra_rare = with_extra.vis.cold.rare_get().unwrap();
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        assert_eq!(
            with_extra_rare.retained_bytes(),
            with_extra_rare.own_retained_bytes() + rc_hdr + std::mem::size_of::<VisualRareExtra>(),
        );
        assert!(with_extra_rare.retained_bytes() > rare_only_bytes + std::mem::size_of::<VisualRareExtra>());

        // CoW-mutating a hot field detaches `VisualRare` while keeping `Rc<VisualRareExtra>` shared.
        let forked = with_extra.clone().offset(9.0, 10.0);
        let a_vc = with_extra.vis.cold.get().unwrap();
        let b_vc = forked.vis.cold.get().unwrap();
        assert!(!Cold::ptr_eq(&a_vc.rare, &b_vc.rare));
        assert_eq!(a_vc.rare.strong_count(), 1);
        assert_eq!(b_vc.rare.strong_count(), 1);
        assert!(Cold::ptr_eq(&a_vc.rare.extra, &b_vc.rare.extra));
        assert_eq!(a_vc.rare.extra.strong_count(), 2);
    }

    #[test]
    fn shared_visual_rare_extra_clearers_skip_cow_when_already_default() {
        const EMPTY_STOPS: &[(f32, Color)] = &[];
        // Direct clone: no-op clearers must not CoW-clone VisualExtra, VisualCold, VisualRare, or VisualRareExtra.
        let base = crate::el::el().outline(1.0, 2.0, Color::WHITE);
        let direct = base
            .clone()
            .clear_mask()
            .clear_motion_blur()
            .motion_blur(crate::el::motion::MotionBlur::NONE)
            .occludes(true)
            .screen_box(false)
            .backdrop_blur(0.0)
            .border(0.0, Color::TRANSPARENT)
            .border_sides([0.0; 4], Color::TRANSPARENT)
            .border_linear_gradient(0.0, 0.0, EMPTY_STOPS);
        assert!(crate::el::VisualColdSlot::extra_ptr_eq(&base.vis.cold, &direct.vis.cold));
        assert_eq!(base.vis.cold.extra_strong_count(), 2);
        drop(direct);

        // Distinct VisualRare sharing Rc<VisualRareExtra> (`strong_count == 2`): default-field clearers
        // and clip_rounded / border_sides / border writes must keep `VisualRareExtra` shared.
        let forked = base
            .clone()
            .offset(2.0, 3.0)
            .clear_mask()
            .clear_motion_blur()
            .motion_blur(crate::el::motion::MotionBlur::NONE)
            .occludes(true)
            .screen_box(false)
            .clip_rounded(6.0)
            .backdrop_blur(0.0)
            .border_sides([1.0, 0.0, 1.0, 0.0], Color::WHITE)
            .border(1.0, Color::WHITE)
            .border_sides([1.0; 4], Color::WHITE)
            .border_linear_gradient(0.0, 0.0, EMPTY_STOPS);
        let a_rare = base.vis.cold.rare_get().unwrap();
        let b_rare = forked.vis.cold.rare_get().unwrap();
        assert!(Cold::ptr_eq(&a_rare.extra, &b_rare.extra));
        assert_eq!(a_rare.extra.strong_count(), 2);
        assert!(b_rare.border_sides.is_none());

        // Re-applying the same `clip_rounded` radius on a direct clone must not CoW-clone
        // `VisualExtra` or `VisualCold`.
        let clipped = crate::el::el().clip_rounded(6.0);
        let same_clip = clipped.clone().clip_rounded(6.0);
        assert!(crate::el::VisualColdSlot::extra_ptr_eq(&clipped.vis.cold, &same_clip.vis.cold));
        assert!(crate::el::VisualColdSlot::cold_ptr_eq(&clipped.vis.cold, &same_clip.vis.cold));
        assert_eq!(clipped.vis.cold.extra_strong_count(), 2);

        // Non-default tail fields still detach and clear on the clone without mutating the original.
        let with_mask = crate::el::el().mask_fade_x(0.1, 0.1);
        let cleared = with_mask.clone().clear_mask();
        assert!(with_mask.vis.cold.mask.is_some());
        assert!(cleared.vis.cold.mask.is_none());
    }

    #[test]
    fn visual_cold_is_clip_only_rejects_every_other_field() {
        assert!(!VisualCold::EMPTY.is_clip_only());
        assert!(crate::el::el().clip_rounded(6.0).vis.cold.get().unwrap().is_clip_only());
        assert!(crate::el::el().clip_rounded(0.0).vis.cold.get().unwrap().is_clip_only());
        assert!(crate::el::el().border(1.0, Color::WHITE).clip_rounded(6.0).vis.cold.get().unwrap().is_clip_only());
        assert!(crate::el::el().border(0.5, Color::WHITE).border_layout().clip_rounded(6.0).vis.cold.get().unwrap().is_clip_only());
        assert!(!crate::el::el().border(0.5, Color::WHITE).border_layout().vis.cold.get().unwrap().is_clip_only());
        assert!(crate::el::el().clip_corners([5.5, 5.5, 0.0, 0.0]).vis.cold.get().unwrap().is_clip_only());

        let base = || {
            let mut c = VisualCold::EMPTY.clone();
            c.clip_radius = Some(6.0);
            c
        };
        let reject = |label: &str, f: fn(&mut VisualCold)| {
            let mut c = base();
            f(&mut c);
            assert!(!c.is_clip_only(), "expected is_clip_only() == false for {label}");
        };
        reject("clip_radius_nan", |c| c.clip_radius = Some(f32::NAN));
        reject("clip_radius_inf", |c| c.clip_radius = Some(f32::INFINITY));
        reject("clip_radius_neg", |c| c.clip_radius = Some(-1.0));
        reject("clip_corners_nan", |c| c.clip_corners = Some([f32::NAN, 0.0, 0.0, 0.0]));
        reject("clip_corners_neg", |c| c.clip_corners = Some([-0.5, 0.0, 0.0, 0.0]));
        reject("clip", |c| c.clip = Some([0.0; 4]));
        reject("clip_axes", |c| c.clip_axes = ClipAxes::X);
        reject("clip_in_scroll", |c| c.clip_in_scroll = true);
        reject("clip_fade_while_moving", |c| c.clip_fade_while_moving = true);
        reject("clip_to_content", |c| c.clip_to_content = true);
        reject("hover_fill", |c| c.hover_fill = Some(Color::WHITE));
        reject("press_fill", |c| c.press_fill = Some(Color::WHITE));
        reject("group_opacity", |c| c.group_opacity = Some([0.5, 1.0]));
        reject("icon_inked", |c| c.icon_inked = true);
        reject("icon_one_color", |c| c.icon_one_color = true);
        reject("hover_alone", |c| c.hover_alone = true);
        reject("mirror_rtl", |c| c.mirror_rtl = true);
        reject("layer_opacity", |c| c.layer_opacity = 0.5);
        reject("offset", |c| c.offset = [1.0, 0.0]);
        reject("origin", |c| c.origin = Some([0.0, 0.0]));
        reject("alpha_cast", |c| c.alpha_cast = 1);
        reject("paint_order", |c| c.paint_order = 1);
        reject("border_sides", |c| c.border_sides = Some([1.0; 4]));
        reject("shadow_outside", |c| c.shadow_outside = true);
        reject("hover_pointer_only", |c| c.hover_pointer_only = true);
        reject("no_offset_snap", |c| c.no_offset_snap = true);
        reject("instant_motion", |c| c.instant_motion = true);
        reject("hover_motion_default", |c| c.hover_motion_default = true);
        reject("group_color", |c| c.group_color = Some(Color::WHITE));
        reject("icon_turn", |c| c.icon_turn = 0.1);
        reject("motion_intent", |c| c.motion_intent = crate::el::motion::MotionIntent::OVERSHOOT);
        reject("blur", |c| c.blur = 2.0);
        reject("backdrop_blur", |c| c.backdrop_blur = 4.0);
        reject("paint_alpha", |c| c.paint_alpha = 0.5);
        reject("brightness", |c| c.brightness = 1.2);
        reject("rotate", |c| c.rotate = 0.25);
        reject("rotate_x", |c| c.rotate_x = 0.1);
        reject("rotate_y", |c| c.rotate_y = 0.1);
        reject("perspective", |c| c.perspective = 500.0);
        reject("slant", |c| c.slant = 0.1);
        reject("paint_contain", |c| c.paint_contain = Some(PaintContain::SelfOrigin));
        reject("blend_mode", |c| c.blend_mode = crate::blend_mode::BlendMode::Multiply);
        reject("layer_filter", |c| c.layer_filter = crate::LayerFilter::Nearest);
        reject("layer_mips", |c| c.layer_mips = true);
        reject("cutouts", |c| c.cutouts.push([4.0, 4.0, 1.0, 2.0]));
        reject("motion_snaps", |c| c.motion_snaps = true);
        reject("reflow_motion", |c| c.reflow_motion = true);
        reject("glide_wrap", |c| c.glide_wrap = true);
        reject("hairline", |c| c.hairline = true);
        reject("growth_card", |c| c.growth_card = Some([0.0, 10.0]));
        reject("mark", |c| c.mark = 1);
        reject("screen_box", |c| c.screen_box = true);
        reject("no_occlude", |c| c.no_occlude = true);
        reject("cache_key", |c| c.cache_key = Some(1));
        reject("ignores_invert_colors", |c| c.ignores_invert_colors = Some(true));
        reject("border_bottom", |c| c.border_bottom = Some(Color::WHITE));
        reject("border_dash", |c| c.border_dash = Some([2.0, 2.0]));
        reject("border_dash_phase", |c| c.border_dash_phase = 1.0);
        reject("enter_delay", |c| c.enter_delay = 0.1);
        reject("exit_delay", |c| c.exit_delay = 0.1);
        reject("flight_in_place", |c| c.flight_in_place = true);
        reject("hold_landing", |c| c.hold_landing = true);
        reject("icon_stroke_scale", |c| c.icon_stroke_scale = 2.0);
        reject("color_matrix", |c| c.color_matrix = Some(Box::new(crate::color_matrix::ColorMatrix::invert(1.0))));
        assert!(!crate::el::el().clip_rounded(6.0).shadow(1.0, 2.0, Color::WHITE).vis.cold.get().unwrap().is_clip_only());
        assert!(!crate::el::el().clip_rounded(6.0).mask_fade_x(0.1, 0.1).vis.cold.get().unwrap().is_clip_only());
        assert!(!crate::el::el().clip_rounded(6.0).outline(1.0, 2.0, Color::WHITE).vis.cold.get().unwrap().is_clip_only());
        assert!(!crate::el::el().clip_rounded(6.0).scale_xy(2.0, 1.0).vis.cold.get().unwrap().is_clip_only());
    }
}
