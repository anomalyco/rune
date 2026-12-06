//! `Visual`: hot inline paint fields on `El` and `Node`, with rarely set extras behind `Cold`.
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

use rune_motion::{Anim, Transition};

use crate::cold::{Cold, Empty};
use crate::color::Color;
use crate::el::{Outline, RadialGradient, Shadow};
use crate::shape::Shape;
use crate::text::Icon;

/// Paint-time pixel-snapping containment mode (`El::paint_contained` / `El::paint_contained_self`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PaintContain {
    /// Snap children against an explicit window-point origin (`El::paint_contained`).
    Origin([f32; 2]),
    /// Snap this element and its subtree rigidly against its own window-point origin
    /// (`El::paint_contained_self`).
    SelfOrigin,
}

/// How passive revisioned shapes (`El::shape_with_rev`) sample their revision cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PassiveShapeMode {
    /// Main window paint pass: sample the current revision cell and recycle `cached` in place;
    /// `finish_paint_frame` advances `last_painted_rev`.
    #[default]
    Live,
    /// Quiet/speculative idle comparison: hold the last live-painted revision (falling back to the
    /// current cell if never painted) so a pending bump never turns an `Unchanged` frame into `Drawn`.
    Hold,
    /// Off-screen pass (HTML export, subtree capture, drag preview): sample the current revision
    /// cell (reusing `cached` on hit) without evicting a cached `last_painted_rev` entry or
    /// advancing `last_painted_rev`.
    Peek,
}

/// Paint-time [`Shape`] builder (`El::shape_with`, `El::shape_with_rev`, `canvas_with`), cached
/// per `(size, scale, rev)` so scrolling or unrelated repaints do not re-invoke the closure.
type ShapeCacheEntry = (([u32; 3], u64), Rc<Shape>);

pub(crate) struct ShapeBuilder {
    build: Box<dyn Fn([f32; 2], f32, Shape) -> Shape>,
    rev: Option<Rc<Cell<u64>>>,
    /// Last revision observed by a [`PassiveShapeMode::Live`] paint pass.
    last_painted_rev: Cell<Option<u64>>,
    cached: RefCell<Option<ShapeCacheEntry>>,
}

impl std::fmt::Debug for ShapeBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShapeBuilder(..)")
    }
}

impl ShapeBuilder {
    pub(crate) fn new(build: impl Fn([f32; 2], f32) -> Shape + 'static) -> Self {
        Self {
            build: Box::new(move |size, scale, _| build(size, scale)),
            rev: None,
            last_painted_rev: Cell::new(None),
            cached: RefCell::new(None),
        }
    }

    pub(crate) fn new_rev(
        rev: Rc<Cell<u64>>,
        build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static,
    ) -> Self {
        Self {
            build: Box::new(build),
            rev: Some(rev),
            last_painted_rev: Cell::new(None),
            cached: RefCell::new(None),
        }
    }

    #[inline]
    pub(crate) fn is_versioned(&self) -> bool {
        self.rev.is_some()
    }

    #[inline]
    pub(crate) fn effective_rev(&self, mode: PassiveShapeMode) -> u64 {
        let Some(cell) = &self.rev else { return 0 };
        match mode {
            PassiveShapeMode::Live | PassiveShapeMode::Peek => cell.get(),
            PassiveShapeMode::Hold => self.last_painted_rev.get().unwrap_or_else(|| cell.get()),
        }
    }

    #[inline]
    pub(crate) fn is_dirty(&self) -> bool {
        self.rev.as_ref().is_some_and(|cell| self.last_painted_rev.get() != Some(cell.get()))
    }

    #[inline]
    pub(crate) fn mark_live_painted(&self) {
        if let Some(cell) = &self.rev {
            self.last_painted_rev.set(Some(cell.get()));
        }
    }

    /// Carries `last_painted_rev` from `old` when a view rebuild swaps in a fresh builder bound
    /// to the same `Rc<Cell<u64>>`, so a quiet no-op rebuild does not drop the held revision.
    #[inline]
    pub(crate) fn carry_last_painted_from(&self, old: &Self) {
        if self.last_painted_rev.get().is_none()
            && let (Some(new_rev), Some(old_rev)) = (&self.rev, &old.rev)
            && Rc::ptr_eq(new_rev, old_rev)
        {
            self.last_painted_rev.set(old.last_painted_rev.get());
        }
    }

    /// Resolves the cached shape for `(size, scale, rev)`. Intentionally does **not** update
    /// `last_painted_rev` so off-screen passes (HTML export, drag preview, subtree snapshots)
    /// never clear the window's pending passive revision; `finish_paint_frame` is the sole writer.
    pub(crate) fn resolve(&self, size: [f32; 2], scale: f32, mode: PassiveShapeMode) -> Option<Rc<Shape>> {
        let rev = self.effective_rev(mode);
        let key = ([size[0].to_bits(), size[1].to_bits(), scale.to_bits()], rev);
        let (prev, preserve_cached) = {
            let mut cache = self.cached.borrow_mut();
            if let Some((k, sh)) = cache.as_ref()
                && *k == key
            {
                return (!sh.is_empty()).then(|| Rc::clone(sh));
            }
            // Off-screen Peek must not evict the cached last_painted_rev entry so a subsequent
            // quiet Hold comparison still hits rev's frozen geometry instead of rebuilding live data.
            let preserve = mode == PassiveShapeMode::Peek
                && cache.as_ref().is_some_and(|((_, cached_rev), _)| self.last_painted_rev.get() == Some(*cached_rev));
            if preserve { (None, true) } else { (cache.take(), false) }
        };
        // Borrow is dropped before invoking `self.build` (re-entrancy and unwind safe).
        // Recycle both the `Rc` box and `Vec<Op>` allocation when uniquely owned.
        let rc = match prev {
            Some((_, mut prev_rc)) => match Rc::get_mut(&mut prev_rc) {
                Some(sh_mut) => {
                    sh_mut.clear();
                    let recycled = std::mem::take(sh_mut);
                    *sh_mut = (self.build)(size, scale, recycled);
                    prev_rc
                }
                None => {
                    drop(prev_rc);
                    Rc::new((self.build)(size, scale, Shape::new()))
                }
            },
            None => Rc::new((self.build)(size, scale, Shape::new())),
        };
        let out = (!rc.is_empty()).then(|| Rc::clone(&rc));
        if !preserve_cached {
            *self.cached.borrow_mut() = Some((key, rc));
        }
        out
    }
}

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
    pub blur_motion: Option<Box<Anim>>,
    /// Soft clip of children to this rect: fade widths left, top, right, bottom. A negative
    /// width ramps linearly (`El::clip_fade_linear`).
    pub clip: Option<[f32; 4]>,
    /// Rounded clip of this element and its subtree, applied after subtree filters.
    pub clip_radius: Option<f32>,
    /// Per-corner clip radii override (`[tl, tr, br, bl]`, in points).
    pub(crate) clip_corners: Option<[f32; 4]>,
    /// `El::clip_in_scroll`: clamps this element's rounded clip mask along the scrolling axes of
    /// its nearest scroll viewport ancestor.
    pub(crate) clip_in_scroll: bool,
    /// Round holes through this element and its subtree (`El::cutout_circle`,
    /// `El::cutout_circles`): centre x and y from the element's top-left, and the radii clear
    /// within and whole from, in points.
    pub(crate) cutouts: Vec<[f32; 4]>,
    pub icon: Option<(&'static Icon, Color)>,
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
    /// `El::child_exit`: how children removed in a commit leave, in place of their own.
    pub(crate) child_exit: Option<Box<Transition>>,
    /// `El::child_exit_motion`: explicit exit curve override for children removed in a commit.
    pub(crate) child_exit_motion: Option<Box<Anim>>,
    /// `El::enter_delay`: seconds a new element holds its insertion effect before entering.
    pub(crate) enter_delay: f32,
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
    /// `El::brightness_motion`: curve override for `El::brightness` changes.
    pub(crate) brightness_motion: Option<Box<Anim>>,
    /// `El::paint_contained` / `El::paint_contained_self`: pixel-snapping containment mode.
    pub(crate) paint_contain: Option<PaintContain>,
    /// `El::motion_snaps`: while it moves, it and its subtree snap every frame.
    pub(crate) motion_snaps: bool,
    /// `El::hairline`: scales its thin axis by half around its midpoint at paint time, matching
    /// CSS `height: 1px; transform: scaleY(0.5)` across DPI scales.
    pub(crate) hairline: bool,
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
    /// Tangent of `El::slant`'s horizontal box lean (`tan(radians)`), positive leaning the top
    /// edge right; `0.0` is upright.
    pub(crate) slant: f32,
    /// App-defined tag a compositor reads per instance (`Runtime::marks`); 0 inherits the parent's.
    pub mark: u32,
    /// `El::mirror_in_rtl`: its icon flips left to right in a right-to-left element.
    pub(crate) mirror_rtl: bool,
    /// `El::paint_order`: where it paints among its siblings; 0 is tree order.
    pub(crate) paint_order: i16,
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
        blur_motion: None,
        clip: None,
        clip_radius: None,
        clip_corners: None,
        clip_in_scroll: false,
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
        child_exit: None,
        child_exit_motion: None,
        enter_delay: 0.0,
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
        brightness_motion: None,
        paint_contain: None,
        motion_snaps: false,
        hairline: false,
        growth_card: None,
        offset: [0.0; 2],
        paint_alpha: 1.0,
        layer_opacity: 1.0,
        blur: 0.0,
        rotate: 0.0,
        slant: 0.0,
        mark: 0,
        mirror_rtl: false,
        paint_order: 0,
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
    /// Whether hover on this element paints a fill, border or brightness state of its own
    /// (`El::hover`, `El::hover_fill`, `El::hover_border`, or `El::hover_brightness`).
    #[inline]
    pub(crate) fn tracks_hover_paint(&self) -> bool {
        self.hover().a > 0.0
            || self.cold.get().is_some_and(|c| c.hover_fill.is_some() || c.hover_border.is_some() || c.hover_brightness.is_some())
    }

    /// Whether a press on it shows (`El::press`, `El::press_color`, `El::press_fill`,
    /// `El::press_border`, or `El::press_brightness`).
    #[inline]
    pub(crate) fn tracks_press(&self) -> bool {
        self.press().a > 0.0
            || self.cold.get().is_some_and(|c| c.press_color.is_some() || c.press_fill.is_some() || c.press_border.is_some() || c.press_brightness.is_some())
    }
}
