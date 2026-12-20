//! Inherited SVG presentation & CSS style state and property parsing.

use std::rc::Rc;

use crate::geom::{Cap, Join};

use crate::aaa::Rule;
use crate::blit::pixmap::BlendMode;
use crate::css::color::{PaintValue, parse_color, parse_paint, parse_url_ref};
use crate::css::{PropId, ResolvedProps};
use crate::xml::Length;

use super::defs::parse_opacity;
use super::shapes::{parse_number_list, viewport_diag};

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
            | PropId::Overflow.bit();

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
            apply_local_prop(id, v.trim(), parent_local, &mut local);
        }
        local
    }

    /// Applies resolved CSS + presentation properties for one element, returning non-inherited local properties.
    ///
    /// Iterates only set bits in ascending [`PropId`] discriminant order, which guarantees
    /// `FontSize` precedes `StrokeWidth`/`StrokeDashoffset`/`LetterSpacing`, `Color` precedes
    /// `Fill`/`Stroke`, and `Marker` precedes `MarkerStart`/`MarkerMid`/`MarkerEnd`.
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
                PropId::FontSize => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.font_size = 12.0;
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Some(len) = Length::parse(t)
                    {
                        let resolved = match len {
                            Length::Percent(p) => self.font_size * p,
                            _ => len.resolve(self.font_size, self.font_size),
                        };
                        if resolved.is_finite() && resolved > 0.0 {
                            self.font_size = resolved;
                        }
                    }
                }
                PropId::Color => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.color = [0, 0, 0, 255];
                        self.color_is_root_default = false;
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Some(c) = parse_color(t, self.color)
                    {
                        self.color = c;
                        self.color_is_root_default = false;
                    }
                }
                PropId::Fill => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.fill = PaintValue::Color([0, 0, 0, 255]);
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Some(p) = parse_paint(t, self.color, self.color_is_root_default)
                    {
                        self.fill = p;
                    }
                }
                PropId::FillOpacity => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.fill_opacity = 1.0;
                    } else if !t.eq_ignore_ascii_case("inherit") {
                        self.fill_opacity = parse_opacity(t, self.fill_opacity);
                    }
                }
                PropId::FillRule => {
                    if t.eq_ignore_ascii_case("evenodd") {
                        self.fill_rule = Rule::EvenOdd;
                    } else if t.eq_ignore_ascii_case("nonzero") || t.eq_ignore_ascii_case("initial")
                    {
                        self.fill_rule = Rule::NonZero;
                    }
                }
                PropId::ClipRule => {
                    if t.eq_ignore_ascii_case("evenodd") {
                        self.clip_rule = Rule::EvenOdd;
                    } else if t.eq_ignore_ascii_case("nonzero") || t.eq_ignore_ascii_case("initial")
                    {
                        self.clip_rule = Rule::NonZero;
                    }
                }
                PropId::Stroke => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.stroke = PaintValue::None;
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Some(p) = parse_paint(t, self.color, self.color_is_root_default)
                    {
                        self.stroke = p;
                    }
                }
                PropId::StrokeOpacity => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.stroke_opacity = 1.0;
                    } else if !t.eq_ignore_ascii_case("inherit") {
                        self.stroke_opacity = parse_opacity(t, self.stroke_opacity);
                    }
                }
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
                PropId::StrokeLinecap => {
                    if t.eq_ignore_ascii_case("round") {
                        self.stroke_linecap = Cap::Round;
                    } else if t.eq_ignore_ascii_case("square") {
                        self.stroke_linecap = Cap::Square;
                    } else if t.eq_ignore_ascii_case("butt") || t.eq_ignore_ascii_case("initial") {
                        self.stroke_linecap = Cap::Butt;
                    }
                }
                PropId::StrokeLinejoin => {
                    if t.eq_ignore_ascii_case("round") {
                        self.stroke_linejoin = Join::Round;
                    } else if t.eq_ignore_ascii_case("bevel") {
                        self.stroke_linejoin = Join::Bevel;
                    } else if t.eq_ignore_ascii_case("miter")
                        || t.eq_ignore_ascii_case("miter-clip")
                        || t.eq_ignore_ascii_case("initial")
                    {
                        self.stroke_linejoin = Join::Miter;
                    }
                }
                PropId::StrokeMiterlimit => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.stroke_miterlimit = 4.0;
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Ok(limit) = t.parse::<f32>()
                        && limit.is_finite()
                        && limit >= 1.0
                    {
                        self.stroke_miterlimit = limit;
                    }
                }
                PropId::StrokeDasharray => {
                    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("initial") {
                        self.stroke_dasharray.clear();
                    } else if !t.eq_ignore_ascii_case("inherit") {
                        let nums = parse_number_list(t);
                        if nums.iter().all(|&n| n >= 0.0 && n.is_finite())
                            && nums.iter().any(|&n| n > 0.0)
                        {
                            self.stroke_dasharray = nums;
                        } else {
                            self.stroke_dasharray.clear();
                        }
                    }
                }
                PropId::StrokeDashoffset => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.stroke_dashoffset = 0.0;
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Some(len) = Length::parse(t)
                    {
                        let off = len.resolve(diag, self.font_size);
                        if off.is_finite() {
                            self.stroke_dashoffset = off;
                        }
                    }
                }
                PropId::Visibility => {
                    if t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("collapse") {
                        self.visible = false;
                    } else if t.eq_ignore_ascii_case("visible") || t.eq_ignore_ascii_case("initial")
                    {
                        self.visible = true;
                    }
                }
                PropId::PaintOrder => {
                    if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial") {
                        self.paint_order_stroke_first = false;
                    } else if !t.eq_ignore_ascii_case("inherit") {
                        let mut stroke_pos = None;
                        let mut fill_pos = None;
                        for (idx, tok) in t.split_ascii_whitespace().enumerate() {
                            if tok.eq_ignore_ascii_case("stroke") && stroke_pos.is_none() {
                                stroke_pos = Some(idx);
                            } else if tok.eq_ignore_ascii_case("fill") && fill_pos.is_none() {
                                fill_pos = Some(idx);
                            }
                        }
                        self.paint_order_stroke_first = match (stroke_pos, fill_pos) {
                            (Some(s), Some(f)) => s < f,
                            (Some(_), None) => true,
                            _ => false,
                        };
                    }
                }
                PropId::ShapeRendering => {
                    if t.eq_ignore_ascii_case("crispEdges")
                        || t.eq_ignore_ascii_case("optimizeSpeed")
                    {
                        self.crisp_edges = true;
                    } else if !t.eq_ignore_ascii_case("inherit") {
                        self.crisp_edges = false;
                    }
                }
                PropId::Marker => {
                    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("initial") {
                        self.marker_start = None;
                        self.marker_mid = None;
                        self.marker_end = None;
                    } else if let Some(ref_id) = parse_url_ref(t) {
                        let b: Box<str> = ref_id.into();
                        self.marker_start = Some(b.clone());
                        self.marker_mid = Some(b.clone());
                        self.marker_end = Some(b);
                    }
                }
                PropId::MarkerStart => apply_marker_prop(t, &mut self.marker_start),
                PropId::MarkerMid => apply_marker_prop(t, &mut self.marker_mid),
                PropId::MarkerEnd => apply_marker_prop(t, &mut self.marker_end),
                PropId::FontFamily => {
                    if t.eq_ignore_ascii_case("initial") {
                        self.font_family = "".into();
                    } else if !t.eq_ignore_ascii_case("inherit") {
                        self.font_family = t.into();
                    }
                }
                PropId::FontWeight => {
                    if t.eq_ignore_ascii_case("bold") || t.eq_ignore_ascii_case("bolder") {
                        self.font_weight = 700;
                    } else if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial")
                    {
                        self.font_weight = 400;
                    } else if t.eq_ignore_ascii_case("lighter") {
                        self.font_weight = 300;
                    } else if let Ok(w) = t.parse::<u16>() {
                        self.font_weight = w.clamp(100, 900);
                    }
                }
                PropId::FontStyle => {
                    if t.eq_ignore_ascii_case("italic") || t.eq_ignore_ascii_case("oblique") {
                        self.font_italic = true;
                    } else if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial")
                    {
                        self.font_italic = false;
                    }
                }
                PropId::TextAnchor => {
                    if t.eq_ignore_ascii_case("middle") {
                        self.text_anchor = TextAnchor::Middle;
                    } else if t.eq_ignore_ascii_case("end") {
                        self.text_anchor = TextAnchor::End;
                    } else if t.eq_ignore_ascii_case("start") || t.eq_ignore_ascii_case("initial") {
                        self.text_anchor = TextAnchor::Start;
                    }
                }
                PropId::DominantBaseline => {
                    self.dominant_baseline = if t.eq_ignore_ascii_case("middle") {
                        DominantBaseline::Middle
                    } else if t.eq_ignore_ascii_case("central") {
                        DominantBaseline::Central
                    } else if t.eq_ignore_ascii_case("hanging") {
                        DominantBaseline::Hanging
                    } else if t.eq_ignore_ascii_case("text-before-edge") {
                        DominantBaseline::TextBeforeEdge
                    } else if t.eq_ignore_ascii_case("text-after-edge") {
                        DominantBaseline::TextAfterEdge
                    } else if t.eq_ignore_ascii_case("ideographic") {
                        DominantBaseline::Ideographic
                    } else if t.eq_ignore_ascii_case("alphabetic") {
                        DominantBaseline::Alphabetic
                    } else if t.eq_ignore_ascii_case("mathematical") {
                        DominantBaseline::Mathematical
                    } else if t.eq_ignore_ascii_case("inherit") {
                        self.dominant_baseline
                    } else {
                        DominantBaseline::Auto
                    };
                }
                PropId::LetterSpacing => {
                    if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial") {
                        self.letter_spacing = 0.0;
                    } else if !t.eq_ignore_ascii_case("inherit")
                        && let Some(len) = Length::parse(t)
                    {
                        let ls = len.resolve(self.font_size, self.font_size);
                        if ls.is_finite() {
                            self.letter_spacing = ls;
                        }
                    }
                }
                PropId::Opacity
                | PropId::MixBlendMode
                | PropId::Display
                | PropId::VectorEffect
                | PropId::ClipPath
                | PropId::Mask
                | PropId::Filter => apply_local_prop(id, t, parent_local, &mut local),
                PropId::Isolation
                | PropId::MaskType
                | PropId::StopColor
                | PropId::StopOpacity
                | PropId::FloodColor
                | PropId::FloodOpacity
                | PropId::WordSpacing
                | PropId::ColorInterpolationFilters
                | PropId::Overflow => {}
            }
        }
        local
    }
}

fn apply_local_prop(
    id: PropId,
    t: &str,
    parent_local: Option<&LocalProps>,
    local: &mut LocalProps,
) {
    match id {
        PropId::Opacity => {
            local.opacity = if t.eq_ignore_ascii_case("inherit") {
                parent_local.map_or(1.0, |p| p.opacity)
            } else {
                parse_opacity(t, 1.0)
            };
        }
        PropId::MixBlendMode => {
            local.blend_mode = BlendMode::parse(t).unwrap_or(BlendMode::Normal);
        }
        PropId::Display => {
            local.display_none = t.eq_ignore_ascii_case("none");
        }
        PropId::VectorEffect => {
            local.non_scaling_stroke = t.eq_ignore_ascii_case("non-scaling-stroke");
        }
        PropId::ClipPath => {
            local.clip_path_id = if t.eq_ignore_ascii_case("inherit") {
                parent_local.and_then(|p| p.clip_path_id.clone())
            } else {
                parse_url_ref(t).map(Into::into)
            };
        }
        PropId::Mask => {
            local.mask_id = if t.eq_ignore_ascii_case("inherit") {
                parent_local.and_then(|p| p.mask_id.clone())
            } else {
                parse_url_ref(t).map(Into::into)
            };
        }
        PropId::Filter => {
            local.filter_raw = if t.eq_ignore_ascii_case("inherit") {
                parent_local.and_then(|p| p.filter_raw.clone())
            } else if !t.is_empty() && !t.eq_ignore_ascii_case("none") {
                Some(t.into())
            } else {
                None
            };
        }
        _ => {}
    }
}

fn apply_marker_prop(t: &str, slot: &mut Option<Box<str>>) {
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("initial") {
        *slot = None;
    } else if !t.eq_ignore_ascii_case("inherit")
        && let Some(id) = parse_url_ref(t)
    {
        *slot = Some(id.into());
    }
}
