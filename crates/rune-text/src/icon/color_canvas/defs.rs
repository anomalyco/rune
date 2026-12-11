#![forbid(unsafe_code)]
//! `<defs>` gradient and shape collection plus CSS colour and `url(#...)` paint resolution for
//! [`super::compile_color_icon`].

use std::collections::HashMap;
use std::fmt::Write as _;

use zeno::Transform;

use super::{
    GradientStop, LinearGradientOp, MAX_ELEMENTS, PaintStyle, RadialGradientOp, elem_prop, href_id,
    is_shape_tag, tag_name,
};
use crate::icon::{attr, clip, convex, ctm_is_safe, opacity, then, transform};

/// Maximum `<defs>` gradients or reusable shapes collected from one icon.
const MAX_DEFS: usize = 64;
/// Maximum `<stop>` entries collected for a single gradient.
const MAX_STOPS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GradientUnits {
    ObjectBoundingBox,
    UserSpaceOnUse,
}

#[derive(Clone, Copy, Debug)]
struct GradCoord {
    val: f32,
    percent: bool,
}

impl GradCoord {
    fn parse(raw: Option<&str>, default_val: f32, default_pct: bool) -> Self {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self {
                val: default_val,
                percent: default_pct,
            };
        };
        if let Some(p) = raw.strip_suffix('%') {
            if let Ok(v) = p.trim().parse::<f32>()
                && v.is_finite()
            {
                return Self {
                    val: v / 100.0,
                    percent: true,
                };
            }
        } else if let Ok(v) = raw.trim_end_matches("px").parse::<f32>()
            && v.is_finite()
        {
            return Self {
                val: v,
                percent: false,
            };
        }
        Self {
            val: default_val,
            percent: default_pct,
        }
    }

    fn resolve(self, units: GradientUnits, origin: f32, span: f32) -> f32 {
        match units {
            GradientUnits::ObjectBoundingBox => self.val,
            GradientUnits::UserSpaceOnUse => {
                if self.percent {
                    origin + self.val * span
                } else {
                    self.val
                }
            }
        }
    }
}

enum GradientKind {
    Linear {
        x1: GradCoord,
        y1: GradCoord,
        x2: GradCoord,
        y2: GradCoord,
    },
    Radial {
        cx: GradCoord,
        cy: GradCoord,
        r: GradCoord,
        fx: Option<GradCoord>,
        fy: Option<GradCoord>,
        fr: GradCoord,
    },
}

struct GradientDef<'a> {
    units: GradientUnits,
    transform: Option<Transform>,
    href: Option<&'a str>,
    kind: GradientKind,
    stops: Vec<GradientStop>,
}

pub(super) struct Defs<'a> {
    gradients: HashMap<&'a str, GradientDef<'a>>,
    pub(super) shapes: HashMap<&'a str, &'a str>,
}

pub(super) fn collect_defs<'a>(body: &'a str, current: &str) -> Defs<'a> {
    let mut gradients: HashMap<&'a str, GradientDef<'a>> = HashMap::new();
    let mut shapes: HashMap<&'a str, &'a str> = HashMap::new();
    let mut active_grad: Option<&'a str> = None;
    let mut in_defs = 0usize;
    let mut elements = 0usize;
    let mut rest = body;

    while let Some(el) = clip::next_tag(&mut rest) {
        elements += 1;
        if elements > MAX_ELEMENTS {
            break;
        }
        if el.starts_with("</") {
            let close = el.trim_start_matches("</").trim();
            if close == "defs" {
                in_defs = in_defs.saturating_sub(1);
            } else if close == "linearGradient" || close == "radialGradient" {
                active_grad = None;
            }
            continue;
        }
        let tag = tag_name(el);
        let open = !el.ends_with('/');
        match tag {
            "defs" => {
                if open {
                    in_defs += 1;
                }
            }
            "linearGradient" => {
                if let Some(id) = attr(el, "id").map(str::trim).filter(|s| !s.is_empty())
                    && gradients.len() < MAX_DEFS
                {
                    let units = match attr(el, "gradientUnits").map(str::trim) {
                        Some("userSpaceOnUse") => GradientUnits::UserSpaceOnUse,
                        _ => GradientUnits::ObjectBoundingBox,
                    };
                    let grad_t = attr(el, "gradientTransform")
                        .map(transform)
                        .filter(|&t| ctm_is_safe(t));
                    let def = GradientDef {
                        units,
                        transform: grad_t,
                        href: href_id(el),
                        kind: GradientKind::Linear {
                            x1: GradCoord::parse(attr(el, "x1"), 0.0, true),
                            y1: GradCoord::parse(attr(el, "y1"), 0.0, true),
                            x2: GradCoord::parse(attr(el, "x2"), 1.0, true),
                            y2: GradCoord::parse(attr(el, "y2"), 0.0, true),
                        },
                        stops: Vec::new(),
                    };
                    gradients.insert(id, def);
                    if open {
                        active_grad = Some(id);
                    }
                }
            }
            "radialGradient" => {
                if let Some(id) = attr(el, "id").map(str::trim).filter(|s| !s.is_empty())
                    && gradients.len() < MAX_DEFS
                {
                    let units = match attr(el, "gradientUnits").map(str::trim) {
                        Some("userSpaceOnUse") => GradientUnits::UserSpaceOnUse,
                        _ => GradientUnits::ObjectBoundingBox,
                    };
                    let grad_t = attr(el, "gradientTransform")
                        .map(transform)
                        .filter(|&t| ctm_is_safe(t));
                    let def = GradientDef {
                        units,
                        transform: grad_t,
                        href: href_id(el),
                        kind: GradientKind::Radial {
                            cx: GradCoord::parse(attr(el, "cx"), 0.5, true),
                            cy: GradCoord::parse(attr(el, "cy"), 0.5, true),
                            r: GradCoord::parse(attr(el, "r"), 0.5, true),
                            fx: attr(el, "fx").map(|v| GradCoord::parse(Some(v), 0.5, true)),
                            fy: attr(el, "fy").map(|v| GradCoord::parse(Some(v), 0.5, true)),
                            fr: GradCoord::parse(attr(el, "fr"), 0.0, true),
                        },
                        stops: Vec::new(),
                    };
                    gradients.insert(id, def);
                    if open {
                        active_grad = Some(id);
                    }
                }
            }
            "stop" => {
                if let Some(grad_id) = active_grad
                    && let Some(grad) = gradients.get_mut(grad_id)
                    && grad.stops.len() < MAX_STOPS
                {
                    let offset = parse_stop_offset(attr(el, "offset"));
                    let raw_color = elem_prop(el, "stop-color").unwrap_or("#000000");
                    let base_color = if raw_color.trim().eq_ignore_ascii_case("transparent") {
                        Some("rgba(0,0,0,0)".to_owned())
                    } else {
                        resolve_color(raw_color, current)
                    };
                    if let Some(base_color) = base_color {
                        let stop_alpha = opacity(elem_prop(el, "stop-opacity"));
                        let color = apply_stop_opacity(base_color, stop_alpha);
                        grad.stops.push(GradientStop { offset, color });
                    }
                }
            }
            _ if in_defs > 0 && is_shape_tag(tag) => {
                if let Some(id) = attr(el, "id").map(str::trim).filter(|s| !s.is_empty())
                    && shapes.len() < MAX_DEFS
                {
                    shapes.insert(id, el);
                }
            }
            _ => {}
        }
    }

    Defs { gradients, shapes }
}

fn parse_stop_offset(raw: Option<&str>) -> f32 {
    let Some(t) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0.0;
    };
    let parsed = if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f32>().ok().map(|v| v / 100.0)
    } else {
        t.parse::<f32>().ok()
    };
    parsed
        .filter(|v| v.is_finite())
        .map_or(0.0, |v| v.clamp(0.0, 1.0))
}

fn apply_stop_opacity(color: String, stop_alpha: f32) -> String {
    if stop_alpha >= 1.0 {
        return color;
    }
    let Some((r, g, b, base_a)) = parse_hex_rgba(&color) else {
        return color;
    };
    let a = (base_a * stop_alpha).clamp(0.0, 1.0);
    let mut out = String::with_capacity(28);
    write!(out, "rgba({r},{g},{b},{a:.4})").ok();
    out
}

fn parse_hex_rgba(s: &str) -> Option<(u8, u8, u8, f32)> {
    let hex = s.strip_prefix('#')?;
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let byte2 = |hi: u8, lo: u8| Some((nibble(hi)? << 4) | nibble(lo)?);
    let b = hex.as_bytes();
    match b.len() {
        3 => Some((
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
            1.0,
        )),
        4 => Some((
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
            f32::from(nibble(b[3])? * 17) / 255.0,
        )),
        6 => Some((
            byte2(b[0], b[1])?,
            byte2(b[2], b[3])?,
            byte2(b[4], b[5])?,
            1.0,
        )),
        8 => Some((
            byte2(b[0], b[1])?,
            byte2(b[2], b[3])?,
            byte2(b[4], b[5])?,
            f32::from(byte2(b[6], b[7])?) / 255.0,
        )),
        _ => None,
    }
}

fn resolve_color(raw: &str, current: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty()
        || t.len() > 64
        || t.eq_ignore_ascii_case("none")
        || t.eq_ignore_ascii_case("transparent")
    {
        return None;
    }
    if t.eq_ignore_ascii_case("currentColor") {
        return Some(if current.is_empty() {
            "#000000".to_owned()
        } else {
            current.to_owned()
        });
    }
    if t.bytes()
        .any(|b| b.is_ascii_control() || matches!(b, b';' | b'{' | b'}' | b'<' | b'>'))
    {
        return None;
    }
    Some(t.to_owned())
}

fn parse_url_ref(raw: &str) -> Option<&str> {
    let t = raw.trim();
    let inner = t.strip_prefix("url(")?.strip_suffix(')')?.trim();
    let inner = inner
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(inner)
        .trim();
    inner.strip_prefix('#').filter(|id| !id.is_empty())
}

#[inline]
fn apply_transform(t: Transform, x: f32, y: f32) -> (f64, f64) {
    (
        f64::from(t.xx) * f64::from(x) + f64::from(t.yx) * f64::from(y) + f64::from(t.x),
        f64::from(t.xy) * f64::from(x) + f64::from(t.yy) * f64::from(y) + f64::from(t.y),
    )
}

fn resolve_gradient_stops<'a>(defs: &'a Defs<'a>, id: &'a str) -> Option<&'a [GradientStop]> {
    let mut cur = id;
    for _ in 0..4 {
        let grad = defs.gradients.get(cur)?;
        if !grad.stops.is_empty() {
            return Some(&grad.stops);
        }
        cur = grad.href?;
    }
    None
}

pub(super) fn resolve_paint(
    raw: &str,
    el: &str,
    path_d: &str,
    defs: &Defs<'_>,
    vb: [f32; 4],
    current: &str,
) -> Option<PaintStyle> {
    let t = raw.trim();
    if let Some(grad_id) = parse_url_ref(t) {
        let grad = defs.gradients.get(grad_id)?;
        let stops = resolve_gradient_stops(defs, grad_id)?.to_vec();
        let map_t = match grad.units {
            GradientUnits::UserSpaceOnUse => grad.transform.unwrap_or(Transform::IDENTITY),
            GradientUnits::ObjectBoundingBox => {
                let parsed = convex::parse(path_d);
                let bbox_t = clip::shape_bbox(el, &parsed)?.to_transform()?;
                match grad.transform {
                    Some(gt) => then(gt, bbox_t),
                    None => bbox_t,
                }
            }
        };
        return match grad.kind {
            GradientKind::Linear { x1, y1, x2, y2 } => {
                let lx1 = x1.resolve(grad.units, vb[0], vb[2]);
                let ly1 = y1.resolve(grad.units, vb[1], vb[3]);
                let lx2 = x2.resolve(grad.units, vb[0], vb[2]);
                let ly2 = y2.resolve(grad.units, vb[1], vb[3]);
                let (x0, y0) = apply_transform(map_t, lx1, ly1);
                let (x1, y1) = apply_transform(map_t, lx2, ly2);
                (x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()).then_some(
                    PaintStyle::LinearGradient(LinearGradientOp {
                        x0,
                        y0,
                        x1,
                        y1,
                        stops,
                    }),
                )
            }
            GradientKind::Radial {
                cx,
                cy,
                r,
                fx,
                fy,
                fr,
            } => {
                let lcx = cx.resolve(grad.units, vb[0], vb[2]);
                let lcy = cy.resolve(grad.units, vb[1], vb[3]);
                let lfx = fx.unwrap_or(cx).resolve(grad.units, vb[0], vb[2]);
                let lfy = fy.unwrap_or(cy).resolve(grad.units, vb[1], vb[3]);
                let span = vb[2].max(vb[3]);
                let lr = r.resolve(grad.units, 0.0, span).max(0.0);
                let lfr = fr.resolve(grad.units, 0.0, span).max(0.0);
                let (x0, y0) = apply_transform(map_t, lfx, lfy);
                let (x1, y1) = apply_transform(map_t, lcx, lcy);
                let sx = f64::from(map_t.xx).hypot(f64::from(map_t.xy));
                let sy = f64::from(map_t.yx).hypot(f64::from(map_t.yy));
                let scale = 0.5 * (sx + sy);
                let r0 = f64::from(lfr) * scale;
                let r1 = f64::from(lr) * scale;
                (x0.is_finite()
                    && y0.is_finite()
                    && r0.is_finite()
                    && r0 >= 0.0
                    && x1.is_finite()
                    && y1.is_finite()
                    && r1.is_finite()
                    && r1 > 0.0)
                    .then_some(PaintStyle::RadialGradient(RadialGradientOp {
                        x0,
                        y0,
                        r0,
                        x1,
                        y1,
                        r1,
                        stops,
                    }))
            }
        };
    }
    resolve_color(t, current).map(PaintStyle::Color)
}
