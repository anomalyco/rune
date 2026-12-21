//! Outlined `#[cold] #[inline(never)]` SVG style and local-property handlers.
//!
//! Keeps rare or allocation-heavy property arms (`color`, `font-*`, `text-*`, `stroke-dash*`,
//! `stroke-linecap`/`linejoin`/`miterlimit`, `fill-rule`/`clip-rule`, `paint-order`,
//! `shape-rendering`, `marker*`, `mix-blend-mode`, `vector-effect`, `clip-path`, `mask`,
//! `filter`) out of `InheritedStyle::apply_props` and `InheritedStyle::apply_props_cow`.

use crate::aaa::Rule;
use crate::blit::pixmap::BlendMode;
use crate::compile::shapes::parse_number_list;
use crate::css::PropId;
use crate::css::color::{parse_color, parse_url_ref};
use crate::geom::{Cap, Join};
use crate::xml::Length;

use super::{DominantBaseline, InheritedStyle, LocalProps, TextAnchor};

impl InheritedStyle {
    #[cold]
    #[inline(never)]
    pub(super) fn apply_cold_prop(&mut self, id: PropId, t: &str, diag: f32) {
        match id {
            PropId::FontSize => {
                if t.eq_ignore_ascii_case("initial") {
                    self.font_size = 12.0;
                } else if let Some(resolved) =
                    parse_resolved_length(t, self.font_size, self.font_size)
                    && resolved > 0.0
                {
                    self.font_size = resolved;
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
            PropId::FillRule => apply_rule_prop(t, &mut self.fill_rule),
            PropId::ClipRule => apply_rule_prop(t, &mut self.clip_rule),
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
                } else if let Some(off) = parse_resolved_length(t, diag, self.font_size) {
                    self.stroke_dashoffset = off;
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
                } else if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial") {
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
                } else if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial") {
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
                const TABLE: &[(&str, DominantBaseline)] = &[
                    ("middle", DominantBaseline::Middle),
                    ("central", DominantBaseline::Central),
                    ("hanging", DominantBaseline::Hanging),
                    ("text-before-edge", DominantBaseline::TextBeforeEdge),
                    ("text-after-edge", DominantBaseline::TextAfterEdge),
                    ("ideographic", DominantBaseline::Ideographic),
                    ("alphabetic", DominantBaseline::Alphabetic),
                    ("mathematical", DominantBaseline::Mathematical),
                ];
                if let Some(&(_, baseline)) =
                    TABLE.iter().find(|&&(k, _)| t.eq_ignore_ascii_case(k))
                {
                    self.dominant_baseline = baseline;
                } else if !t.eq_ignore_ascii_case("inherit") {
                    self.dominant_baseline = DominantBaseline::Auto;
                }
            }
            PropId::LetterSpacing => {
                if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("initial") {
                    self.letter_spacing = 0.0;
                } else if let Some(ls) = parse_resolved_length(t, self.font_size, self.font_size) {
                    self.letter_spacing = ls;
                }
            }
            _ => {}
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn apply_local_prop(
    id: PropId,
    t: &str,
    parent_local: Option<&LocalProps>,
    local: &mut LocalProps,
) {
    match id {
        PropId::MixBlendMode => {
            local.blend_mode = BlendMode::parse(t).unwrap_or(BlendMode::Normal);
        }
        PropId::VectorEffect => {
            local.non_scaling_stroke = t.eq_ignore_ascii_case("non-scaling-stroke");
        }
        PropId::ClipPath => apply_local_url_ref(
            t,
            parent_local.and_then(|p| p.clip_path_id.as_deref()),
            &mut local.clip_path_id,
        ),
        PropId::Mask => apply_local_url_ref(
            t,
            parent_local.and_then(|p| p.mask_id.as_deref()),
            &mut local.mask_id,
        ),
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

#[cold]
#[inline(never)]
fn parse_resolved_length(t: &str, ref_len: f32, font_size: f32) -> Option<f32> {
    if t.eq_ignore_ascii_case("inherit") {
        return None;
    }
    let resolved = Length::parse(t)?.resolve(ref_len, font_size);
    resolved.is_finite().then_some(resolved)
}

#[cold]
#[inline(never)]
fn apply_rule_prop(t: &str, slot: &mut Rule) {
    if t.eq_ignore_ascii_case("evenodd") {
        *slot = Rule::EvenOdd;
    } else if t.eq_ignore_ascii_case("nonzero") || t.eq_ignore_ascii_case("initial") {
        *slot = Rule::NonZero;
    }
}

#[cold]
#[inline(never)]
fn apply_marker_prop(t: &str, slot: &mut Option<Box<str>>) {
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("initial") {
        *slot = None;
    } else if !t.eq_ignore_ascii_case("inherit")
        && let Some(id) = parse_url_ref(t)
    {
        *slot = Some(id.into());
    }
}

#[cold]
#[inline(never)]
fn apply_local_url_ref(t: &str, inherited: Option<&str>, slot: &mut Option<Box<str>>) {
    let next = if t.eq_ignore_ascii_case("inherit") {
        inherited
    } else {
        parse_url_ref(t)
    };
    *slot = next.map(Into::into);
}
