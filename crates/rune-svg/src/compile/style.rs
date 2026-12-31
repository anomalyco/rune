//! Inherited SVG presentation & CSS style state and property parsing.

mod cold;

use std::rc::Rc;

use crate::geom::{Cap, Join};

use crate::aaa::Rule;
use crate::blit::pixmap::BlendMode;
use crate::css::color::{PaintValue, parse_paint};
use crate::css::{PropId, ResolvedProps};
use crate::xml::Length;

use super::defs::parse_opacity;
use super::shapes::viewport_diag;

/// Compact 1-byte classification of SVG-namespace element names dispatched by `CompileEngine`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SvgTag {
    G,
    A,
    Svg,
    Symbol,
    Switch,
    Use,
    Path,
    Rect,
    Circle,
    Ellipse,
    Line,
    Polyline,
    Polygon,
    Image,
    Text,
    ForeignObject,
    Other,
}

impl SvgTag {
    #[inline]
    pub(super) fn from_name(name: &str) -> Self {
        match name {
            "g" => Self::G,
            "a" => Self::A,
            "svg" => Self::Svg,
            "symbol" => Self::Symbol,
            "switch" => Self::Switch,
            "use" => Self::Use,
            "path" => Self::Path,
            "rect" => Self::Rect,
            "circle" => Self::Circle,
            "ellipse" => Self::Ellipse,
            "line" => Self::Line,
            "polyline" => Self::Polyline,
            "polygon" => Self::Polygon,
            "image" => Self::Image,
            "text" => Self::Text,
            "foreignObject" => Self::ForeignObject,
            _ => Self::Other,
        }
    }

    #[inline]
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::G => "g",
            Self::A => "a",
            Self::Svg => "svg",
            Self::Symbol => "symbol",
            Self::Switch => "switch",
            Self::Use => "use",
            Self::Path => "path",
            Self::Rect => "rect",
            Self::Circle => "circle",
            Self::Ellipse => "ellipse",
            Self::Line => "line",
            Self::Polyline => "polyline",
            Self::Polygon => "polygon",
            Self::Image => "image",
            Self::Text => "text",
            Self::ForeignObject => "foreignObject",
            Self::Other => "",
        }
    }
}

/// Inherited SVG style carried down the iterative `WalkFrame` stack.
#[derive(Clone, Debug)]
pub(crate) struct InheritedStyle {
    pub(crate) color: [u8; 4],
    /// True while `color` has NOT been overridden by an ancestor SVG element (so `currentColor`
    /// stays symbolic `Paint::CurrentColor` for render-time theme re-tinting).
    pub(crate) color_is_root_default: bool,
    pub(crate) fill: PaintValue,
    pub(crate) fill_opacity: f32,
    pub(crate) fill_rule: Rule,
    pub(crate) stroke: PaintValue,
    pub(crate) stroke_opacity: f32,
    pub(crate) stroke_width: f32,
    pub(crate) stroke_linecap: Cap,
    pub(crate) stroke_linejoin: Join,
    pub(crate) stroke_miterlimit: f32,
    pub(crate) stroke_dasharray: Vec<f32>,
    pub(crate) stroke_dashoffset: f32,
    pub(crate) clip_rule: Rule,
    pub(crate) visible: bool,
    pub(crate) paint_order_stroke_first: bool,
    pub(crate) crisp_edges: bool,
    pub(crate) marker_start: Option<Box<str>>,
    pub(crate) marker_mid: Option<Box<str>>,
    pub(crate) marker_end: Option<Box<str>>,
    pub(crate) font_family: Box<str>,
    pub(crate) font_size: f32,
    pub(crate) font_weight: u16,
    pub(crate) font_italic: bool,
    pub(crate) text_anchor: TextAnchor,
    pub(crate) dominant_baseline: DominantBaseline,
    pub(crate) letter_spacing: f32,
    pub(crate) xml_space_preserve: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TextAnchor {
    #[default]
    Start,
    Middle,
    End,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DominantBaseline {
    #[default]
    Auto,
    Middle,
    Central,
    Hanging,
    TextBeforeEdge,
    TextAfterEdge,
    Ideographic,
    Alphabetic,
    Mathematical,
}

/// Non-inherited element-local visual properties computed from `props`.
#[derive(Clone, Debug)]
pub(crate) struct LocalProps {
    pub(crate) opacity: f32,
    pub(crate) blend_mode: BlendMode,
    pub(crate) display_none: bool,
    pub(crate) non_scaling_stroke: bool,
    pub(crate) clip_path_id: Option<Box<str>>,
    pub(crate) mask_id: Option<Box<str>>,
    pub(crate) filter_raw: Option<Box<str>>,
}

impl Default for LocalProps {
    #[inline]
    fn default() -> Self {
        Self {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            display_none: false,
            non_scaling_stroke: false,
            clip_path_id: None,
            mask_id: None,
            filter_raw: None,
        }
    }
}

impl LocalProps {
    /// Returns `true` when every field equals [`LocalProps::default`], so omitting
    /// `parent_local` (`None`) is indistinguishable from passing `Some(self)`.
    #[inline]
    pub(super) fn is_default(&self) -> bool {
        self.opacity == 1.0
            && self.blend_mode == BlendMode::Normal
            && !self.display_none
            && !self.non_scaling_stroke
            && self.clip_path_id.is_none()
            && self.mask_id.is_none()
            && self.filter_raw.is_none()
    }

    /// Wraps non-default local properties once in `Rc` for sharing across direct children.
    #[inline]
    pub(super) fn into_parent_rc(self) -> Option<Rc<Self>> {
        if self.is_default() {
            None
        } else {
            Some(Rc::new(self))
        }
    }
}

impl InheritedStyle {
    pub(crate) fn root(current_color: [u8; 4]) -> Self {
        Self {
            color: current_color,
            color_is_root_default: true,
            fill: PaintValue::Color([0, 0, 0, 255]),
            fill_opacity: 1.0,
            fill_rule: Rule::NonZero,
            stroke: PaintValue::None,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            stroke_linecap: Cap::Butt,
            stroke_linejoin: Join::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: Vec::new(),
            stroke_dashoffset: 0.0,
            clip_rule: Rule::NonZero,
            visible: true,
            paint_order_stroke_first: false,
            crisp_edges: false,
            marker_start: None,
            marker_mid: None,
            marker_end: None,
            font_family: "".into(),
            font_size: 12.0,
            font_weight: 400,
            font_italic: false,
            text_anchor: TextAnchor::Start,
            dominant_baseline: DominantBaseline::Auto,
            letter_spacing: 0.0,
            xml_space_preserve: false,
        }
    }

    /// Copy-on-write variant of [`Self::apply_props`] for shared `Rc<InheritedStyle>` frames.
    ///
    /// Calls `Rc::make_mut` only when `props` contains at least one inherited property; empty
    /// masks return `LocalProps::default()`, and local-only or ignored masks update only the
    /// returned `LocalProps`.
    pub(super) fn apply_props_cow(
        style: &mut Rc<Self>,
        props: &ResolvedProps<'_>,
        parent_local: Option<&LocalProps>,
        vp: [f32; 2],
    ) -> LocalProps {
        const LOCAL_MASK: u64 = PropId::Opacity.bit()
            | PropId::MixBlendMode.bit()
            | PropId::Display.bit()
            | PropId::VectorEffect.bit()
            | PropId::ClipPath.bit()
            | PropId::Mask.bit()
            | PropId::Filter.bit();
        const IGNORED_MASK: u64 = PropId::Isolation.bit()
            | PropId::MaskType.bit()
            | PropId::StopColor.bit()
            | PropId::StopOpacity.bit()
            | PropId::FloodColor.bit()
            | PropId::FloodOpacity.bit()
            | PropId::WordSpacing.bit()
            | PropId::ColorInterpolationFilters.bit()
            | PropId::Overflow.bit()
            | crate::css::ANIM_PROP_MASK;

        let m = props.mask();
        if m == 0 {
            return LocalProps::default();
        }
        if m & !(LOCAL_MASK | IGNORED_MASK) != 0 {
            return Rc::make_mut(style).apply_props(props, parent_local, vp);
        }
        let mut local = LocalProps::default();
        let mut local_bits = m & LOCAL_MASK;
        while local_bits != 0 {
            let bit = local_bits.trailing_zeros() as u8;
            local_bits &= local_bits - 1;
            let id = PropId::from_index(bit);
            let Some(v) = props.get(id) else {
                continue;
            };
            let t = v.trim();
            match id {
                PropId::Opacity => local.opacity = parse_local_opacity(t, parent_local),
                PropId::Display => local.display_none = t.eq_ignore_ascii_case("none"),
                _ => cold::apply_local_prop(id, t, parent_local, &mut local),
            }
        }
        local
    }

    /// Applies resolved CSS + presentation properties for one element, returning non-inherited local properties.
    ///
    /// Iterates only set bits in ascending [`PropId`] discriminant order, which guarantees
    /// `FontSize` precedes `StrokeWidth`/`StrokeDashoffset`/`LetterSpacing`, `Color` precedes
    /// `Fill`/`Stroke`, and `Marker` precedes `MarkerStart`/`MarkerMid`/`MarkerEnd`.
    #[inline(never)]
    pub(crate) fn apply_props(
        &mut self,
        props: &ResolvedProps<'_>,
        parent_local: Option<&LocalProps>,
        vp: [f32; 2],
    ) -> LocalProps {
        const DIAG_MASK: u64 = PropId::StrokeWidth.bit() | PropId::StrokeDashoffset.bit();

        let mut local = LocalProps::default();
        let mut m = props.mask();
        if m == 0 {
            return local;
        }
        let diag = if m & DIAG_MASK != 0 {
            viewport_diag(vp)
        } else {
            0.0
        };

        while m != 0 {
            let bit = m.trailing_zeros() as u8;
            m &= m - 1;
            let id = PropId::from_index(bit);
            let Some(v) = props.get(id) else {
                continue;
            };
            let t = v.trim();
            match id {
                PropId::Fill => apply_paint_prop(
                    t,
                    self.color,
                    self.color_is_root_default,
                    true,
                    &mut self.fill,
                ),
                PropId::FillOpacity => apply_opacity_prop(t, &mut self.fill_opacity),
                PropId::Stroke => apply_paint_prop(
                    t,
                    self.color,
                    self.color_is_root_default,
                    false,
                    &mut self.stroke,
                ),
                PropId::StrokeOpacity => apply_opacity_prop(t, &mut self.stroke_opacity),
                PropId::StrokeWidth => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.stroke_width = 1.0;
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Some(len) = Length::parse(t)
                    {
                        let w = len.resolve(diag, self.font_size);
                        if w.is_finite() && w >= 0.0 {
                            self.stroke_width = w;
                        }
                    }
                }
                PropId::Visibility => {
                    if t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("collapse") {
                        self.visible = false;
                    } else if t.eq_ignore_ascii_case("visible")
                        || t.eq_ignore_ascii_case("initial")
                    {
                        self.visible = true;
                    }
                }
                PropId::Opacity => local.opacity = parse_local_opacity(t, parent_local),
                PropId::Display => local.display_none = t.eq_ignore_ascii_case("none"),
                PropId::MixBlendMode
                | PropId::VectorEffect
                | PropId::ClipPath
                | PropId::Mask
                | PropId::Filter => cold::apply_local_prop(id, t, parent_local, &mut local),
                PropId::FontSize
                | PropId::Color
                | PropId::FillRule
                | PropId::ClipRule
                | PropId::StrokeLinecap
                | PropId::StrokeLinejoin
                | PropId::StrokeMiterlimit
                | PropId::StrokeDasharray
                | PropId::StrokeDashoffset
                | PropId::PaintOrder
                | PropId::ShapeRendering
                | PropId::Marker
                | PropId::MarkerStart
                | PropId::MarkerMid
                | PropId::MarkerEnd
                | PropId::FontFamily
                | PropId::FontWeight
                | PropId::FontStyle
                | PropId::TextAnchor
                | PropId::DominantBaseline
                | PropId::LetterSpacing => self.apply_cold_prop(id, t, diag),
                PropId::Isolation
                | PropId::MaskType
                | PropId::StopColor
                | PropId::StopOpacity
                | PropId::FloodColor
                | PropId::FloodOpacity
                | PropId::WordSpacing
                | PropId::ColorInterpolationFilters
                | PropId::Overflow => {}
                #[cfg(feature = "animated")]
                PropId::Transform
                | PropId::TransformOrigin
                | PropId::TransformBox
                | PropId::Animation
                | PropId::AnimationName
                | PropId::AnimationDuration
                | PropId::AnimationTimingFunction
                | PropId::AnimationDelay
                | PropId::AnimationIterationCount
                | PropId::AnimationDirection
                | PropId::AnimationFillMode
                | PropId::AnimationPlayState => {}
            }
        }
        local
    }
}

#[inline(never)]
fn parse_opacity_value(t: &str, default: f32) -> f32 {
    parse_opacity(t, default)
}

#[inline]
fn parse_local_opacity(t: &str, parent_local: Option<&LocalProps>) -> f32 {
    if t.eq_ignore_ascii_case("inherit") {
        parent_local.map_or(1.0, |p| p.opacity)
    } else {
        parse_opacity_value(t, 1.0)
    }
}

#[inline(never)]
fn apply_opacity_prop(t: &str, slot: &mut f32) {
    if t.eq_ignore_ascii_case("initial") {
        *slot = 1.0;
    } else if !t.eq_ignore_ascii_case("inherit") {
        *slot = parse_opacity_value(t, *slot);
    }
}

#[inline(never)]
fn apply_paint_prop(
    t: &str,
    color: [u8; 4],
    color_is_root_default: bool,
    initial_black: bool,
    slot: &mut PaintValue,
) {
    if t.eq_ignore_ascii_case("initial") {
        *slot = if initial_black {
            PaintValue::Color([0, 0, 0, 255])
        } else {
            PaintValue::None
        };
    } else if !t.eq_ignore_ascii_case("inherit")
        && let Some(p) = parse_paint(t, color, color_is_root_default)
    {
        *slot = p;
    }
}
