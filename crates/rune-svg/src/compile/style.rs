//! Inherited SVG presentation & CSS style state and property parsing.

use rune_core::HashMap as FxHashMap;
use crate::geom::{Cap, Join};

use crate::aaa::Rule;
use crate::blit::pixmap::BlendMode;
use crate::css::color::{PaintValue, parse_color, parse_paint, parse_url_ref};
use crate::xml::Length;

use super::defs::parse_opacity;
use super::shapes::parse_number_list;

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

    /// Applies resolved CSS + presentation properties for one element, returning non-inherited local properties.
    pub(crate) fn apply_props(
        &mut self,
        props: &FxHashMap<Box<str>, Box<str>>,
        parent_local: Option<&LocalProps>,
        vp: [f32; 2],
    ) -> LocalProps {
        let diag = ((vp[0] * vp[0] + vp[1] * vp[1]) * 0.5).sqrt();

        // Font size resolves first so `em`/`ex` lengths on this element see updated font-size.
        if let Some(v) = props.get("font-size") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("initial") {
                self.font_size = 12.0;
            } else if !t.eq_ignore_ascii_case("inherit") {
                if let Some(len) = Length::parse(t) {
                    let resolved = match len {
                        Length::Percent(p) => self.font_size * p,
                        _ => len.resolve(self.font_size, self.font_size),
                    };
                    if resolved.is_finite() && resolved > 0.0 {
                        self.font_size = resolved;
                    }
                }
            }
        }

        if let Some(v) = props.get("color") {
            let t = v.trim();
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

        if let Some(v) = props.get("fill") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("initial") {
                self.fill = PaintValue::Color([0, 0, 0, 255]);
            } else if !t.eq_ignore_ascii_case("inherit")
                && let Some(p) = parse_paint(t, self.color, self.color_is_root_default)
            {
                self.fill = p;
            }
        }
        if let Some(v) = props.get("fill-opacity") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("initial") {
                self.fill_opacity = 1.0;
            } else if !t.eq_ignore_ascii_case("inherit") {
                self.fill_opacity = parse_opacity(t, self.fill_opacity);
            }
        }
        if let Some(v) = props.get("fill-rule") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("evenodd") {
                self.fill_rule = Rule::EvenOdd;
            } else if t.eq_ignore_ascii_case("nonzero") || t.eq_ignore_ascii_case("initial") {
                self.fill_rule = Rule::NonZero;
            }
        }
        if let Some(v) = props.get("clip-rule") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("evenodd") {
                self.clip_rule = Rule::EvenOdd;
            } else if t.eq_ignore_ascii_case("nonzero") || t.eq_ignore_ascii_case("initial") {
                self.clip_rule = Rule::NonZero;
            }
        }

        if let Some(v) = props.get("stroke") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("initial") {
                self.stroke = PaintValue::None;
            } else if !t.eq_ignore_ascii_case("inherit")
                && let Some(p) = parse_paint(t, self.color, self.color_is_root_default)
            {
                self.stroke = p;
            }
        }
        if let Some(v) = props.get("stroke-opacity") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("initial") {
                self.stroke_opacity = 1.0;
            } else if !t.eq_ignore_ascii_case("inherit") {
                self.stroke_opacity = parse_opacity(t, self.stroke_opacity);
            }
        }
        if let Some(v) = props.get("stroke-width") {
            let t = v.trim();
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
        if let Some(v) = props.get("stroke-linecap") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("round") {
                self.stroke_linecap = Cap::Round;
            } else if t.eq_ignore_ascii_case("square") {
                self.stroke_linecap = Cap::Square;
            } else if t.eq_ignore_ascii_case("butt") || t.eq_ignore_ascii_case("initial") {
                self.stroke_linecap = Cap::Butt;
            }
        }
        if let Some(v) = props.get("stroke-linejoin") {
            let t = v.trim();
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
        if let Some(v) = props.get("stroke-miterlimit") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("initial") {
                self.stroke_miterlimit = 4.0;
            } else if !t.eq_ignore_ascii_case("inherit")
                && let Ok(m) = t.parse::<f32>()
                && m.is_finite()
                && m >= 1.0
            {
                self.stroke_miterlimit = m;
            }
        }
        if let Some(v) = props.get("stroke-dasharray") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("initial") {
                self.stroke_dasharray.clear();
            } else if !t.eq_ignore_ascii_case("inherit") {
                let nums = parse_number_list(t);
                if nums.iter().all(|&n| n >= 0.0 && n.is_finite()) && nums.iter().any(|&n| n > 0.0) {
                    self.stroke_dasharray = nums;
                } else {
                    self.stroke_dasharray.clear();
                }
            }
        }
        if let Some(v) = props.get("stroke-dashoffset") {
            let t = v.trim();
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
        if let Some(v) = props.get("visibility") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("collapse") {
                self.visible = false;
            } else if t.eq_ignore_ascii_case("visible") || t.eq_ignore_ascii_case("initial") {
                self.visible = true;
            }
        }
        if let Some(v) = props.get("paint-order") {
            let t = v.trim();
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
        if let Some(v) = props.get("shape-rendering") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("crispEdges") || t.eq_ignore_ascii_case("optimizeSpeed") {
                self.crisp_edges = true;
            } else if !t.eq_ignore_ascii_case("inherit") {
                self.crisp_edges = false;
            }
        }

        // Markers (`marker` shorthand first, then specific overrides).
        if let Some(v) = props.get("marker") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("initial") {
                self.marker_start = None;
                self.marker_mid = None;
                self.marker_end = None;
            } else if let Some(id) = parse_url_ref(t) {
                let b: Box<str> = id.into();
                self.marker_start = Some(b.clone());
                self.marker_mid = Some(b.clone());
                self.marker_end = Some(b);
            }
        }
        apply_marker_prop(props.get("marker-start").map(|s| s.as_ref()), &mut self.marker_start);
        apply_marker_prop(props.get("marker-mid").map(|s| s.as_ref()), &mut self.marker_mid);
        apply_marker_prop(props.get("marker-end").map(|s| s.as_ref()), &mut self.marker_end);

        // Text properties.
        if let Some(v) = props.get("font-family") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("initial") {
                self.font_family = "".into();
            } else if !t.eq_ignore_ascii_case("inherit") {
                self.font_family = t.into();
            }
        }
        if let Some(v) = props.get("font-weight") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("bold") || t.eq_ignore_ascii_case("bolder") {
                self.font_weight = 700;
            } else if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial") {
                self.font_weight = 400;
            } else if t.eq_ignore_ascii_case("lighter") {
                self.font_weight = 300;
            } else if let Ok(w) = t.parse::<u16>() {
                self.font_weight = w.clamp(100, 900);
            }
        }
        if let Some(v) = props.get("font-style") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("italic") || t.eq_ignore_ascii_case("oblique") {
                self.font_italic = true;
            } else if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial") {
                self.font_italic = false;
            }
        }
        if let Some(v) = props.get("text-anchor") {
            let t = v.trim();
            if t.eq_ignore_ascii_case("middle") {
                self.text_anchor = TextAnchor::Middle;
            } else if t.eq_ignore_ascii_case("end") {
                self.text_anchor = TextAnchor::End;
            } else if t.eq_ignore_ascii_case("start") || t.eq_ignore_ascii_case("initial") {
                self.text_anchor = TextAnchor::Start;
            }
        }
        if let Some(v) = props.get("dominant-baseline") {
            let t = v.trim();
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
        if let Some(v) = props.get("letter-spacing") {
            let t = v.trim();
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

        // Non-inherited local properties (still supporting explicit `inherit`!).
        let opacity = match props.get("opacity").map(|s| s.trim()) {
            Some(s) if s.eq_ignore_ascii_case("inherit") => {
                parent_local.map_or(1.0, |p| p.opacity)
            }
            Some(s) => parse_opacity(s, 1.0),
            None => 1.0,
        };
        let blend_mode = props
            .get("mix-blend-mode")
            .and_then(|s| BlendMode::parse(s))
            .unwrap_or(BlendMode::Normal);
        let display_none = props
            .get("display")
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("none"));
        let non_scaling_stroke = props
            .get("vector-effect")
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("non-scaling-stroke"));
        let clip_path_id = match props.get("clip-path").map(|s| s.trim()) {
            Some(s) if s.eq_ignore_ascii_case("inherit") => {
                parent_local.and_then(|p| p.clip_path_id.clone())
            }
            Some(s) => parse_url_ref(s).map(Into::into),
            None => None,
        };
        let mask_id = match props.get("mask").map(|s| s.trim()) {
            Some(s) if s.eq_ignore_ascii_case("inherit") => {
                parent_local.and_then(|p| p.mask_id.clone())
            }
            Some(s) => parse_url_ref(s).map(Into::into),
            None => None,
        };
        let filter_raw = match props.get("filter").map(|s| s.trim()) {
            Some(s) if s.eq_ignore_ascii_case("inherit") => {
                parent_local.and_then(|p| p.filter_raw.clone())
            }
            Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("none") => Some(s.into()),
            _ => None,
        };
        LocalProps {
            opacity,
            blend_mode,
            display_none,
            non_scaling_stroke,
            clip_path_id,
            mask_id,
            filter_raw,
        }
    }
}

fn apply_marker_prop(prop: Option<&str>, slot: &mut Option<Box<str>>) {
    let Some(v) = prop else { return };
    let t = v.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("initial") {
        *slot = None;
    } else if !t.eq_ignore_ascii_case("inherit")
        && let Some(id) = parse_url_ref(t)
    {
        *slot = Some(id.into());
    }
}